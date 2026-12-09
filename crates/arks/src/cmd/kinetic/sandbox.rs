//! `arks sandbox`: Speculative Ephemeral Sandboxes & SHA-256-Chained Attestations (`K-Agent`).
//!
//! Subcommands (native `arks` personality only; OD-1 auto-enables Kinetic mode):
//! - `arks sandbox fork --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--json]`
//! - `arks sandbox write <id> <path> --content <text> [--json]`
//! - `arks sandbox commit <id> -m <msg> [--intent <txt>] [--task <id>] [--actor <id>] [--json]`
//! - `arks sandbox eval <id> [--policy <id>] [--actor <id>] [--json] -- <cmd...>`
//! - `arks sandbox promote <id> [--onto <branch>] [--actor <id>] [--json]`
//! - `arks sandbox discard <id> [--all] [--json]`
//! - `arks sandbox list [--json]`
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9.1, §9.2.

use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, emit_kinetic_disabled_notice, flatten_tree_local,
    load_view_and_dag, materialize_commit_to_worktree, open_kinetic_and_sync,
    open_kinetic_if_enabled, resolve_single_rev, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ActorKind, AttestationSpec, ChangeUid, InMemoryWorkspace, KineticCommitSpec, ProvenanceHeader,
    RefState, Visibility, WorkspaceRecord, WorkspaceTier, WorkspaceView, apply_overlay_to_tree,
    atomic::now_ms, atomic::sha256_hex, list_attestations, list_workspace_records,
    load_workspace_record, record_attestation, remove_workspace_record, save_workspace_record,
    spawn_in_memory_workspace, verify_attestation_chain, workspaces_dir,
};
use arks_object::{Commit, ObjectKind, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static EVAL_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn sandbox_marker_path(common_dir: &Path, id: &str) -> PathBuf {
    workspaces_dir(common_dir).join(format!("{id}.sandbox"))
}

fn mark_as_sandbox(common_dir: &Path, id: &str) -> CliResult<()> {
    let dir = workspaces_dir(common_dir);
    fs::create_dir_all(&dir)?;
    fs::write(sandbox_marker_path(common_dir, id), b"sandbox\n")?;
    Ok(())
}

fn remove_sandbox_marker(common_dir: &Path, id: &str) {
    let _ = fs::remove_file(sandbox_marker_path(common_dir, id));
}

fn is_sandbox_record(common_dir: &Path, rec: &WorkspaceRecord) -> bool {
    sandbox_marker_path(common_dir, &rec.workspace_id).is_file()
        || rec.workspace_id.starts_with("sbx-")
}

const SANDBOX_HELP: &str = "\
Usage: arks sandbox <fork|write|commit|eval|promote|discard|list> [options]

Manage speculative ephemeral sandboxes and SHA-256-chained verification attestations
for autonomous coding agents (also `arks kinetic sandbox`; distinct from `arks agent` LLM bot).

Subcommands:
  fork    --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--json]
  write   <id> <path> --content <text> [--json]
  commit  <id> -m <msg> [--intent <txt>] [--task <id>] [--actor <id>] [--json]
  eval    <id> [--policy <id>] [--actor <id>] [--json] -- <cmd...>
  promote <id> [--onto <branch>] [--actor <id>] [--json]
  discard (<id> | --all) [--json]       (alias: rm)
  list    [--json]                      (alias: ls)";

struct EphemeralDir(PathBuf);

impl EphemeralDir {
    fn create(sandbox_id: &str) -> CliResult<Self> {
        let seq = EVAL_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let safe_id: String = sandbox_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = std::env::temp_dir().join(format!(
            "arks-sbx-eval-{safe_id}-{}-{}-{seq}",
            std::process::id(),
            now_ms()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for EphemeralDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn cmd_sandbox(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "fork" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox fork --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--json]"
                );
                return Ok(());
            }
            cmd_sandbox_fork(rest)
        }
        "write" => {
            if wants_help_flag(rest) {
                println!("Usage: arks sandbox write <id> <path> --content <text> [--json]");
                return Ok(());
            }
            cmd_sandbox_write(rest)
        }
        "commit" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox commit <id> -m <msg> [--intent <txt>] [--task <id>] [--actor <id>] [--json]"
                );
                return Ok(());
            }
            cmd_sandbox_commit(rest)
        }
        "eval" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox eval <id> [--policy <id>] [--actor <id>] [--json] -- <cmd...>"
                );
                return Ok(());
            }
            cmd_sandbox_eval(rest)
        }
        "promote" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox promote <id> [--onto <branch>] [--actor <id>] [--json]"
                );
                return Ok(());
            }
            cmd_sandbox_promote(rest)
        }
        "discard" | "rm" => {
            if wants_help_flag(rest) {
                println!("Usage: arks sandbox discard (<id> | --all) [--json]");
                return Ok(());
            }
            cmd_sandbox_discard(rest)
        }
        "list" | "ls" => {
            if wants_help_flag(rest) {
                println!("Usage: arks sandbox list [--json]");
                return Ok(());
            }
            cmd_sandbox_list(rest)
        }
        "help" | "-h" | "--help" => {
            println!("{SANDBOX_HELP}");
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks sandbox` subcommand `{other}` (expected fork|write|commit|eval|promote|discard|list)"
        ))),
    }
}

fn cmd_sandbox_fork(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("sandbox fork")?;

    let mut count: usize = 1;
    let mut from_rev: Option<String> = None;
    let mut prefix = "sbx".to_string();
    let mut use_cow = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--count" | "-n" if i + 1 < args.len() => {
                count = args[i + 1]
                    .parse::<usize>()
                    .map_err(|_| CliError::Usage(format!("invalid --count `{}`", args[i + 1])))?;
                i += 2;
            }
            "--from" if i + 1 < args.len() => {
                from_rev = Some(args[i + 1].clone());
                i += 2;
            }
            "--prefix" if i + 1 < args.len() => {
                prefix = args[i + 1].clone();
                i += 2;
            }
            "--cow" => {
                use_cow = true;
                i += 1;
            }
            "--in-memory" => {
                use_cow = false;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox fork`"
                )));
            }
        }
    }
    if count == 0 || count > 256 {
        return Err(CliError::Usage("--count must be between 1 and 256".into()));
    }

    // OD-1: `arks sandbox` enables Kinetic mode automatically.
    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let base_oid = match from_rev.as_deref() {
        Some(expr) => resolve_single_rev(expr, &repo, &kstore, &dag, &view)?,
        None => colocated::current_wc_oid_for_repo(&repo, &view)
            .or_else(|| repo.refs().resolve("HEAD").ok())
            .ok_or_else(|| CliError::Msg("cannot fork sandbox: unborn repository".into()))?,
    };

    let mut spawned = Vec::with_capacity(count);
    for idx in 0..count {
        let id = format!("{prefix}-{idx:02}");
        if use_cow {
            let wt_dir = colocated::default_external_workspace_root(&repo, &format!("{id}-wt"));
            fs::create_dir_all(&wt_dir)?;
            materialize_commit_to_dir(&repo, &base_oid, &wt_dir)?;
            colocated::register_linked_worktree_for_workspace(&repo, &id, &wt_dir, &base_oid)?;
            let uid = ChangeUid::generate().to_base32();
            let rec = WorkspaceRecord {
                workspace_id: id.clone(),
                tier: WorkspaceTier::Cow,
                base_commit_oid: base_oid.to_hex(),
                current_commit_oid: base_oid.to_hex(),
                profile: None,
                root_path: Some(wt_dir.display().to_string()),
                created_at_ms: now_ms(),
                in_memory: None,
            };
            save_workspace_record(kstore.common_dir(), &rec)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            mark_as_sandbox(kstore.common_dir(), &id)?;
            view.workspaces.insert(
                id.clone(),
                WorkspaceView {
                    workspace_id: id.clone(),
                    commit_oid: base_oid.to_hex(),
                    change_uid: Some(uid),
                },
            );
            spawned.push(rec);
        } else {
            let rec = spawn_in_memory_workspace(&repo, &id, base_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            mark_as_sandbox(kstore.common_dir(), &id)?;
            let uid = rec.in_memory.as_ref().map(|m| m.change_uid.clone());
            view.workspaces.insert(
                id.clone(),
                WorkspaceView {
                    workspace_id: id.clone(),
                    commit_oid: base_oid.to_hex(),
                    change_uid: uid,
                },
            );
            spawned.push(rec);
        }
    }

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &cur_ws,
            vec![
                "arks".into(),
                "sandbox".into(),
                "fork".into(),
                count.to_string(),
            ],
            format!(
                "fork {count} speculative sandbox(es) from {}",
                &base_oid.to_hex()[..8]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "count": spawned.len(),
                "base_commit_oid": base_oid.to_hex(),
                "sandboxes": spawned.iter().map(|s| serde_json::json!({
                    "id": s.workspace_id,
                    "tier": format!("{:?}", s.tier).to_ascii_lowercase(),
                    "commit_oid": s.current_commit_oid,
                    "root_path": s.root_path,
                })).collect::<Vec<_>>()
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Forked {} speculative sandbox(es) from {}:",
            spawned.len(),
            &base_oid.to_hex()[..10]
        );
        for s in &spawned {
            println!("  {}  [{:?}]", s.workspace_id, s.tier);
        }
    }
    Ok(())
}

fn cmd_sandbox_write(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("sandbox write")?;

    let id = args.first().ok_or_else(|| {
        CliError::Usage("`arks sandbox write <id> <path> --content <text>`".into())
    })?;
    let rel_path = args.get(1).ok_or_else(|| {
        CliError::Usage("`arks sandbox write <id> <path> --content <text>`".into())
    })?;

    let mut content: Option<String> = None;
    let mut json_out = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--content" | "-c" if i + 1 < args.len() => {
                content = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox write`"
                )));
            }
        }
    }
    let body = content.ok_or_else(|| CliError::Usage("--content <text> is required".into()))?;

    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let mut rec = load_workspace_record(kstore.common_dir(), id)
        .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;

    let norm =
        InMemoryWorkspace::normalize_path(rel_path).map_err(|e| CliError::Msg(e.to_string()))?;
    if let Some(ref mut mem) = rec.in_memory {
        mem.write_file(&norm, body.as_bytes().to_vec(), TreeMode::File)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        save_workspace_record(kstore.common_dir(), &rec)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    } else if let Some(ref root) = rec.root_path {
        let full = Path::new(root).join(&norm);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&full, body.as_bytes())?;
    } else {
        let _ = repo;
        return Err(CliError::Msg(format!(
            "sandbox `{id}` has no storage backing"
        )));
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "sandbox_id": id,
                "path": norm,
                "bytes": body.len(),
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Wrote `{norm}` ({} bytes) in sandbox `{id}`", body.len());
    }
    Ok(())
}

fn cmd_sandbox_commit(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("sandbox commit")?;

    let id = args
        .first()
        .ok_or_else(|| CliError::Usage("`arks sandbox commit <id> -m <msg>`".into()))?;
    let mut message: Option<String> = None;
    let mut intent: Option<String> = std::env::var("ARKS_AGENT_INTENT").ok();
    let mut task_ref: Option<String> = std::env::var("ARKS_AGENT_TASK").ok();
    let mut actor_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-m" | "--message" if i + 1 < args.len() => {
                message = Some(args[i + 1].clone());
                i += 2;
            }
            "--intent" if i + 1 < args.len() => {
                intent = Some(args[i + 1].clone());
                i += 2;
            }
            "--task" if i + 1 < args.len() => {
                task_ref = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox commit`"
                )));
            }
        }
    }
    let msg = message.ok_or_else(|| CliError::Usage("-m <message> is required".into()))?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let mut rec = load_workspace_record(kstore.common_dir(), id)
        .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;

    let actor = actor_arg.unwrap_or_else(default_actor);
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let parent_oid = Oid::from_hex(&rec.current_commit_oid)
        .map_err(|e| CliError::Msg(format!("corrupt sandbox commit oid: {e}")))?;
    let parent_uid = kstore
        .get_or_synth_envelope(&repo, &parent_oid)
        .ok()
        .map(|e| e.change_uid.to_base32());

    let (new_oid, change_uid_b32) = if let Some(ref mut mem) = rec.in_memory {
        let base_tree =
            Oid::from_hex(&mem.base_tree_oid).map_err(|e| CliError::Msg(e.to_string()))?;
        let fmt = repo.object_format();
        let oid_kind = repo.oid_kind();
        let new_tree = apply_overlay_to_tree(&mut repo, fmt, oid_kind, base_tree, &mem.overlay)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        // Rotate ChangeUid whenever creating a stacked/distinct commit so no two distinct
        // commits in a sandbox accidentally collide on the same ChangeUid.
        let uid = if rec.current_commit_oid != rec.base_commit_oid
            || parent_uid.as_deref() == Some(mem.change_uid.as_str())
        {
            ChangeUid::generate()
        } else {
            ChangeUid::parse_base32(&mem.change_uid).unwrap_or_else(|_| ChangeUid::generate())
        };
        let formatted_msg = if msg.ends_with('\n') {
            msg
        } else {
            format!("{msg}\n")
        };
        let (oid, env) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: new_tree,
                    parents: vec![parent_oid],
                    author: sig.clone(),
                    committer: sig,
                    message: formatted_msg,
                    change_uid: uid,
                    predecessors: Vec::new(),
                    conflict_manifest: None,
                    provenance: Some(ProvenanceHeader {
                        actor_kind: ActorKind::Agent,
                        actor_id: actor.clone(),
                        session_id: Some(id.to_string()),
                        task_ref,
                        intent_summary: intent,
                        attestation_oids: Vec::new(),
                    }),
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: emit_trailer,
                },
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        mem.base_commit_oid = oid.to_hex();
        mem.base_tree_oid = new_tree.to_hex();
        mem.change_uid = ChangeUid::generate().to_base32();
        mem.overlay.clear();
        (oid, env.change_uid.to_base32())
    } else if let Some(ref root) = rec.root_path {
        let new_tree = write_dir_to_tree(&mut repo, Path::new(root), Some(&parent_oid))?;
        let uid = ChangeUid::generate();
        let formatted_msg = if msg.ends_with('\n') {
            msg
        } else {
            format!("{msg}\n")
        };
        let (oid, env) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: new_tree,
                    parents: vec![parent_oid],
                    author: sig.clone(),
                    committer: sig,
                    message: formatted_msg,
                    change_uid: uid,
                    predecessors: Vec::new(),
                    conflict_manifest: None,
                    provenance: Some(ProvenanceHeader {
                        actor_kind: ActorKind::Agent,
                        actor_id: actor.clone(),
                        session_id: Some(id.to_string()),
                        task_ref,
                        intent_summary: intent,
                        attestation_oids: Vec::new(),
                    }),
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: emit_trailer,
                },
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let admin = repo
            .common_dir()
            .join("worktrees")
            .join(format!("arks-{id}"));
        if admin.is_dir() {
            let _ = fs::write(admin.join("HEAD"), format!("{}\n", oid.to_hex()));
            let _ = colocated::sync_index_to_tree_at(
                &repo,
                Some(Path::new(root)),
                &admin.join("index"),
                &oid,
                None,
            );
        }
        (oid, env.change_uid.to_base32())
    } else {
        return Err(CliError::Msg(format!(
            "sandbox `{id}` has no storage backing"
        )));
    };

    rec.current_commit_oid = new_oid.to_hex();
    save_workspace_record(kstore.common_dir(), &rec).map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = kstore.pin_gc_keep_ref(&mut repo, &new_oid);
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &new_oid);

    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    view.visible_heads.insert(new_oid.to_hex());
    view.change_index
        .insert(change_uid_b32.clone(), vec![new_oid.to_hex()]);
    view.workspaces.insert(
        id.to_string(),
        WorkspaceView {
            workspace_id: id.to_string(),
            commit_oid: new_oid.to_hex(),
            change_uid: Some(change_uid_b32.clone()),
        },
    );
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            actor,
            id,
            vec!["arks".into(), "sandbox".into(), "commit".into(), id.into()],
            format!("sandbox `{id}` commit {}", &new_oid.to_hex()[..8]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "sandbox_id": id,
                "commit_oid": new_oid.to_hex(),
                "change_uid": change_uid_b32,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Committed sandbox `{id}` -> {} (k-{})",
            &new_oid.to_hex()[..10],
            &change_uid_b32[..8.min(change_uid_b32.len())]
        );
    }
    Ok(())
}

fn cmd_sandbox_eval(args: &[String]) -> CliResult<()> {
    colocated::reject_at_op_on_mutation("sandbox eval")?;

    let id = args.first().ok_or_else(|| {
        CliError::Usage("`arks sandbox eval <id> [--policy <p>] -- <cmd...>`".into())
    })?;
    let mut policy_id = "sandbox-eval".to_string();
    let mut actor_arg: Option<String> = None;
    let mut json_out = false;
    let mut cmd_vec: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        if args[i] == "--" {
            cmd_vec = args[i + 1..].to_vec();
            break;
        }
        match args[i].as_str() {
            "--policy" if i + 1 < args.len() => {
                policy_id = args[i + 1].clone();
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox eval`"
                )));
            }
        }
    }
    if cmd_vec.is_empty() {
        return Err(CliError::Usage(
            "`arks sandbox eval <id> -- <command...>` requires a verification command after `--`"
                .into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let rec = load_workspace_record(kstore.common_dir(), id)
        .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;
    let commit_oid = Oid::from_hex(&rec.current_commit_oid)
        .map_err(|e| CliError::Msg(format!("corrupt sandbox commit oid: {e}")))?;
    let commit_raw = repo.get_object(&commit_oid)?;
    let commit = Commit::decode(&commit_raw.payload)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &commit_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let change_uid = env.change_uid.to_base32();

    // Prepare isolated execution directory (ephemeral dir for Tier 1A in-memory; auto-cleaned).
    let mut temp_guard: Option<EphemeralDir> = None;
    let run_dir = if let Some(ref root) = rec.root_path {
        PathBuf::from(root)
    } else {
        let td = EphemeralDir::create(id)?;
        materialize_commit_to_dir(&repo, &commit_oid, td.path())?;
        if let Some(ref mem) = rec.in_memory {
            for (rel, edit) in &mem.overlay {
                let full = td.path().join(rel);
                match edit {
                    arks_kinetic::OverlayEdit::Put { bytes, .. } => {
                        if let Some(p) = full.parent() {
                            fs::create_dir_all(p)?;
                        }
                        fs::write(&full, bytes)?;
                    }
                    arks_kinetic::OverlayEdit::Delete => {
                        let _ = fs::remove_file(&full);
                    }
                }
            }
        }
        let p = td.path().to_path_buf();
        temp_guard = Some(td);
        p
    };

    // Execute caller-supplied verification command inside the isolated sandbox directory.
    let output = Command::new(&cmd_vec[0])
        .args(&cmd_vec[1..])
        .current_dir(&run_dir)
        .output()
        .map_err(|e| CliError::Msg(format!("failed to execute `{}`: {e}", cmd_vec[0])))?;
    drop(temp_guard);

    let exit_code = output.status.code().unwrap_or(1);
    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    let stdout_digest = sha256_hex(&combined);

    // `list_attestations` returns newest-first; pick the first match to build a linear chain.
    let prev = list_attestations(kstore.common_dir())
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|a| a.change_uid == change_uid)
                .map(|a| a.attest_oid)
        });

    let att = record_attestation(
        kstore.common_dir(),
        AttestationSpec {
            change_uid: change_uid.clone(),
            commit_oid: commit_oid.to_hex(),
            tree_oid: commit.tree.to_hex(),
            command: cmd_vec,
            exit_code,
            stdout_digest,
            policy_id,
            actor: actor_arg.unwrap_or_else(default_actor),
            prev_attest_oid: prev,
        },
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &commit_oid);

    let chain_len = verify_attestation_chain(kstore.common_dir(), &att.attest_oid)
        .map(|c| c.len())
        .unwrap_or(0);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": exit_code == 0,
                "sandbox_id": id,
                "attestation": att,
                "chain_length": chain_len,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Sandbox `{id}` eval {}: attest={} chain={} policy={}",
            if exit_code == 0 { "PASS" } else { "FAIL" },
            &att.attest_oid[..12],
            chain_len,
            att.policy_id
        );
    }

    if exit_code != 0 {
        if json_out {
            return Err(CliError::silent(1));
        }
        return Err(CliError::Msg(format!(
            "sandbox `{id}` verification exited with code {exit_code}"
        )));
    }
    Ok(())
}

fn cmd_sandbox_promote(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("sandbox promote")?;

    let id = args
        .first()
        .ok_or_else(|| CliError::Usage("`arks sandbox promote <id> [--onto <branch>]`".into()))?;
    let mut onto_branch: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--onto" if i + 1 < args.len() => {
                onto_branch = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox promote`"
                )));
            }
        }
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let rec = load_workspace_record(kstore.common_dir(), id)
        .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;
    let commit_oid = Oid::from_hex(&rec.current_commit_oid)
        .map_err(|e| CliError::Msg(format!("corrupt sandbox commit oid: {e}")))?;
    let env = kstore
        .get_or_synth_envelope(&repo, &commit_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let change_uid = env.change_uid.to_base32();

    kstore
        .pin_gc_keep_ref(&mut repo, &commit_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &commit_oid);

    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    materialize_commit_to_worktree(&repo, &commit_oid, prev_wc.as_ref())?;

    if let Some(ref br) = onto_branch {
        let full_ref = if br.starts_with("refs/") {
            br.clone()
        } else {
            format!("refs/heads/{br}")
        };
        let is_checked_out =
            colocated::current_symbolic_head(&repo).as_deref() == Some(full_ref.as_str());
        if is_checked_out {
            colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, Some(&full_ref))?;
        } else {
            repo.refs_mut().update(&full_ref, &commit_oid, None)?;
            colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, None)?;
        }
        view.refs
            .insert(full_ref, RefState::Resolved(commit_oid.to_hex()));
    } else {
        colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, None)?;
    }
    colocated::record_colocated_head_in_view(&repo, &mut view);

    view.visible_heads.insert(commit_oid.to_hex());
    view.workspaces.remove(id);
    view.workspaces.insert(
        cur_ws.clone(),
        WorkspaceView {
            workspace_id: cur_ws.clone(),
            commit_oid: commit_oid.to_hex(),
            change_uid: Some(change_uid.clone()),
        },
    );

    colocated::unregister_linked_worktree_for_workspace(&repo, id)?;
    if let Some(ref root) = rec.root_path {
        let _ = fs::remove_dir_all(root);
    }
    let _ = remove_workspace_record(kstore.common_dir(), id, true);
    remove_sandbox_marker(kstore.common_dir(), id);

    let op = kstore
        .journal()
        .commit_op(
            heads,
            &view,
            actor_arg.unwrap_or_else(default_actor),
            &cur_ws,
            vec!["arks".into(), "sandbox".into(), "promote".into(), id.into()],
            format!("promote sandbox `{id}` ({})", &commit_oid.to_hex()[..8]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "promoted_sandbox": id,
                "commit_oid": commit_oid.to_hex(),
                "change_uid": change_uid,
                "onto": onto_branch,
                "op_id": op.op_id,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Promoted sandbox `{id}` -> {} (k-{})",
            &commit_oid.to_hex()[..10],
            &change_uid[..8.min(change_uid.len())]
        );
    }
    Ok(())
}

fn cmd_sandbox_discard(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("sandbox discard")?;

    let mut target_id: Option<String> = None;
    let mut discard_all = false;
    let mut json_out = false;

    for a in args {
        match a.as_str() {
            "--all" => discard_all = true,
            "--json" => json_out = true,
            other if !other.starts_with('-') && target_id.is_none() => {
                target_id = Some(other.to_string());
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox discard`"
                )));
            }
        }
    }

    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut removed = Vec::new();
    let targets: Vec<WorkspaceRecord> = if discard_all {
        list_workspace_records(kstore.common_dir())
            .unwrap_or_default()
            .into_iter()
            .filter(|rec| is_sandbox_record(kstore.common_dir(), rec))
            .collect()
    } else if let Some(ref id) = target_id {
        let rec = load_workspace_record(kstore.common_dir(), id)
            .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;
        if !is_sandbox_record(kstore.common_dir(), &rec) {
            return Err(CliError::Msg(format!(
                "`{id}` is a user workspace, not an ephemeral sandbox; use `arks workspace remove {id}` instead"
            )));
        }
        vec![rec]
    } else {
        return Err(CliError::Usage(
            "`arks sandbox discard <id>` or `--all` required".into(),
        ));
    };

    for rec in targets {
        colocated::unregister_linked_worktree_for_workspace(&repo, &rec.workspace_id)?;
        if let Some(ref root) = rec.root_path {
            let _ = fs::remove_dir_all(root);
        }
        let _ = remove_workspace_record(kstore.common_dir(), &rec.workspace_id, true);
        remove_sandbox_marker(kstore.common_dir(), &rec.workspace_id);
        view.workspaces.remove(&rec.workspace_id);
        removed.push(rec.workspace_id);
    }

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &cur_ws,
            vec!["arks".into(), "sandbox".into(), "discard".into()],
            format!("discard {} sandbox(es)", removed.len()),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "discarded": removed,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Discarded {} sandbox(es)", removed.len());
    }
    Ok(())
}

#[derive(Debug, Serialize)]
struct SandboxListRow {
    id: String,
    tier: String,
    commit_oid: String,
    verified: bool,
    attestation_count: usize,
}

fn cmd_sandbox_list(args: &[String]) -> CliResult<()> {
    let json_out = args.iter().any(|a| a == "--json");
    let Some((_repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("sandbox list", json_out);
    };
    let records: Vec<WorkspaceRecord> = list_workspace_records(kstore.common_dir())
        .unwrap_or_default()
        .into_iter()
        .filter(|rec| is_sandbox_record(kstore.common_dir(), rec))
        .collect();
    let attestations = list_attestations(kstore.common_dir()).unwrap_or_default();

    let rows: Vec<SandboxListRow> = records
        .into_iter()
        .map(|r| {
            let matching: Vec<_> = attestations
                .iter()
                .filter(|a| a.commit_oid == r.current_commit_oid)
                .collect();
            let verified = matching.iter().any(|a| a.passed());
            SandboxListRow {
                id: r.workspace_id,
                tier: format!("{:?}", r.tier).to_ascii_lowercase(),
                commit_oid: r.current_commit_oid,
                verified,
                attestation_count: matching.len(),
            }
        })
        .collect();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if rows.is_empty() {
        println!("(no active sandboxes)");
    } else {
        for r in &rows {
            println!(
                "{}  [{}]  {}  {}",
                r.id,
                r.tier,
                &r.commit_oid[..10.min(r.commit_oid.len())],
                if r.verified {
                    "[VERIFIED]"
                } else {
                    "[unverified]"
                }
            );
        }
    }
    Ok(())
}

fn materialize_commit_to_dir(repo: &Repository, commit_oid: &Oid, dir: &Path) -> CliResult<()> {
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    let kind = repo.oid_kind();
    materialize_tree_rec(repo, kind, commit.tree, dir)
}

fn materialize_tree_rec(
    repo: &Repository,
    kind: OidKind,
    tree_oid: Oid,
    dir: &Path,
) -> CliResult<()> {
    let raw = repo.get_object(&tree_oid)?;
    if raw.kind != ObjectKind::Tree {
        return Ok(());
    }
    let tree = Tree::decode(&raw.payload, kind)?;
    for ent in tree.entries {
        let path = dir.join(&ent.name);
        match ent.mode {
            TreeMode::Tree => {
                fs::create_dir_all(&path)?;
                materialize_tree_rec(repo, kind, ent.oid, &path)?;
            }
            TreeMode::Gitlink => {
                // Preserve submodule directory placeholder without looking up submodule OID in superproject ODB.
                fs::create_dir_all(&path)?;
            }
            TreeMode::Symlink => {
                let blob = repo.get_object(&ent.oid)?;
                let _ = fs::remove_file(&path);
                #[cfg(unix)]
                {
                    let target_str = String::from_utf8_lossy(&blob.payload);
                    std::os::unix::fs::symlink(target_str.as_ref(), &path)?;
                }
                #[cfg(not(unix))]
                {
                    fs::write(&path, &blob.payload)?;
                }
            }
            TreeMode::Executable | TreeMode::File => {
                let blob = repo.get_object(&ent.oid)?;
                fs::write(&path, &blob.payload)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let perm = if ent.mode == TreeMode::Executable {
                        0o755
                    } else {
                        0o644
                    };
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(perm));
                }
            }
        }
    }
    Ok(())
}

fn write_dir_to_tree(
    repo: &mut Repository,
    root: &Path,
    base_commit: Option<&Oid>,
) -> CliResult<Oid> {
    let base_flat = match base_commit {
        Some(bc) => {
            let raw = repo.get_object(bc)?;
            let commit = Commit::decode(&raw.payload)?;
            Some(flatten_tree_local(repo, repo.oid_kind(), commit.tree)?)
        }
        None => None,
    };
    let mut flat = BTreeMap::new();
    collect_dir_blobs(repo, root, "", base_flat.as_ref(), &mut flat)?;
    let fmt = repo.object_format();
    arks_kinetic::write_flat_tree(repo, fmt, &flat).map_err(|e| CliError::Msg(e.to_string()))
}

fn collect_dir_blobs(
    repo: &mut Repository,
    dir: &Path,
    prefix: &str,
    base_flat: Option<&BTreeMap<String, (TreeMode, Oid)>>,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<()> {
    use arks_store::ObjectStore as _;
    let fmt = repo.object_format();
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = ent.path();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        // Use symlink_metadata (lstat) so symlinks are preserved verbatim and symlink loops never recurse.
        let meta = fs::symlink_metadata(&path)?;
        let ftype = meta.file_type();
        if ftype.is_symlink() {
            let target = fs::read_link(&path)?;
            #[cfg(unix)]
            let bytes = {
                use std::os::unix::ffi::OsStrExt;
                target.as_os_str().as_bytes().to_vec()
            };
            #[cfg(not(unix))]
            let bytes = target.to_string_lossy().as_bytes().to_vec();
            let oid = repo
                .store_mut()
                .put(fmt, &arks_object::RawObject::new(ObjectKind::Blob, bytes))?;
            out.insert(rel, (TreeMode::Symlink, oid));
        } else if ftype.is_dir() {
            if let Some(&(TreeMode::Gitlink, gitlink_oid)) = base_flat.and_then(|bf| bf.get(&rel)) {
                out.insert(rel, (TreeMode::Gitlink, gitlink_oid));
            } else {
                collect_dir_blobs(repo, &path, &rel, base_flat, out)?;
            }
        } else if ftype.is_file() {
            let bytes = fs::read(&path)?;
            let oid = repo
                .store_mut()
                .put(fmt, &arks_object::RawObject::new(ObjectKind::Blob, bytes))?;
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                if meta.permissions().mode() & 0o111 != 0 {
                    TreeMode::Executable
                } else {
                    TreeMode::File
                }
            };
            #[cfg(not(unix))]
            let mode = TreeMode::File;
            out.insert(rel, (mode, oid));
        }
    }
    Ok(())
}
