//! `arks compose <rev1> <rev2> ... [-m <msg>]`: multi-parent integration workspace
//! ("megamerge") composed non-modally via the `K-Merge` algebraic conflict lattice.

use crate::cmd::kinetic::{
    current_wc_oid, default_actor, default_signature, default_workspace_id, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, resolve_single_rev, set_workspace_head,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ChangeUid, ConflictExpr, KineticCommitSpec, ResolverRegistry, SameChangePolicy, Visibility,
    merge_trees_algebraic,
};
use arks_oid::Oid;

pub fn cmd_compose(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic compose <rev1> <rev2> [<rev3>...] [-m <msg>] [--json]\n\n\
             Create a multi-parent integration revision via algebraic K-Merge (alias: `arks compose`)."
        );
        return Ok(());
    }
    let mut rev_exprs: Vec<String> = Vec::new();
    let mut message = String::from("compose: multi-stream kinetic integration\n");
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-m" | "--message" if i + 1 < args.len() => {
                message = format!("{}\n", args[i + 1].trim_end_matches('\n'));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') => {
                rev_exprs.push(s.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }

    if rev_exprs.len() < 2 {
        return Err(CliError::Usage(
            "usage: arks kinetic compose <rev1> <rev2> [<rev3>...] [-m <msg>] [--json]".into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let prev_wc = current_wc_oid(&view);

    let mut parents: Vec<Oid> = Vec::with_capacity(rev_exprs.len());
    for expr in &rev_exprs {
        let oid = resolve_single_rev(expr, &repo, &kstore, &dag, &view)?;
        if !parents.contains(&oid) {
            parents.push(oid);
        }
    }
    if parents.len() < 2 {
        return Err(CliError::Msg(
            "compose requires at least 2 distinct parent revisions".into(),
        ));
    }

    // Iteratively fold algebraic trees: acc = acc + (parent[i] - lca(acc_parents, parent[i])).
    let mut acc_expr = kstore
        .commit_tree_expr(&repo, &parents[0])
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let anc0 = dag.ancestors_of(&[parents[0].to_hex()]);
    for &p in &parents[1..] {
        let anc_p = dag.ancestors_of(&[p.to_hex()]);
        let common: Vec<String> = anc0.intersection(&anc_p).cloned().collect();
        let base_oid_opt = common
            .into_iter()
            .max_by_key(|h| dag.node(h).map(|n| n.generation).unwrap_or(0))
            .and_then(|h| Oid::from_hex(&h).ok());
        let base_expr = match base_oid_opt {
            Some(bo) => kstore
                .commit_tree_expr(&repo, &bo)
                .map_err(|e| CliError::Msg(e.to_string()))?,
            None => ConflictExpr::resolved(None),
        };
        let p_expr = kstore
            .commit_tree_expr(&repo, &p)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        acc_expr = ConflictExpr::merge(&base_expr, &acc_expr, &p_expr);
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

    let sig = default_signature(&repo);
    let uid = ChangeUid::generate();
    let (new_oid, env) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: parents.clone(),
                author: sig.clone(),
                committer: sig,
                message,
                change_uid: uid,
                predecessors: Vec::new(),
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let uid_str = env.change_uid.to_base32();
    set_workspace_head(
        &mut view,
        default_workspace_id(),
        &new_oid,
        Some(uid_str.clone()),
    );
    view.record_change_commit(&uid_str, &new_oid.to_hex(), None);
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            default_workspace_id(),
            vec!["arks".into(), "compose".into()],
            format!(
                "compose {} revisions into k-{}",
                parents.len(),
                &uid_str[..8.min(uid_str.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    materialize_commit_to_worktree(&repo, &new_oid, prev_wc.as_ref())?;
    let conflict_count = outcome
        .conflict_manifest
        .as_ref()
        .map(|m| m.paths.len())
        .unwrap_or(0);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": new_oid.to_hex(),
                "change_uid": uid_str,
                "parent_count": parents.len(),
                "parents": parents.iter().map(|p| p.to_hex()).collect::<Vec<_>>(),
                "conflict_count": conflict_count
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Composed {} revisions into k-{} ({}) [conflicts={}]",
            parents.len(),
            &uid_str[..8.min(uid_str.len())],
            &new_oid.to_hex()[..8],
            conflict_count
        );
    }
    Ok(())
}
