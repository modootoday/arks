//! `arks amend [--to <rev>] [-m <msg>]`: amends `@` or folds `@` into an ancestor
//! revision `<rev>` and automatically restacks all mutable descendants non-modally!

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, default_signature, load_view_and_dag,
    materialize_commit_to_worktree, materialize_commit_to_worktree_diff, open_kinetic_and_sync,
    resolve_single_rev, set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ConflictExpr, KineticCommitSpec, MutationCause, MutationEdge, ResolverRegistry,
    SameChangePolicy, merge_trees_algebraic,
};
use arks_object::Commit;
use arks_revset::evaluate;
use std::collections::BTreeSet;

pub fn cmd_amend(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks amend [--to <rev>] [-m <msg>] [--json]\n\n\
             Amend working copy `@` (or fold into ancestor `--to <rev>`) and auto-restack mutable descendants\n\
             (also `arks kinetic amend`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("amend")?;

    let mut to_expr: Option<String> = None;
    let mut new_msg: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--to" if i + 1 < args.len() => {
                to_expr = Some(args[i + 1].clone());
                i += 2;
            }
            "--to" => {
                return Err(CliError::Usage("option `--to` requires a revision".into()));
            }
            s if s.starts_with("--to=") => {
                to_expr = Some(s["--to=".len()..].to_string());
                i += 1;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                new_msg = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "-m" | "--message" => {
                return Err(CliError::Usage(format!(
                    "option `{}` requires a commit message",
                    args[i]
                )));
            }
            s if s.starts_with("--message=") => {
                new_msg = Some(format!(
                    "{}\n",
                    s["--message=".len()..].trim_end_matches('\n')
                ));
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks amend`"
                )));
            }
        }
    }

    if let Ok(mut guard_repo) = crate::util::open_repo()
        && let Some(msg) =
            crate::cmd::kinetic::lane::applied_lane_work_blocking_snapshot(&mut guard_repo, "amend")
    {
        return Err(CliError::Msg(msg));
    }

    let (mut repo, kstore, snap_report) = open_kinetic_and_sync(true)?;
    colocated::run_kinetic_hook(&repo, "pre-commit", &[], None)?;

    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view)
        .ok_or_else(|| CliError::Msg("no active working copy revision `@`".into()))?;
    let actor = default_actor();
    let resolvers = ResolverRegistry::default();
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let worktree_snapshotted = snap_report.is_some();

    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();

    if let Some(target_expr) = to_expr {
        let target_oid = resolve_single_rev(&target_expr, &repo, &kstore, &dag, &view)?;
        if target_oid == wc_oid {
            return amend_in_place(
                &mut repo,
                &kstore,
                heads,
                &mut view,
                &dag,
                &mutable_set,
                wc_oid,
                new_msg,
                &actor,
                &ws_id,
                &resolvers,
                emit_trailer,
                worktree_snapshotted,
                json_out,
            );
        }

        // Fold delta `(@ - @-)` into `target_oid` and restack intermediate descendants up to `@`!
        let wc_commit = Commit::decode(&repo.get_object(&wc_oid)?.payload)?;
        let Some(&wc_parent_oid) = wc_commit.parents.first() else {
            return Err(CliError::Msg(
                "working copy `@` has no parent to extract delta from".into(),
            ));
        };
        let target_raw = repo.get_object(&target_oid)?;
        let target_commit = Commit::decode(&target_raw.payload)?;
        let target_env = kstore
            .get_or_synth_envelope(&repo, &target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;

        let head_branch_at_wc = colocated::checked_out_branch_if_at(&repo, &wc_oid);

        let wc_parent_expr = kstore
            .commit_tree_expr(&repo, &wc_parent_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let wc_expr = kstore
            .commit_tree_expr(&repo, &wc_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let target_expr_tree = kstore
            .commit_tree_expr(&repo, &target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;

        let merged_expr = ConflictExpr::merge(&wc_parent_expr, &target_expr_tree, &wc_expr);
        let fmt = repo.object_format();
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            fmt,
            &merged_expr,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

        let conflict_manifest = if outcome.conflict_manifest.is_some() {
            outcome.conflict_manifest
        } else if let Some(ref cid) = target_env.conflict_ref {
            match kstore.get_conflict_manifest(cid) {
                Ok(m) => colocated::retain_unresolved_conflict_manifest(
                    &repo,
                    &outcome.git_tree_oid,
                    Some(&target_commit.tree),
                    &m,
                )?,
                Err(_) => None,
            }
        } else {
            None
        };

        let raw_msg = new_msg.unwrap_or(target_commit.message);
        let final_msg = colocated::run_commit_msg_hook(&repo, &raw_msg)?;

        let mut preds = target_env.predecessors.clone();
        preds.push(MutationEdge {
            old_commit_oid: target_oid.to_hex(),
            cause: MutationCause::Amend,
            timestamp_ms: arks_kinetic::atomic::now_ms(),
            actor: actor.clone(),
        });

        let sig = default_signature(&repo);
        let target_had_gpgsig = target_commit.gpgsig.is_some();
        let (amended_target_oid, amended_env) = colocated::create_kinetic_commit_honoring_gpgsign(
            &mut repo,
            &kstore,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: target_commit.parents,
                author: target_commit.author,
                committer: sig,
                message: final_msg,
                change_uid: target_env.change_uid,
                predecessors: preds,
                conflict_manifest,
                provenance: target_env.provenance,
                visibility: target_env.visibility,
                emit_change_id_trailer: emit_trailer,
            },
            Some((&target_oid, target_had_gpgsig)),
        )?;
        kstore
            .pin_gc_keep_ref(&mut repo, &amended_target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &amended_target_oid);

        let uid_str = amended_env.change_uid.to_base32();
        view.record_change_commit(
            &uid_str,
            &amended_target_oid.to_hex(),
            Some(&target_oid.to_hex()),
        );

        let (rewrites, new_wc_opt, restacked_count) =
            crate::cmd::kinetic::restack_mutable_descendants(
                &mut repo,
                &kstore,
                &mut view,
                &dag,
                &mutable_set,
                target_oid,
                amended_target_oid,
                &actor,
                &resolvers,
                emit_trailer,
                Some(wc_oid),
            )?;
        let new_wc = new_wc_opt.unwrap_or(wc_oid);
        if new_wc != wc_oid {
            let wc_uid = kstore
                .get_or_synth_envelope(&repo, &new_wc)
                .ok()
                .map(|e| e.change_uid.to_base32());
            set_workspace_head(&mut view, &ws_id, &new_wc, wc_uid);
        }

        let _index = super::user_staging::hold_index(&repo)?;
        if worktree_snapshotted {
            materialize_commit_to_worktree_diff(&repo, &new_wc, Some(&wc_oid))?;
        } else {
            materialize_commit_to_worktree(&repo, &new_wc, Some(&wc_oid))?;
        }
        colocated::sync_colocated_head_and_index(&mut repo, &new_wc, head_branch_at_wc.as_deref())?;
        colocated::record_colocated_head_in_view(&repo, &mut view);
        crate::cmd::kinetic::apply_bookmarks_after_rewrites_in_view(
            &mut repo, &kstore, &mut view, &rewrites,
        )?;

        kstore
            .journal()
            .commit_op(
                heads,
                &view,
                &actor,
                &ws_id,
                vec!["arks".into(), "amend".into(), "--to".into(), target_expr],
                format!(
                    "amend into k-{} + restack {restacked_count} descendant(s)",
                    &uid_str[..8.min(uid_str.len())]
                ),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;

        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "commit_oid": amended_target_oid.to_hex(),
                    "change_uid": uid_str,
                    "restacked_descendants": restacked_count
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Amended into k-{} ({}) and restacked {} descendant(s)",
                &uid_str[..8.min(uid_str.len())],
                &amended_target_oid.to_hex()[..8],
                restacked_count
            );
        }
        return Ok(());
    }

    amend_in_place(
        &mut repo,
        &kstore,
        heads,
        &mut view,
        &dag,
        &mutable_set,
        wc_oid,
        new_msg,
        &actor,
        &ws_id,
        &resolvers,
        emit_trailer,
        worktree_snapshotted,
        json_out,
    )
}

#[allow(clippy::too_many_arguments)]
fn amend_in_place(
    repo: &mut arks_repo::Repository,
    kstore: &arks_kinetic::KineticStore,
    heads: Vec<String>,
    view: &mut arks_kinetic::RepoView,
    dag: &arks_kinetic::KineticDag,
    mutable_set: &BTreeSet<String>,
    wc_oid: arks_oid::Oid,
    new_msg: Option<String>,
    actor: &str,
    ws_id: &str,
    resolvers: &ResolverRegistry,
    emit_trailer: bool,
    worktree_snapshotted: bool,
    json_out: bool,
) -> CliResult<()> {
    let raw = repo.get_object(&wc_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    let env = kstore
        .get_or_synth_envelope(repo, &wc_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let head_branch_at_wc = colocated::checked_out_branch_if_at(repo, &wc_oid);

    // `snapshot_working_copy` already evaluated non-text conflict preservation against
    // the pre-snapshot tree; pass `Some(&commit.tree)` so unchanged non-text conflicts
    // are never silently dropped on `arks amend -m ...`.
    let conflict_manifest = if let Some(ref cid) = env.conflict_ref {
        match kstore.get_conflict_manifest(cid) {
            Ok(m) => colocated::retain_unresolved_conflict_manifest(
                repo,
                &commit.tree,
                Some(&commit.tree),
                &m,
            )?,
            Err(_) => None,
        }
    } else {
        None
    };

    let raw_msg = new_msg.unwrap_or(commit.message);
    let final_msg = colocated::run_commit_msg_hook(repo, &raw_msg)?;

    let mut preds = env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: wc_oid.to_hex(),
        cause: MutationCause::Amend,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.to_string(),
    });
    let sig = default_signature(repo);
    let old_had_gpgsig = commit.gpgsig.is_some();
    let (new_oid, new_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        repo,
        kstore,
        KineticCommitSpec {
            tree_oid: commit.tree,
            parents: commit.parents,
            author: commit.author,
            committer: sig,
            message: final_msg,
            change_uid: env.change_uid,
            predecessors: preds,
            conflict_manifest,
            provenance: env.provenance,
            visibility: env.visibility,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&wc_oid, old_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(repo, kstore, &new_oid);

    let uid_str = new_env.change_uid.to_base32();
    set_workspace_head(view, ws_id, &new_oid, Some(uid_str.clone()));
    view.record_change_commit(&uid_str, &new_oid.to_hex(), Some(&wc_oid.to_hex()));

    let (rewrites, _, restacked) = crate::cmd::kinetic::restack_mutable_descendants(
        repo,
        kstore,
        view,
        dag,
        mutable_set,
        wc_oid,
        new_oid,
        actor,
        resolvers,
        emit_trailer,
        None,
    )?;

    let _index = super::user_staging::hold_index(repo)?;
    if worktree_snapshotted {
        materialize_commit_to_worktree_diff(repo, &new_oid, Some(&wc_oid))?;
    } else {
        materialize_commit_to_worktree(repo, &new_oid, Some(&wc_oid))?;
    }
    colocated::sync_colocated_head_and_index(repo, &new_oid, head_branch_at_wc.as_deref())?;
    colocated::record_colocated_head_in_view(repo, view);
    crate::cmd::kinetic::apply_bookmarks_after_rewrites_in_view(repo, kstore, view, &rewrites)?;

    kstore
        .journal()
        .commit_op(
            heads,
            view,
            actor,
            ws_id,
            vec!["arks".into(), "amend".into()],
            format!(
                "amend k-{} (restacked {restacked})",
                &uid_str[..8.min(uid_str.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": new_oid.to_hex(),
                "change_uid": uid_str,
                "restacked_descendants": restacked
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Amended k-{} ({}); restacked {} descendant(s)",
            &uid_str[..8.min(uid_str.len())],
            &new_oid.to_hex()[..8],
            restacked
        );
    }
    Ok(())
}
