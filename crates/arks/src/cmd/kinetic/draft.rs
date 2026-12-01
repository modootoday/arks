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
            _ => i += 1,
        }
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

    let (tree_oid, parents) = match base_oid {
        Some(bo) => {
            let raw = repo.get_object(&bo)?;
            let c = Commit::decode(&raw.payload)?;
            (c.tree, vec![bo])
        }
        None => {
            let empty_tree = Tree::new(Vec::new())?.encode()?;
            let fmt = repo.object_format();
            let oid = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Tree, empty_tree))?;
            (oid, Vec::new())
        }
    };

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
