//! `arks converge [<change_uid>]`: resolves divergent revisions of a `ChangeUid`
//! using the `K-Merge` algebraic conflict lattice while preserving `ChangeUid`.

use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, load_view_and_dag, materialize_commit_to_worktree,
    open_kinetic_and_sync, set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ConflictExpr, KineticCommitSpec, MutationCause, MutationEdge, ResolverRegistry,
    SameChangePolicy, Visibility, merge_trees_algebraic,
};
use arks_object::Commit;
use arks_oid::Oid;

pub fn cmd_converge(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic converge [<change-uid>] [--json]\n\n\
             Resolve divergent revisions of a ChangeUid via algebraic K-Merge (alias: `arks converge`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("converge")?;

    let json_out = args.iter().any(|a| a == "--json");
    let target_uid_arg = args.iter().find(|a| !a.starts_with('-')).cloned();

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);

    let divergent: Vec<(String, Vec<String>)> = view
        .divergent_changes()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_vec()))
        .collect();

    let (uid_str, oids_hex) = if let Some(prefix) = target_uid_arg {
        let clean = prefix
            .strip_prefix("k-")
            .unwrap_or(&prefix)
            .to_ascii_lowercase();
        divergent
            .into_iter()
            .find(|(u, _)| u.starts_with(&clean))
            .ok_or_else(|| CliError::Msg(format!("no divergent change matching `{prefix}`")))?
    } else if let Some(first) = divergent.into_iter().next() {
        first
    } else if heads.len() > 1 {
        let actor = default_actor();
        let (op, _) = kstore
            .journal()
            .converge_heads(&actor, &ws_id)
            .map_err(|e| CliError::Msg(e.to_string()))?
            .ok_or_else(|| CliError::Msg("expected multiple journal heads to converge".into()))?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "converged": true,
                    "journal_heads_converged": heads.len(),
                    "op_id": op.op_id
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Converged {} journal head(s) -> op {}",
                heads.len(),
                &op.op_id[..12.min(op.op_id.len())]
            );
        }
        return Ok(());
    } else {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "converged": false,
                    "divergent_count": 0
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!("No divergent changes found.");
        }
        return Ok(());
    };

    let mut oids = Vec::with_capacity(oids_hex.len());
    for h in &oids_hex {
        oids.push(Oid::from_hex(h)?);
    }
    let head_branch = oids
        .iter()
        .find_map(|o| colocated::checked_out_branch_if_at(&repo, o));

    let first_c = Commit::decode(&repo.get_object(&oids[0])?.payload)?;
    let first_env = kstore
        .get_or_synth_envelope(&repo, &oids[0])
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut acc_expr = kstore
        .commit_tree_expr(&repo, &oids[0])
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let anc0 = dag.ancestors_of(&[oids[0].to_hex()]);
    for &other in &oids[1..] {
        let anc_o = dag.ancestors_of(&[other.to_hex()]);
        let base_opt = anc0
            .intersection(&anc_o)
            .max_by_key(|h| dag.node(h).map(|n| n.generation).unwrap_or(0))
            .and_then(|h| Oid::from_hex(h).ok());
        let base_expr = match base_opt {
            Some(bo) => kstore
                .commit_tree_expr(&repo, &bo)
                .map_err(|e| CliError::Msg(e.to_string()))?,
            None => ConflictExpr::resolved(None),
        };
        let other_expr = kstore
            .commit_tree_expr(&repo, &other)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        acc_expr = ConflictExpr::merge(&base_expr, &acc_expr, &other_expr);
    }

    let fmt = repo.object_format();
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        fmt,
        &acc_expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    let actor = default_actor();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let mut preds = first_env.predecessors.clone();
    for h in &oids_hex {
        preds.push(MutationEdge {
            old_commit_oid: h.clone(),
            cause: MutationCause::Converge,
            timestamp_ms: arks_kinetic::atomic::now_ms(),
            actor: actor.clone(),
        });
    }

    let first_had_gpgsig = first_c.gpgsig.is_some();
    let (merged_oid, merged_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: outcome.git_tree_oid,
            parents: first_c.parents,
            author: first_c.author,
            committer: sig,
            message: first_c.message,
            change_uid: first_env.change_uid,
            predecessors: preds,
            conflict_manifest: outcome.conflict_manifest.clone(),
            provenance: first_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&oids[0], first_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &merged_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &merged_oid);

    let rewrites: Vec<(Oid, Oid)> = oids.iter().map(|&o| (o, merged_oid)).collect();
    let _index = super::user_staging::hold_index(&repo)?;
    colocated::update_local_branches_pointing_at(&mut repo, &mut view, &rewrites)?;
    materialize_commit_to_worktree(&repo, &merged_oid, prev_wc.as_ref())?;
    colocated::sync_colocated_head_and_index(&mut repo, &merged_oid, head_branch.as_deref())?;
    colocated::record_colocated_head_in_view(&repo, &mut view);

    view.change_index
        .insert(uid_str.clone(), vec![merged_oid.to_hex()]);
    for h in &oids_hex {
        view.visible_heads.remove(h);
    }
    view.visible_heads.insert(merged_oid.to_hex());
    set_workspace_head(
        &mut view,
        &ws_id,
        &merged_oid,
        Some(merged_env.change_uid.to_base32()),
    );

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
            vec!["arks".into(), "converge".into()],
            format!(
                "converge {} divergent copies of k-{}",
                oids.len(),
                &uid_str[..8.min(uid_str.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let conflicts = outcome
        .conflict_manifest
        .as_ref()
        .map(|m| m.paths.len())
        .unwrap_or(0);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "converged": true,
                "change_uid": uid_str,
                "commit_oid": merged_oid.to_hex(),
                "merged_count": oids.len(),
                "conflict_count": conflicts
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Converged {} divergent revision(s) of k-{} into {} [conflicts={}]",
            oids.len(),
            &uid_str[..8.min(uid_str.len())],
            &merged_oid.to_hex()[..8],
            conflicts
        );
    }
    Ok(())
}
