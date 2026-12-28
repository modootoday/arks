//! `arks draft`, `arks next`, and `arks prev` — anonymous stack drafting & navigation.

use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, load_view_and_dag, materialize_commit_to_worktree,
    materialize_commit_to_worktree_diff, open_kinetic_and_sync, resolve_single_rev,
    set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{ActorKind, ChangeUid, KineticCommitSpec, ProvenanceHeader, Visibility};
use arks_object::{Commit, ObjectKind, RawObject, Tree};
use arks_store::ObjectStore;

pub fn cmd_draft(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks draft [<base-rev>] [-m <msg>] [--intent <summary>] [--task <id>] [--agent <session>] [--json]\n\n\
             Create an anonymous Kinetic draft revision with a stable ChangeUid (also `arks kinetic draft`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("draft")?;

    let mut base_expr: Option<String> = None;
    let mut message = String::from("wip: kinetic draft\n");
    let mut intent: Option<String> = None;
    let mut task_ref: Option<String> = None;
    let mut agent_session: Option<String> = std::env::var("ARKS_AGENT_SESSION").ok();
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-m" | "--message" if i + 1 < args.len() => {
                message = format!("{}\n", args[i + 1].trim_end_matches('\n'));
                i += 2;
            }
            "-m" | "--message" => {
                return Err(CliError::Usage(format!(
                    "option `{}` requires a commit message",
                    args[i]
                )));
            }
            s if s.starts_with("--message=") => {
                message = format!("{}\n", s["--message=".len()..].trim_end_matches('\n'));
                i += 1;
            }
            "--intent" if i + 1 < args.len() => {
                intent = Some(args[i + 1].clone());
                i += 2;
            }
            "--task" if i + 1 < args.len() => {
                task_ref = Some(args[i + 1].clone());
                i += 2;
            }
            "--agent" if i + 1 < args.len() => {
                agent_session = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && base_expr.is_none() => {
                base_expr = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks draft`"
                )));
            }
        }
    }

    if let Ok(pre_repo) = crate::util::open_repo()
        && arks_kinetic::is_kinetic_enabled(pre_repo.common_dir())
        && let Ok(lanes) = arks_kinetic::list_lanes(pre_repo.common_dir())
        && !lanes.is_empty()
    {
        drop(pre_repo);
        let (mut pre_repo, pre_kstore, _) = open_kinetic_and_sync(false)?;
        if let Ok(wt) = crate::util::work_tree(&pre_repo) {
            let pre_ws = colocated::workspace_id_for_repo(&pre_repo);
            let _ = crate::cmd::kinetic::lane::auto_attribute_for_env_and_leases(
                &mut pre_repo,
                &pre_kstore,
                &wt,
                None,
                &default_actor(),
                &pre_ws,
            )?;
        }
    }

    if let Ok(mut guard_repo) = crate::util::open_repo()
        && let Some(msg) =
            crate::cmd::kinetic::lane::applied_lane_work_blocking_snapshot(&mut guard_repo, "draft")
    {
        return Err(CliError::Msg(msg));
    }

    let (mut repo, kstore, snap_report) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);

    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    let base_oid = if let Some(expr) = base_expr {
        Some(resolve_single_rev(&expr, &repo, &kstore, &dag, &view)?)
    } else {
        prev_wc
    };

    let (tree_oid, parents, base_parent_oid) = match base_oid {
        Some(bo) => {
            let raw = repo.get_object(&bo)?;
            let c = Commit::decode(&raw.payload)?;
            (c.tree, vec![bo], c.parents.first().copied())
        }
        None => {
            let empty_tree = Tree::new(Vec::new())?.encode()?;
            let fmt = repo.object_format();
            let oid = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Tree, empty_tree))?;
            (oid, Vec::new(), None)
        }
    };
    scan_draft_secrets(
        &repo,
        &tree_oid,
        base_parent_oid.as_ref(),
        snap_report.as_ref(),
    )?;

    let provenance = if intent.is_some() || task_ref.is_some() || agent_session.is_some() {
        Some(ProvenanceHeader {
            actor_kind: if agent_session.is_some() {
                ActorKind::Agent
            } else {
                ActorKind::Human
            },
            actor_id: default_actor(),
            session_id: agent_session,
            task_ref,
            intent_summary: intent,
            attestation_oids: Vec::new(),
        })
    } else {
        None
    };

    let sig = default_signature(&repo);
    let uid = ChangeUid::generate();
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let (new_oid, env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid,
            parents,
            author: sig.clone(),
            committer: sig,
            message,
            change_uid: uid,
            predecessors: Vec::new(),
            conflict_manifest: None,
            provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        None,
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &new_oid);

    let uid_str = env.change_uid.to_base32();
    let _index = super::user_staging::hold_index(&repo)?;
    if snap_report.is_some() {
        materialize_commit_to_worktree_diff(&repo, &new_oid, prev_wc.as_ref())?;
    } else {
        materialize_commit_to_worktree(&repo, &new_oid, prev_wc.as_ref())?;
    }
    colocated::sync_colocated_head_and_index(&mut repo, &new_oid, None)?;
    colocated::record_colocated_head_in_view(&repo, &mut view);
    set_workspace_head(&mut view, &ws_id, &new_oid, Some(uid_str.clone()));
    view.record_change_commit(&uid_str, &new_oid.to_hex(), None);
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &ws_id,
            vec!["arks".into(), "draft".into()],
            format!("create draft k-{}", &uid_str[..8.min(uid_str.len())]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": new_oid.to_hex(),
                "change_uid": uid_str,
                "short_change_uid": format!("k-{}", &uid_str[..8.min(uid_str.len())])
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Working copy now at draft k-{} ({})",
            &uid_str[..8.min(uid_str.len())],
            &new_oid.to_hex()[..8]
        );
    }
    Ok(())
}

const MAX_DRAFT_SECRET_FINDINGS: usize = 64;

fn secret_scan_enabled_for_draft(repo: &arks_repo::Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(explicit) = cfg.get_bool("arks.secretScan") {
        return explicit;
    }
    if let Ok(raw) = std::env::var("ARKS_SECRET_SCAN")
        && let Some(env_val) = arks_config::parse_bool(&raw)
    {
        return env_val;
    }
    true
}

fn scan_draft_secrets(
    repo: &arks_repo::Repository,
    tree_oid: &arks_oid::Oid,
    base_parent_oid: Option<&arks_oid::Oid>,
    snap_report: Option<&arks_kinetic::SnapshotReport>,
) -> CliResult<()> {
    if !secret_scan_enabled_for_draft(repo) {
        return Ok(());
    }
    let mut new_entries = Vec::new();
    crate::cmd::plumbing::flatten_tree_to_index(repo, tree_oid, "", &mut new_entries)?;
    let new_blobs: std::collections::BTreeMap<String, arks_oid::Oid> =
        new_entries.into_iter().map(|e| (e.path, e.oid)).collect();

    let mut parent_blobs = std::collections::BTreeMap::new();
    if let Some(p_oid) = base_parent_oid
        && let Ok(raw) = repo.get_object(p_oid)
        && raw.kind == ObjectKind::Commit
        && let Ok(c) = Commit::decode(&raw.payload)
    {
        let mut p_entries = Vec::new();
        if crate::cmd::plumbing::flatten_tree_to_index(repo, &c.tree, "", &mut p_entries).is_ok() {
            parent_blobs = p_entries.into_iter().map(|e| (e.path, e.oid)).collect();
        }
    }

    let wt = crate::util::work_tree(repo).ok();
    let mut policy =
        arks_object::secret_scan::SecretScanPolicy::load_for_repo(repo.common_dir(), wt.as_deref());
    if let Some(allow_oid) = new_blobs.get(arks_object::secret_scan::ALLOWLIST_FILENAME)
        && let Ok(raw) = repo.get_object(allow_oid)
        && raw.kind == ObjectKind::Blob
        && let Ok(text) = std::str::from_utf8(&raw.payload)
    {
        policy.load_allowlist_text(text);
    }

    let mut findings = Vec::new();
    for (path, oid) in &new_blobs {
        if findings.len() >= MAX_DRAFT_SECRET_FINDINGS {
            break;
        }
        if parent_blobs.get(path) == Some(oid) {
            continue;
        }
        let Ok(raw) = repo.get_object(oid) else {
            continue;
        };
        if raw.kind != ObjectKind::Blob {
            continue;
        }
        let mut cursor = std::io::Cursor::new(&raw.payload);
        if let Ok(mut blob_findings) =
            arks_object::secret_scan::scan_reader(&mut cursor, path, &policy)
        {
            let remaining = MAX_DRAFT_SECRET_FINDINGS.saturating_sub(findings.len());
            blob_findings.truncate(remaining);
            findings.extend(blob_findings);
        }
    }

    if let (Some(report), Some(wt_path)) = (snap_report, wt.as_deref()) {
        for sec in &report.secret_findings {
            if findings.len() >= MAX_DRAFT_SECRET_FINDINGS {
                break;
            }
            if new_blobs.contains_key(&sec.path) {
                continue;
            }
            let disk_path = wt_path.join(&sec.path);
            if let Ok(mut file) = std::fs::File::open(&disk_path)
                && let Ok(mut file_findings) =
                    arks_object::secret_scan::scan_reader(&mut file, &sec.path, &policy)
            {
                let remaining = MAX_DRAFT_SECRET_FINDINGS.saturating_sub(findings.len());
                file_findings.truncate(remaining);
                findings.extend(file_findings);
            }
        }
    }

    if findings.is_empty() {
        return Ok(());
    }
    if let Some(reason) = arks_object::secret_scan::SecretScanPolicy::bypass_reason_from_env() {
        eprintln!(
            "warning: [secret-scan] bypassed {} finding(s) in draft via ARKS_SECRET_SCAN_BYPASS (reason: {reason})",
            findings.len()
        );
        return Ok(());
    }
    Err(CliError::Msg(
        arks_object::secret_scan::format_remediation_message(&findings),
    ))
}

pub fn cmd_prev(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks prev [--json]\n\n\
             Move working copy `@` to the parent revision in the stack (also `arks kinetic prev`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("prev")?;

    let json_out = args.iter().any(|a| a == "--json");
    let (mut repo, kstore, snap_report) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let cur = colocated::current_wc_oid_for_repo(&repo, &view)
        .ok_or_else(|| CliError::Msg("no active working copy revision".into()))?;
    let parents = dag.parents_of(&cur.to_hex());
    let Some(first_parent_hex) = parents.first() else {
        return Err(CliError::Msg("already at root revision (no parent)".into()));
    };
    let target = arks_oid::Oid::from_hex(first_parent_hex)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &target)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let uid = env.change_uid.to_base32();

    let _index = super::user_staging::hold_index(&repo)?;
    if snap_report.is_some() {
        materialize_commit_to_worktree_diff(&repo, &target, Some(&cur))?;
    } else {
        materialize_commit_to_worktree(&repo, &target, Some(&cur))?;
    }
    colocated::sync_colocated_head_and_index(&mut repo, &target, None)?;
    colocated::record_colocated_head_in_view(&repo, &mut view);
    set_workspace_head(&mut view, &ws_id, &target, Some(uid.clone()));
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &ws_id,
            vec!["arks".into(), "prev".into()],
            format!("move @ to parent {}", &first_parent_hex[..8]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "direction": "prev",
                "commit_oid": target.to_hex(),
                "change_uid": uid
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Moved @ to k-{} ({})",
            &uid[..8.min(uid.len())],
            &first_parent_hex[..8]
        );
    }
    Ok(())
}

pub fn cmd_next(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks next [--json]\n\n\
             Move working copy `@` to the next child revision in the stack (also `arks kinetic next`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("next")?;

    let json_out = args.iter().any(|a| a == "--json");
    let (mut repo, kstore, snap_report) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let cur = colocated::current_wc_oid_for_repo(&repo, &view)
        .ok_or_else(|| CliError::Msg("no active working copy revision".into()))?;
    let mut children = dag.children_of(&cur.to_hex());
    children.sort();
    let Some(next_hex) = children.first() else {
        return Err(CliError::Msg(
            "already at tip of stack (no child revision)".into(),
        ));
    };
    let target = arks_oid::Oid::from_hex(next_hex)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &target)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let uid = env.change_uid.to_base32();

    let _index = super::user_staging::hold_index(&repo)?;
    if snap_report.is_some() {
        materialize_commit_to_worktree_diff(&repo, &target, Some(&cur))?;
    } else {
        materialize_commit_to_worktree(&repo, &target, Some(&cur))?;
    }
    colocated::sync_colocated_head_and_index(&mut repo, &target, None)?;
    colocated::record_colocated_head_in_view(&repo, &mut view);
    set_workspace_head(&mut view, &ws_id, &target, Some(uid.clone()));
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &ws_id,
            vec!["arks".into(), "next".into()],
            format!("move @ to child {}", &next_hex[..8]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "direction": "next",
                "commit_oid": target.to_hex(),
                "change_uid": uid
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Moved @ to k-{} ({})",
            &uid[..8.min(uid.len())],
            &next_hex[..8]
        );
    }
    Ok(())
}
