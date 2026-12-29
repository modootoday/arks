//! `arks sandbox`: Speculative Ephemeral Sandboxes & SHA-256-Chained Attestations (`K-Agent`).
//!
//! Subcommands (native `arks` personality only; OD-1 auto-enables Kinetic mode):
//! - `arks sandbox fork --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--profile <name>] [--dir <path>] [--share-cache[=<paths>]] [--overlay-ignored <paths>] [--recurse-submodules | --submodules <none|init|share>] [--json]`
//! - `arks sandbox write <id> <path> --content <text> [--json]`
//! - `arks sandbox commit <id> -m <msg> [--intent <txt>] [--task <id>] [--actor <id>] [--json]`
//! - `arks sandbox eval <id> [--policy <id>] [--actor <id>] [--overlay-ignored <paths>] [--confinement <auto|strict|none>] [--allow-network] [--pass-env <NAME>] [--timeout-secs <N>] [--max-memory-mb <N>] [--log <file>] [--json] -- <cmd...>`
//! - `arks sandbox promote <id> [--onto <branch> | --detach] [--force|-f] [--actor <id>] [--json]`
//! - `arks sandbox discard <id> [--all] [--json]`
//! - `arks sandbox list [--json]`
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9.1, §9.2.

use crate::cmd::kinetic::sandbox_confinement::{
    ConfinementMode, ConfinementOptions, DEFAULT_EVAL_TIMEOUT_SECS, execute_confined,
};
use crate::cmd::kinetic::ws_add_rules::{self, AddRules};
use crate::cmd::kinetic::ws_submodules::{self, SubmoduleSpawnMode, SubmoduleSpawnOutcome};
use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, emit_kinetic_disabled_notice, flatten_tree_local,
    load_view_and_dag, materialize_commit_to_worktree, open_kinetic_and_sync,
    open_kinetic_if_enabled, resolve_single_rev, wants_help_flag, ws_directory,
};
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_kinetic::{
    ActorKind, AttestationSpec, ChangeUid, InMemoryWorkspace, KineticCommitSpec,
    MAX_ATTESTATION_LOG_BYTES, ProvenanceHeader, RefState, ShareCacheConfig, SparseProfile,
    Visibility, WorkspaceRecord, WorkspaceTier, WorkspaceView, apply_overlay_to_tree,
    atomic::now_ms, atomic::sha256_hex, bind_shared_cache, bind_worktree_ignored_overlay,
    collect_managed_link_paths_for_worktree, format_bounded_output_bytes, list_attestations,
    list_workspace_records, load_workspace_overlay_paths, load_workspace_record,
    load_workspace_share_cache, materialize_sparse_cone,
    record_attestation_with_log_and_confinement, register_managed_info_excludes,
    remove_workspace_record, save_workspace_overlay_paths, save_workspace_record,
    save_workspace_share_cache, shared_cache_root_for_repo, spawn_in_memory_workspace,
    unlink_overlay_links, validate_share_cache_rel_path, verify_attestation_chain, workspaces_dir,
};
use arks_object::{Commit, ObjectKind, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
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
  fork    --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--profile <name>] [--dir <path>] [--share-cache[=<paths>]] [--overlay-ignored <paths>] [--recurse-submodules] [--submodules <none|init|share>] [--json]
  write   <id> <path> --content <text> [--json]
  commit  <id> -m <msg> [--intent <txt>] [--task <id>] [--actor <id>] [--json]
  eval    <id> [--policy <id>] [--actor <id>] [--overlay-ignored <paths>] [--confinement <auto|strict|none>] [--allow-network] [--pass-env <NAME>] [--timeout-secs <N>] [--max-memory-mb <N>] [--log <file>] [--json] -- <cmd...>
  promote <id> [--onto <branch> | --detach] [--actor <id>] [--json]
  discard (<id> | --all) [--json]       (alias: rm)
  list    [--json]                      (alias: ls)

Cache & overlay options:
  --share-cache[=<paths>]    Bind persistent shared cache dirs (seeded on first bind from main checkout; excluded from commits)
  --overlay-ignored <paths>  Symlink ignored dependency dirs from main checkout (real or symlinked source dirs; excluded from commits)";

struct EphemeralDir {
    path: PathBuf,
    linked_paths: Vec<String>,
}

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
        Ok(Self {
            path,
            linked_paths: Vec::new(),
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn register_links(&mut self, paths: Vec<String>) {
        self.linked_paths.extend(paths);
    }
}

impl Drop for EphemeralDir {
    fn drop(&mut self) {
        unlink_overlay_links(&self.path, &self.linked_paths);
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct OverlayGuard {
    root: PathBuf,
    linked_paths: Vec<String>,
}

impl Drop for OverlayGuard {
    fn drop(&mut self) {
        unlink_overlay_links(&self.root, &self.linked_paths);
    }
}

fn parse_rel_path_list(raw: &str, flag_name: &str) -> CliResult<Vec<String>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(CliError::Usage(format!(
                "invalid `{flag_name}` path list `{raw}`"
            )));
        }
        let norm =
            validate_share_cache_rel_path(trimmed).map_err(|e| CliError::Usage(e.to_string()))?;
        out.push(norm);
    }
    if out.is_empty() {
        return Err(CliError::Usage(format!(
            "invalid `{flag_name}` path list `{raw}`"
        )));
    }
    Ok(out)
}

fn append_unique_paths(dest: &mut Vec<String>, additions: Vec<String>) {
    let mut seen: BTreeSet<String> = dest.iter().cloned().collect();
    for p in additions {
        if seen.insert(p.clone()) {
            dest.push(p);
        }
    }
}

pub fn cmd_sandbox(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "fork" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox fork --count <N> [--from <rev>] [--prefix <p>] [--in-memory|--cow] [--profile <name>] [--dir <path>] [--share-cache[=<paths>]] [--overlay-ignored <paths>] [--recurse-submodules] [--submodules <none|init|share>] [--json]"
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
                    "Usage: arks sandbox eval <id> [--policy <id>] [--actor <id>] [--overlay-ignored <paths>] [--log <file>] [--json] -- <cmd...>"
                );
                return Ok(());
            }
            cmd_sandbox_eval(rest)
        }
        "promote" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks sandbox promote <id> [--onto <branch>] [--force|-f] [--actor <id>] [--json]"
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
    let mut profile_name: Option<String> = None;
    let mut dir_override: Option<PathBuf> = None;
    let mut share_cache_cfg: Option<ShareCacheConfig> = None;
    let mut overlay_paths: Vec<String> = Vec::new();
    let mut sub_mode = SubmoduleSpawnMode::None;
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
            "--profile" if i + 1 < args.len() => {
                profile_name = Some(args[i + 1].clone());
                i += 2;
            }
            "--dir" if i + 1 < args.len() => {
                dir_override = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--share-cache" => {
                share_cache_cfg = Some(ShareCacheConfig::default_enabled());
                i += 1;
            }
            other if other.starts_with("--share-cache=") => {
                let raw = other.trim_start_matches("--share-cache=");
                let paths = parse_rel_path_list(raw, "--share-cache")?;
                let cfg = ShareCacheConfig::with_paths(paths)
                    .map_err(|e| CliError::Usage(e.to_string()))?;
                share_cache_cfg = Some(cfg);
                i += 1;
            }
            "--overlay-ignored" if i + 1 < args.len() => {
                let paths = parse_rel_path_list(&args[i + 1], "--overlay-ignored")?;
                append_unique_paths(&mut overlay_paths, paths);
                i += 2;
            }
            other if other.starts_with("--overlay-ignored=") => {
                let raw = other.trim_start_matches("--overlay-ignored=");
                let paths = parse_rel_path_list(raw, "--overlay-ignored")?;
                append_unique_paths(&mut overlay_paths, paths);
                i += 1;
            }
            "--recurse-submodules" => {
                sub_mode = SubmoduleSpawnMode::Init;
                i += 1;
            }
            "--submodules" => {
                let raw = args.get(i + 1).ok_or_else(|| {
                    CliError::Usage(
                        "option `--submodules` requires `none`, `init`, or `share`".into(),
                    )
                })?;
                sub_mode = SubmoduleSpawnMode::parse(raw)?;
                i += 2;
            }
            other if other.starts_with("--submodules=") => {
                sub_mode = SubmoduleSpawnMode::parse(other.trim_start_matches("--submodules="))?;
                i += 1;
            }
            "--cow" => {
                use_cow = true;
                i += 1;
            }
            "--in-memory" | "--mem" => {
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
    if dir_override.is_some() && !use_cow {
        return Err(CliError::Usage(
            "`--dir` is only supported with `--cow`".into(),
        ));
    }
    if dir_override.is_some() && count != 1 {
        return Err(CliError::Usage("`--dir` requires `--count 1`".into()));
    }
    if sub_mode != SubmoduleSpawnMode::None && !use_cow {
        return Err(CliError::Usage(
            "`--recurse-submodules` / `--submodules` require `--cow` sandbox storage".into(),
        ));
    }

    // OD-1: `arks sandbox` enables Kinetic mode automatically.
    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let dir = dir_override.as_deref();
    let (places, _locks) = ws_directory::reserve(&repo, (&prefix, count), use_cow, dir)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let base_oid = match from_rev.as_deref() {
        Some(expr) => resolve_single_rev(expr, &repo, &kstore, &dag, &view)?,
        None => colocated::current_wc_oid_for_repo(&repo, &view)
            .or_else(|| repo.refs().resolve("HEAD").ok())
            .ok_or_else(|| CliError::Msg("cannot fork sandbox: unborn repository".into()))?,
    };

    let primary_wt = work_tree(&repo).ok().filter(|p| p.is_dir());
    if !overlay_paths.is_empty() && primary_wt.is_none() {
        return Err(CliError::Msg(
            "`--overlay-ignored` requires a non-bare repository worktree".into(),
        ));
    }

    let profile = match profile_name.as_deref() {
        Some(pname) => Some(
            SparseProfile::load_resolved_from_tree(&repo, &base_oid, pname)
                .or_else(|_| {
                    work_tree(&repo)
                        .map_err(|e| arks_kinetic::KineticError::InvalidFormat(e.to_string()))
                        .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, pname))
                })
                .map_err(|e| CliError::Msg(e.to_string()))?,
        ),
        None => None,
    };

    let effective_share_paths = match share_cache_cfg.as_ref() {
        Some(sc_cfg) => sc_cfg
            .effective_paths(profile.as_ref())
            .map_err(|e| CliError::Msg(e.to_string()))?,
        None => Vec::new(),
    };
    let share_cache_root = if share_cache_cfg.is_some() {
        Some(
            shared_cache_root_for_repo(repo.common_dir())
                .map_err(|e| CliError::Msg(e.to_string()))?,
        )
    } else {
        None
    };

    struct ForkedSandboxRow {
        record: WorkspaceRecord,
        shared_cache_paths: Vec<String>,
        overlay_ignored_paths: Vec<String>,
        submodules_mode: SubmoduleSpawnMode,
        submodules_populated: Vec<String>,
        submodules_skipped: Vec<String>,
    }

    let mut spawned: Vec<ForkedSandboxRow> = Vec::with_capacity(count);
    for (id, wt_dir) in places {
        if let Some(wt_dir) = wt_dir {
            let cow_src = primary_wt.as_deref();
            materialize_sparse_cone(
                &repo,
                &base_oid,
                &wt_dir,
                profile.as_ref(),
                cow_src,
                super::ws::clone_cow_helper,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
            if profile.is_some() {
                colocated::register_fresh_linked_worktree_for_workspace_with_profile(
                    &repo,
                    &id,
                    &wt_dir,
                    &base_oid,
                    profile.as_ref(),
                )?;
            } else {
                colocated::register_linked_worktree_for_workspace(&repo, &id, &wt_dir, &base_oid)?;
            }

            let sub_outcome = if sub_mode != SubmoduleSpawnMode::None {
                ws_submodules::materialize_workspace_submodules(
                    &repo,
                    &id,
                    &base_oid,
                    &wt_dir,
                    profile.as_ref(),
                    WorkspaceTier::Cow,
                    sub_mode,
                    super::ws::clone_cow_helper,
                )?
            } else {
                SubmoduleSpawnOutcome::default()
            };

            let mut bound_sc = Vec::new();
            if let Some(ref cache_root) = share_cache_root {
                match bind_shared_cache(
                    repo.common_dir(),
                    primary_wt.as_deref(),
                    &wt_dir,
                    &effective_share_paths,
                ) {
                    Ok(bound) => {
                        save_workspace_share_cache(kstore.common_dir(), &id, &bound, cache_root)
                            .map_err(|e| CliError::Msg(e.to_string()))?;
                        let _ = register_managed_info_excludes(kstore.common_dir(), &bound);
                        bound_sc = bound;
                    }
                    Err(e) => {
                        let _ = colocated::unregister_linked_worktree_for_workspace(&repo, &id);
                        let _ = fs::remove_dir_all(&wt_dir);
                        return Err(CliError::Msg(e.to_string()));
                    }
                }
            }

            let mut bound_ov = Vec::new();
            if !overlay_paths.is_empty()
                && let Some(ref src_wt) = primary_wt
            {
                match bind_worktree_ignored_overlay(src_wt, &wt_dir, &overlay_paths) {
                    Ok(bound) => {
                        save_workspace_overlay_paths(kstore.common_dir(), &id, &bound)
                            .map_err(|e| CliError::Msg(e.to_string()))?;
                        let _ = register_managed_info_excludes(kstore.common_dir(), &bound);
                        bound_ov = bound;
                    }
                    Err(e) => {
                        unlink_overlay_links(&wt_dir, &bound_sc);
                        let _ = colocated::unregister_linked_worktree_for_workspace(&repo, &id);
                        let _ = fs::remove_dir_all(&wt_dir);
                        return Err(CliError::Msg(e.to_string()));
                    }
                }
            }

            let uid = ChangeUid::generate().to_base32();
            let rec = WorkspaceRecord {
                workspace_id: id.clone(),
                tier: WorkspaceTier::Cow,
                base_commit_oid: base_oid.to_hex(),
                current_commit_oid: base_oid.to_hex(),
                profile: profile_name.clone(),
                root_path: Some(colocated::normalize_git_path(&wt_dir)),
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
            spawned.push(ForkedSandboxRow {
                record: rec,
                shared_cache_paths: bound_sc,
                overlay_ignored_paths: bound_ov,
                submodules_mode: sub_mode,
                submodules_populated: sub_outcome.populated,
                submodules_skipped: sub_outcome.skipped,
            });
        } else {
            let mut rec = spawn_in_memory_workspace(&repo, &id, base_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            if profile_name.is_some() {
                rec.profile = profile_name.clone();
                save_workspace_record(kstore.common_dir(), &rec)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
            }
            if let Some(ref cache_root) = share_cache_root {
                save_workspace_share_cache(
                    kstore.common_dir(),
                    &id,
                    &effective_share_paths,
                    cache_root,
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;
            }
            if !overlay_paths.is_empty() {
                save_workspace_overlay_paths(kstore.common_dir(), &id, &overlay_paths)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
            }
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
            spawned.push(ForkedSandboxRow {
                record: rec,
                shared_cache_paths: effective_share_paths.clone(),
                overlay_ignored_paths: overlay_paths.clone(),
                submodules_mode: SubmoduleSpawnMode::None,
                submodules_populated: Vec::new(),
                submodules_skipped: Vec::new(),
            });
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
                "sandboxes": spawned.iter().map(|s| {
                    let mut row = serde_json::json!({
                        "id": s.record.workspace_id,
                        "tier": format!("{:?}", s.record.tier).to_ascii_lowercase(),
                        "commit_oid": s.record.current_commit_oid,
                        "root_path": s.record.root_path,
                        "profile": s.record.profile,
                        "shared_cache_paths": s.shared_cache_paths,
                        "overlay_ignored_paths": s.overlay_ignored_paths,
                    });
                    if s.submodules_mode != SubmoduleSpawnMode::None {
                        row["submodules_mode"] = serde_json::json!(s.submodules_mode.as_str());
                        row["submodules_populated"] = serde_json::json!(s.submodules_populated);
                        row["submodules_skipped"] = serde_json::json!(s.submodules_skipped);
                    }
                    row
                }).collect::<Vec<_>>()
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
            println!("  {}  [{:?}]", s.record.workspace_id, s.record.tier);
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
    let directory = rec.directory().map(Path::to_path_buf);
    if directory.is_none() && rec.in_memory.is_none() {
        return Err(CliError::Msg(format!(
            "sandbox `{id}` has no storage backing"
        )));
    }
    ws_add_rules::note_written(&repo, &mut rec, &norm)?;
    if let Some(mut mem) = rec.in_memory.take() {
        ws_directory::note(&repo, &rec, &mut mem);
        mem.write_file(&norm, body.as_bytes().to_vec(), TreeMode::File)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        rec.in_memory = Some(mem);
        save_workspace_record(kstore.common_dir(), &rec)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    if let Some(root) = directory {
        let full = root.join(&norm);
        if let Some(p) = full.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&full, body.as_bytes())?;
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

    // The files of a directory are committed, not the overlay of `ws exec`.
    let beside = match rec.directory() {
        Some(_) => rec.in_memory.take(),
        None => None,
    };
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
        let root = Path::new(root);
        let _index = colocated::hold_workspace_index(&repo, id)?;
        let (parent_oid, outside) = ws_directory::prepare(&repo, &rec, root, beside.as_ref())?;
        let overlay = beside.as_ref();
        let new_tree = write_dir_to_tree(&mut repo, root, &parent_oid, id, &outside, overlay)?;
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
        ws_directory::advance(&mut repo, &rec, root, [&parent_oid, &oid])?;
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
        CliError::Usage("`arks sandbox eval <id> [--policy <p>] [--overlay-ignored <paths>] [--confinement <auto|strict|none>] [--allow-network] [--pass-env <NAME>] [--timeout-secs <N>] [--max-memory-mb <N>] [--log <file>] -- <cmd...>`".into())
    })?;
    let mut policy_id = "sandbox-eval".to_string();
    let mut actor_arg: Option<String> = None;
    let mut eval_overlay_paths: Vec<String> = Vec::new();
    let mut confinement_mode = match std::env::var("ARKS_SANDBOX_CONFINEMENT") {
        Ok(raw) if !raw.trim().is_empty() => ConfinementMode::parse(&raw)?,
        _ => ConfinementMode::Auto,
    };
    let mut allow_network = false;
    let mut pass_env: BTreeSet<String> = BTreeSet::new();
    let mut timeout_secs = DEFAULT_EVAL_TIMEOUT_SECS;
    let mut max_memory_mb: Option<u64> = None;
    let mut log_file: Option<PathBuf> = None;
    let mut json_out = false;
    let mut cmd_vec: Vec<String> = Vec::new();

    let parse_positive_u64 = |raw: &str, flag: &str| -> CliResult<u64> {
        let v: u64 = raw
            .trim()
            .parse()
            .map_err(|_| CliError::Usage(format!("invalid `{flag}` value `{raw}`")))?;
        if v == 0 {
            return Err(CliError::Usage(format!(
                "`{flag}` must be greater than zero"
            )));
        }
        Ok(v)
    };
    let append_pass_env = |set: &mut BTreeSet<String>, raw: &str| {
        for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            set.insert(item.to_string());
        }
    };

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
            "--overlay-ignored" if i + 1 < args.len() => {
                let paths = parse_rel_path_list(&args[i + 1], "--overlay-ignored")?;
                append_unique_paths(&mut eval_overlay_paths, paths);
                i += 2;
            }
            other if other.starts_with("--overlay-ignored=") => {
                let raw = other.trim_start_matches("--overlay-ignored=");
                let paths = parse_rel_path_list(raw, "--overlay-ignored")?;
                append_unique_paths(&mut eval_overlay_paths, paths);
                i += 1;
            }
            "--confinement" if i + 1 < args.len() => {
                confinement_mode = ConfinementMode::parse(&args[i + 1])?;
                i += 2;
            }
            other if other.starts_with("--confinement=") => {
                confinement_mode =
                    ConfinementMode::parse(other.trim_start_matches("--confinement="))?;
                i += 1;
            }
            "--allow-network" => {
                allow_network = true;
                i += 1;
            }
            "--pass-env" if i + 1 < args.len() => {
                append_pass_env(&mut pass_env, &args[i + 1]);
                i += 2;
            }
            other if other.starts_with("--pass-env=") => {
                append_pass_env(&mut pass_env, other.trim_start_matches("--pass-env="));
                i += 1;
            }
            "--timeout-secs" if i + 1 < args.len() => {
                timeout_secs = parse_positive_u64(&args[i + 1], "--timeout-secs")?;
                i += 2;
            }
            other if other.starts_with("--timeout-secs=") => {
                timeout_secs = parse_positive_u64(
                    other.trim_start_matches("--timeout-secs="),
                    "--timeout-secs",
                )?;
                i += 1;
            }
            "--max-memory-mb" if i + 1 < args.len() => {
                max_memory_mb = Some(parse_positive_u64(&args[i + 1], "--max-memory-mb")?);
                i += 2;
            }
            other if other.starts_with("--max-memory-mb=") => {
                max_memory_mb = Some(parse_positive_u64(
                    other.trim_start_matches("--max-memory-mb="),
                    "--max-memory-mb",
                )?);
                i += 1;
            }
            "--log" if i + 1 < args.len() => {
                log_file = Some(PathBuf::from(&args[i + 1]));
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

    let primary_wt = work_tree(&repo).ok().filter(|p| p.is_dir());
    let saved_share_cache = load_workspace_share_cache(kstore.common_dir(), id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let mut combined_overlays = load_workspace_overlay_paths(kstore.common_dir(), id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    append_unique_paths(&mut combined_overlays, eval_overlay_paths.clone());

    if ((rec.root_path.is_some() && !eval_overlay_paths.is_empty())
        || (rec.root_path.is_none() && !combined_overlays.is_empty()))
        && primary_wt.is_none()
    {
        return Err(CliError::Msg(
            "`--overlay-ignored` requires a non-bare repository worktree".into(),
        ));
    }

    // Prepare isolated execution directory (ephemeral dir for Tier 1A in-memory; auto-cleaned).
    let mut temp_guard: Option<EphemeralDir> = None;
    let mut eval_overlay_guard: Option<OverlayGuard> = None;
    let run_dir = if let Some(ref root) = rec.root_path {
        let root_path = PathBuf::from(root);
        if !eval_overlay_paths.is_empty()
            && let Some(ref src_wt) = primary_wt
        {
            let bound = bind_worktree_ignored_overlay(src_wt, &root_path, &eval_overlay_paths)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            if !bound.is_empty() {
                eval_overlay_guard = Some(OverlayGuard {
                    root: root_path.clone(),
                    linked_paths: bound,
                });
            }
        }
        root_path
    } else {
        let mut td = EphemeralDir::create(id)?;
        let profile = match rec.profile.as_deref() {
            Some(pname) => Some(
                SparseProfile::load_resolved_from_tree(&repo, &commit_oid, pname)
                    .or_else(|_| {
                        work_tree(&repo)
                            .map_err(|e| arks_kinetic::KineticError::InvalidFormat(e.to_string()))
                            .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, pname))
                    })
                    .map_err(|e| CliError::Msg(e.to_string()))?,
            ),
            None => None,
        };
        if let Some(ref prof) = profile {
            materialize_sparse_cone(
                &repo,
                &commit_oid,
                td.path(),
                Some(prof),
                primary_wt.as_deref(),
                super::ws::clone_cow_helper,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        } else {
            materialize_commit_to_dir(&repo, &commit_oid, td.path())?;
        }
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
        if let Some(ref sc) = saved_share_cache
            && !sc.shared_cache_paths.is_empty()
        {
            let bound = bind_shared_cache(
                repo.common_dir(),
                primary_wt.as_deref(),
                td.path(),
                &sc.shared_cache_paths,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
            td.register_links(bound);
        }
        if !combined_overlays.is_empty()
            && let Some(ref src_wt) = primary_wt
        {
            let bound = bind_worktree_ignored_overlay(src_wt, td.path(), &combined_overlays)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            td.register_links(bound);
        }
        let p = td.path().to_path_buf();
        temp_guard = Some(td);
        p
    };

    let mut extra_rw_dirs: Vec<PathBuf> = Vec::new();
    if let Some(ref sc) = saved_share_cache {
        for rel in &sc.shared_cache_paths {
            let link_path = run_dir.join(rel);
            if let Ok(target) = fs::canonicalize(&link_path) {
                extra_rw_dirs.push(target);
            }
        }
    }
    let mut extra_ro_dirs: Vec<PathBuf> = Vec::new();
    for rel in &combined_overlays {
        let link_path = run_dir.join(rel);
        if let Ok(target) = fs::canonicalize(&link_path) {
            extra_ro_dirs.push(target);
        }
    }
    let cmd_candidate = Path::new(&cmd_vec[0]);
    if (cmd_candidate.is_absolute() || cmd_vec[0].contains('/'))
        && let Ok(canon_cmd) = fs::canonicalize(cmd_candidate)
        && !canon_cmd.starts_with(fs::canonicalize(&run_dir).unwrap_or_else(|_| run_dir.clone()))
    {
        extra_ro_dirs.push(canon_cmd);
    }

    let confinement_opts = ConfinementOptions {
        mode: confinement_mode,
        allow_network,
        pass_env,
        timeout_secs,
        max_memory_mb,
        sandbox_id: id.to_string(),
        run_dir: run_dir.clone(),
        common_dir: kstore.common_dir().to_path_buf(),
        git_dir: repo.git_dir().to_path_buf(),
        extra_rw_dirs,
        extra_ro_dirs,
    };

    // Execute caller-supplied verification command inside the confined sandbox directory.
    let exec_res = execute_confined(&cmd_vec, &confinement_opts)?;
    drop(eval_overlay_guard);
    drop(temp_guard);

    let exit_code = exec_res.exit_code;
    let mut combined = exec_res.stdout.clone();
    combined.extend_from_slice(&exec_res.stderr);
    let stdout_digest = sha256_hex(&combined);

    let mut formatted_log = Vec::with_capacity(combined.len().min(MAX_ATTESTATION_LOG_BYTES + 64));
    if exec_res.stderr.is_empty() {
        formatted_log.extend_from_slice(&exec_res.stdout);
    } else if exec_res.stdout.is_empty() {
        formatted_log.extend_from_slice(&exec_res.stderr);
    } else {
        formatted_log.extend_from_slice(&exec_res.stdout);
        if !formatted_log.ends_with(b"\n") {
            formatted_log.push(b'\n');
        }
        formatted_log.extend_from_slice(b"--- stderr ---\n");
        formatted_log.extend_from_slice(&exec_res.stderr);
    }

    // `list_attestations` returns newest-first; pick the first match to build a linear chain.
    let prev = list_attestations(kstore.common_dir())
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|a| a.change_uid == change_uid)
                .map(|a| a.attest_oid)
        });

    let (att, saved_log_path, log_truncated) = record_attestation_with_log_and_confinement(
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
        Some(&formatted_log),
        Some(exec_res.confinement.clone()),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    if let (Some(user_log), Some(saved_path)) = (log_file.as_ref(), saved_log_path.as_ref()) {
        if let Some(parent) = user_log.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::copy(saved_path, user_log)?;
    }
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &commit_oid);

    let chain_len = verify_attestation_chain(kstore.common_dir(), &att.attest_oid)
        .map(|c| c.len())
        .unwrap_or(0);

    let stream_cap = MAX_ATTESTATION_LOG_BYTES / 2;
    let (stdout_str, out_trunc) = format_bounded_output_bytes(&exec_res.stdout, stream_cap);
    let (stderr_str, err_trunc) = format_bounded_output_bytes(&exec_res.stderr, stream_cap);
    let output_truncated = log_truncated || out_trunc || err_trunc;
    let log_path_str = saved_log_path
        .as_ref()
        .map(|p| colocated::normalize_git_path(p));

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": exit_code == 0,
                "sandbox_id": id,
                "attestation": att,
                "confinement": exec_res.confinement,
                "timed_out": exec_res.timed_out,
                "chain_length": chain_len,
                "log_path": log_path_str,
                "stdout": stdout_str,
                "stderr": stderr_str,
                "output_truncated": output_truncated,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Sandbox `{id}` eval {}: attest={} chain={} policy={} conf={}({}) log={}",
            if exit_code == 0 { "PASS" } else { "FAIL" },
            &att.attest_oid[..12],
            chain_len,
            att.policy_id,
            exec_res.confinement.backend,
            if exec_res.confinement.enforced {
                "enforced"
            } else {
                "unconfined"
            },
            log_path_str.as_deref().unwrap_or("<none>")
        );
    }

    if exit_code != 0 {
        if json_out {
            return Err(CliError::silent(1));
        }
        let diag_src = if !stderr_str.trim().is_empty() {
            stderr_str.trim()
        } else {
            stdout_str.trim()
        };
        let excerpt: String = diag_src.chars().take(512).collect();
        return Err(CliError::Msg(if excerpt.is_empty() {
            format!(
                "sandbox `{id}` verification exited with code {exit_code} (log: {})",
                log_path_str.as_deref().unwrap_or("<none>")
            )
        } else {
            format!(
                "sandbox `{id}` verification exited with code {exit_code} (log: {}): {excerpt}",
                log_path_str.as_deref().unwrap_or("<none>")
            )
        }));
    }
    Ok(())
}

fn cmd_sandbox_promote(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks sandbox promote <id> [--onto <branch> | --detach] [--force|-f] [--actor <id>] [--json]"
        );
        return Ok(());
    }
    colocated::preflight_mutation("sandbox promote")?;

    let id = args.first().ok_or_else(|| {
        CliError::Usage("`arks sandbox promote <id> [--onto <branch> | --detach]`".into())
    })?;
    let mut onto_branch: Option<String> = None;
    let mut detach = false;
    let mut force = false;
    let mut actor_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--onto" if i + 1 < args.len() => {
                onto_branch = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--onto=") => {
                onto_branch = Some(s["--onto=".len()..].to_string());
                i += 1;
            }
            "--detach" => {
                detach = true;
                i += 1;
            }
            "--force" | "-f" => {
                force = true;
                i += 1;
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
    if detach && onto_branch.is_some() {
        return Err(CliError::Usage(
            "`--onto` and `--detach` cannot be combined in `arks sandbox promote`".into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let rec = load_workspace_record(kstore.common_dir(), id)
        .map_err(|_| CliError::Msg(format!("sandbox `{id}` not found")))?;
    let commit_oid = Oid::from_hex(&rec.current_commit_oid)
        .map_err(|e| CliError::Msg(format!("corrupt sandbox commit oid: {e}")))?;
    if !force {
        ws_directory::refuse_promote(&repo, &rec, true)?;
    }
    let env = kstore
        .get_or_synth_envelope(&repo, &commit_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let change_uid = env.change_uid.to_base32();

    let head_before_sym = colocated::current_symbolic_head(&repo);
    let head_before_oid = repo.head_oid().ok().map(|o| o.to_hex());
    let head_before_label = head_before_sym
        .clone()
        .or_else(|| head_before_oid.clone())
        .unwrap_or_else(|| "unborn".to_string());
    let policy_attach_head = work_tree(&repo)
        .ok()
        .and_then(|wt| arks_config::RepoPolicy::discover(&wt).ok().flatten())
        .and_then(|p| p.trunk.attach_head);

    let effective_onto: Option<String> = if let Some(ref br) = onto_branch {
        Some(br.clone())
    } else if detach || policy_attach_head == Some(false) {
        None
    } else {
        head_before_sym.clone()
    };

    kstore
        .pin_gc_keep_ref(&mut repo, &commit_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &commit_oid);

    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    // Write only what the promoted commit changes relative to the checkout, so
    // uncommitted edits and applied lane content elsewhere stay in place (#995).
    let commit_tree = |oid: &Oid| -> Option<Oid> {
        let raw = repo.get_object(oid).ok()?;
        arks_object::Commit::decode(&raw.payload)
            .ok()
            .map(|c| c.tree)
    };
    let _index = super::user_staging::hold_index(&repo)?;
    match (
        prev_wc.as_ref().and_then(commit_tree),
        commit_tree(&commit_oid),
    ) {
        (Some(prev_tree), Some(target_tree)) => {
            let blocking = crate::cmd::kinetic::worktree_paths_blocking_tree_change(
                &repo,
                prev_tree,
                target_tree,
            )?;
            if !blocking.is_empty() {
                return Err(CliError::Msg(format!(
                    "Your local changes to the following files would be overwritten by sandbox promote:
  {}
Please commit your changes or stash them before you promote.",
                    blocking.join("
  ")
                )));
            }
            crate::cmd::kinetic::materialize_tree_difference(&repo, prev_tree, target_tree)?;
        }
        _ => materialize_commit_to_worktree(&repo, &commit_oid, prev_wc.as_ref())?,
    }

    if let Some(ref br) = effective_onto {
        let full_ref = if br.starts_with("refs/") {
            br.clone()
        } else {
            format!("refs/heads/{br}")
        };
        let is_checked_out = !detach
            && colocated::current_symbolic_head(&repo).as_deref() == Some(full_ref.as_str());
        if is_checked_out {
            colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, Some(&full_ref))?;
        } else {
            colocated::cas_update_ref(&mut repo, &full_ref, &commit_oid)?;
            colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, None)?;
        }
        view.refs
            .insert(full_ref, RefState::Resolved(commit_oid.to_hex()));
    } else {
        colocated::sync_colocated_head_and_index(&mut repo, &commit_oid, None)?;
    }
    colocated::record_colocated_head_in_view(&repo, &mut view);
    let head_after_sym = colocated::current_symbolic_head(&repo);
    let head_after_oid = repo.head_oid().ok().map(|o| o.to_hex());
    let head_after_label = head_after_sym
        .clone()
        .or_else(|| head_after_oid.clone())
        .unwrap_or_else(|| "detached".to_string());
    let head_detached = head_after_sym.is_none();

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

    ws_submodules::cleanup_workspace_submodule_keeps(&repo, id);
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
                "onto": effective_onto,
                "head_before": head_before_label,
                "head_after": head_after_label,
                "head_before_oid": head_before_oid,
                "head_after_oid": head_after_oid,
                "detached": head_detached,
                "op_id": op.op_id,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let head_desc = match head_after_sym.as_deref() {
            Some(sym) => format!("attached to `{sym}`"),
            None => format!("detached (from `{head_before_label}`)"),
        };
        println!(
            "Promoted sandbox `{id}` -> {} (k-{}; HEAD {head_desc})",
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
        if let Some(ref root) = rec.root_path {
            let root_path = Path::new(root);
            if let Ok(Some(sc)) = load_workspace_share_cache(kstore.common_dir(), &rec.workspace_id)
            {
                unlink_overlay_links(root_path, &sc.shared_cache_paths);
            }
            if let Ok(ov) = load_workspace_overlay_paths(kstore.common_dir(), &rec.workspace_id) {
                unlink_overlay_links(root_path, &ov);
            }
        }
        ws_submodules::cleanup_workspace_submodule_keeps(&repo, &rec.workspace_id);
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
    if wants_help_flag(args) {
        println!("Usage: arks sandbox list [--json]");
        return Ok(());
    }
    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sandbox list`"
                )));
            }
        }
    }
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
    base_commit: &Oid,
    sandbox_id: &str,
    outside: &BTreeSet<String>,
    overlay: Option<&InMemoryWorkspace>,
) -> CliResult<Oid> {
    let raw = repo.get_object(base_commit)?;
    let commit = Commit::decode(&raw.payload)?;
    let base_flat = flatten_tree_local(repo, repo.oid_kind(), commit.tree)?;
    let managed_links =
        collect_managed_link_paths_for_worktree(repo.common_dir(), root, Some(sandbox_id));
    let mut flat = BTreeMap::new();
    let mut rules = AddRules::new(repo, sandbox_id, root, base_flat.keys(), overlay)?;
    collect_dir_blobs(
        repo,
        root,
        "",
        &base_flat,
        &managed_links,
        &mut rules,
        &mut flat,
    )?;
    rules.check()?;
    for (path, entry) in base_flat {
        if outside.contains(&path) {
            flat.entry(path).or_insert(entry);
        }
    }
    let fmt = repo.object_format();
    arks_kinetic::write_flat_tree(repo, fmt, &flat).map_err(|e| CliError::Msg(e.to_string()))
}

fn collect_dir_blobs(
    repo: &mut Repository,
    dir: &Path,
    prefix: &str,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    managed_links: &BTreeSet<String>,
    rules: &mut AddRules,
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
        if rules.leave_out(&rel, ftype.is_dir()) {
            continue;
        }
        if ftype.is_symlink() {
            if managed_links.contains(&rel) && !base_flat.contains_key(&rel) {
                continue;
            }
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
            if managed_links.contains(&rel) {
                // A bound cache directory materialized as a real directory of links.
                let dir_prefix = format!("{rel}/");
                let mut after = base_flat.range(dir_prefix.clone()..);
                let next = after.next();
                let tracked = next.is_some_and(|(k, _)| k.starts_with(&dir_prefix));
                if !tracked {
                    continue;
                }
            }
            let base_gitlink = match base_flat.get(&rel) {
                Some(&(TreeMode::Gitlink, oid)) => Some(oid),
                _ => None,
            };
            let has_dot_git = fs::symlink_metadata(path.join(".git")).is_ok();
            if base_gitlink.is_some() || has_dot_git {
                if let Some(head_oid) = arks_kinetic::resolve_submodule_head(&path, repo.oid_kind())
                {
                    out.insert(rel, (TreeMode::Gitlink, head_oid));
                } else if let Some(gitlink_oid) = base_gitlink {
                    out.insert(rel, (TreeMode::Gitlink, gitlink_oid));
                }
            } else {
                collect_dir_blobs(repo, &path, &rel, base_flat, managed_links, rules, out)?;
            }
        } else if ftype.is_file() {
            let old = base_flat.get(&rel).map(|(_, oid)| oid);
            let bytes = rules.stored(repo, &rel, old, fs::read(&path)?);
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
