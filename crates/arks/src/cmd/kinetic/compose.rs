//! `arks compose <rev1> <rev2> ... [-m <msg>]`: multi-parent integration workspace
//! ("megamerge") composed non-modally via the `K-Merge` algebraic conflict lattice.

use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, load_view_and_dag, materialize_commit_to_worktree,
    open_kinetic_and_sync, resolve_single_rev, set_workspace_head, wants_help_flag,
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
    colocated::preflight_mutation("compose")?;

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
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                rev_exprs.extend(args[i + 1..].iter().cloned());
                break;
            }
            s if !s.starts_with('-') => {
                rev_exprs.push(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks compose`"
                )));
            }
        }
    }

    if rev_exprs.len() < 2 {
        return Err(CliError::Usage(
            "usage: arks kinetic compose <rev1> <rev2> [<rev3>...] [-m <msg>] [--json]".into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);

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
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let (new_oid, env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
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
            emit_change_id_trailer: emit_trailer,
        },
        None,
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &new_oid);

    let prior_branch = colocated::current_symbolic_head(&repo);
    let uid_str = env.change_uid.to_base32();
    let _index = super::user_staging::hold_index(&repo)?;
    materialize_commit_to_worktree(&repo, &new_oid, prev_wc.as_ref())?;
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
            vec!["arks".into(), "compose".into()],
            format!(
                "compose {} revisions into k-{}",
                parents.len(),
                &uid_str[..8.min(uid_str.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let conflict_count = outcome
        .conflict_manifest
        .as_ref()
        .map(|m| m.paths.len())
        .unwrap_or(0);
    let detached_from = prior_branch
        .as_deref()
        .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": new_oid.to_hex(),
                "change_uid": uid_str,
                "parent_count": parents.len(),
                "parents": parents.iter().map(|p| p.to_hex()).collect::<Vec<_>>(),
                "conflict_count": conflict_count,
                "detached_from": detached_from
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
        if let Some(ref b) = detached_from {
            println!(
                "HEAD detached by Kinetic compose from `{b}`; run `arks switch {b}` to reattach."
            );
        }
    }
    Ok(())
}
