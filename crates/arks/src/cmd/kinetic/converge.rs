//! `arks converge [<change_uid>]`: resolves divergent revisions of a `ChangeUid`
//! using the `K-Merge` algebraic conflict lattice while preserving `ChangeUid`.

use crate::cmd::kinetic::{
    current_wc_oid, default_actor, default_signature, default_workspace_id, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, set_workspace_head, wants_help_flag,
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
    let json_out = args.iter().any(|a| a == "--json");
    let target_uid_arg = args.iter().find(|a| !a.starts_with('-')).cloned();

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let prev_wc = current_wc_oid(&view);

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
    let mut preds = first_env.predecessors.clone();
    for h in &oids_hex {
        preds.push(MutationEdge {
            old_commit_oid: h.clone(),
            cause: MutationCause::Converge,
            timestamp_ms: arks_kinetic::atomic::now_ms(),
            actor: actor.clone(),
        });
    }

    let (merged_oid, merged_env) = kstore
        .create_kinetic_commit(
            &mut repo,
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
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &merged_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    view.change_index
        .insert(uid_str.clone(), vec![merged_oid.to_hex()]);
    for h in &oids_hex {
        view.visible_heads.remove(h);
    }
    view.visible_heads.insert(merged_oid.to_hex());
    set_workspace_head(
        &mut view,
        default_workspace_id(),
        &merged_oid,
        Some(merged_env.change_uid.to_base32()),
    );

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            default_workspace_id(),
            vec!["arks".into(), "converge".into()],
            format!(
                "converge {} divergent copies of k-{}",
                oids.len(),
                &uid_str[..8.min(uid_str.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    materialize_commit_to_worktree(&repo, &merged_oid, prev_wc.as_ref())?;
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
