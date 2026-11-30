//! `arks amend [--to <rev>] [-m <msg>]`: amends `@` or folds `@` into an ancestor
//! revision `<rev>` and automatically restacks all mutable descendants non-modally!

use crate::cmd::kinetic::{
    build_revset_ctx, current_wc_oid, default_actor, default_signature, default_workspace_id,
    linear_mutable_descendants, load_view_and_dag, materialize_commit_to_worktree,
    open_kinetic_and_sync, resolve_single_rev, set_workspace_head, wants_help_flag,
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
            "-m" | "--message" if i + 1 < args.len() => {
                new_msg = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let wc_oid = current_wc_oid(&view)
        .ok_or_else(|| CliError::Msg("no active working copy revision `@`".into()))?;
    let actor = default_actor();
    let resolvers = ResolverRegistry::default();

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
                &resolvers,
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

        let mut preds = target_env.predecessors.clone();
        preds.push(MutationEdge {
            old_commit_oid: target_oid.to_hex(),
            cause: MutationCause::Amend,
            timestamp_ms: arks_kinetic::atomic::now_ms(),
            actor: actor.clone(),
        });

        let sig = default_signature(&repo);
        let (amended_target_oid, amended_env) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: outcome.git_tree_oid,
                    parents: target_commit.parents,
                    author: target_commit.author,
                    committer: sig,
                    message: new_msg.unwrap_or(target_commit.message),
                    change_uid: target_env.change_uid,
                    predecessors: preds,
                    conflict_manifest: outcome.conflict_manifest,
                    provenance: target_env.provenance,
                    visibility: target_env.visibility,
                    emit_change_id_trailer: true,
                },
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(&mut repo, &amended_target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;

        let uid_str = amended_env.change_uid.to_base32();
        view.record_change_commit(
            &uid_str,
            &amended_target_oid.to_hex(),
            Some(&target_oid.to_hex()),
        );

        // Restack all linear mutable descendants of `target_oid`!
        let descs = linear_mutable_descendants(&dag, &target_oid, &mutable_set);
        let mut prev_old = target_oid;
        let mut prev_new = amended_target_oid;
        let mut new_wc = wc_oid;
        let mut restacked_count = 0usize;

        for desc in descs {
            let (rebased, renv, _) = kstore
                .rebase_commit_algebraic(
                    &mut repo,
                    &desc,
                    &prev_old,
                    &prev_new,
                    &actor,
                    MutationCause::Restack,
                    SameChangePolicy::Accept,
                    &resolvers,
                    true,
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;
            kstore
                .pin_gc_keep_ref(&mut repo, &rebased)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            let r_uid = renv.change_uid.to_base32();
            view.record_change_commit(&r_uid, &rebased.to_hex(), Some(&desc.to_hex()));
            if desc == wc_oid {
                new_wc = rebased;
                set_workspace_head(&mut view, default_workspace_id(), &new_wc, Some(r_uid));
            }
            prev_old = desc;
            prev_new = rebased;
            restacked_count += 1;
        }

        kstore
            .journal()
            .commit_op(
                heads,
                &view,
                &actor,
                default_workspace_id(),
                vec!["arks".into(), "amend".into(), "--to".into(), target_expr],
                format!(
                    "amend into k-{} + restack {restacked_count} descendant(s)",
                    &uid_str[..8.min(uid_str.len())]
                ),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        materialize_commit_to_worktree(&repo, &new_wc, Some(&wc_oid))?;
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
        &resolvers,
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
    resolvers: &ResolverRegistry,
    json_out: bool,
) -> CliResult<()> {
    let raw = repo.get_object(&wc_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    let env = kstore
        .get_or_synth_envelope(repo, &wc_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let mut preds = env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: wc_oid.to_hex(),
        cause: MutationCause::Amend,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.to_string(),
    });
    let sig = default_signature(repo);
    let (new_oid, new_env) = kstore
        .create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: commit.tree,
                parents: commit.parents,
                author: commit.author,
                committer: sig,
                message: new_msg.unwrap_or(commit.message),
                change_uid: env.change_uid,
                predecessors: preds,
                conflict_manifest: None,
                provenance: env.provenance,
                visibility: env.visibility,
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let uid_str = new_env.change_uid.to_base32();
    set_workspace_head(
        view,
        default_workspace_id(),
        &new_oid,
        Some(uid_str.clone()),
    );
    view.record_change_commit(&uid_str, &new_oid.to_hex(), Some(&wc_oid.to_hex()));

    let descs = linear_mutable_descendants(dag, &wc_oid, mutable_set);
    let mut prev_old = wc_oid;
    let mut prev_new = new_oid;
    let mut restacked = 0usize;
    for desc in descs {
        let (rebased, renv, _) = kstore
            .rebase_commit_algebraic(
                repo,
                &desc,
                &prev_old,
                &prev_new,
                actor,
                MutationCause::Restack,
                SameChangePolicy::Accept,
                resolvers,
                true,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(repo, &rebased)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        view.record_change_commit(
            &renv.change_uid.to_base32(),
            &rebased.to_hex(),
            Some(&desc.to_hex()),
        );
        prev_old = desc;
        prev_new = rebased;
        restacked += 1;
    }

    kstore
        .journal()
        .commit_op(
            heads,
            view,
            actor,
            default_workspace_id(),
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
