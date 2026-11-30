//! `arks absorb [-n|--dry-run] [--json]`: routes working-copy hunks into their
//! owning mutable ancestor commits and restacks descendants non-modally.

use crate::cmd::kinetic::{
    build_revset_ctx, current_wc_oid, default_actor, default_workspace_id, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{ResolverRegistry, SameChangePolicy, apply_absorb, plan_absorb};
use arks_object::Commit;
use arks_oid::Oid;
use arks_revset::evaluate;
use std::collections::BTreeSet;

pub fn cmd_absorb(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks absorb [-n|--dry-run] [--json]\n\n\
             Route working-copy hunks into their owning mutable ancestor commits and restack descendants\n\
             (also `arks kinetic absorb`)."
        );
        return Ok(());
    }
    let dry_run = args.iter().any(|a| a == "-n" || a == "--dry-run");
    let json_out = args.iter().any(|a| a == "--json");

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let wc_oid = current_wc_oid(&view)
        .ok_or_else(|| CliError::Msg("no active working copy revision `@`".into()))?;

    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();

    // Walk first-parent chain below `@` while commits remain mutable.
    let wc_commit = Commit::decode(&repo.get_object(&wc_oid)?.payload)?;
    let mut stack_rev = Vec::new();
    let mut immutable_base: Option<Oid> = None;
    let mut cursor = wc_commit.parents.first().copied();
    while let Some(coid) = cursor {
        if !mutable_set.contains(&coid.to_hex()) {
            immutable_base = Some(coid);
            break;
        }
        stack_rev.push(coid);
        let c = Commit::decode(&repo.get_object(&coid)?.payload)?;
        cursor = c.parents.first().copied();
    }
    stack_rev.reverse();

    if stack_rev.is_empty() {
        if json_out {
            println!(
                "{}",
                serde_json::json!({ "absorbed": [], "unattributed": [] })
            );
        } else {
            println!("No mutable ancestor stack beneath `@` to absorb into.");
        }
        return Ok(());
    }

    if dry_run {
        let plan = plan_absorb(&repo, &kstore, immutable_base, &stack_rev, wc_commit.tree)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Dry run: {} hunk(s) absorbable, {} unattributed",
                plan.absorbed.len(),
                plan.unattributed.len()
            );
            for h in &plan.absorbed {
                println!(
                    "  absorb {} (lines {}..{}) -> k-{} ({})",
                    h.path,
                    h.base_start_line + 1,
                    h.base_end_line,
                    &h.target_change_uid[..8.min(h.target_change_uid.len())],
                    &h.target_commit_oid[..8.min(h.target_commit_oid.len())]
                );
            }
            for u in &plan.unattributed {
                println!(
                    "  skip   {} (lines {}..{}): {}",
                    u.path,
                    u.base_start_line + 1,
                    u.base_end_line,
                    u.reason
                );
            }
        }
        return Ok(());
    }

    let actor = default_actor();
    let outcome = apply_absorb(
        &mut repo,
        &kstore,
        immutable_base,
        &stack_rev,
        wc_oid,
        &actor,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
        true,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    for (old_oid, new_oid, env) in &outcome.rewritten {
        kstore
            .pin_gc_keep_ref(&mut repo, new_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        view.record_change_commit(
            &env.change_uid.to_base32(),
            &new_oid.to_hex(),
            Some(&old_oid.to_hex()),
        );
    }

    let tip_env = kstore
        .get_or_synth_envelope(&repo, &outcome.new_tip_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    set_workspace_head(
        &mut view,
        default_workspace_id(),
        &outcome.new_tip_oid,
        Some(tip_env.change_uid.to_base32()),
    );
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            default_workspace_id(),
            vec!["arks".into(), "absorb".into()],
            format!(
                "absorb {} hunk(s), restacked {} commit(s)",
                outcome.plan.absorbed.len(),
                outcome.rewritten.len()
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    materialize_commit_to_worktree(&repo, &outcome.new_tip_oid, Some(&wc_oid))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "absorbed": outcome.plan.absorbed,
                "unattributed": outcome.plan.unattributed,
                "rewritten_commits": outcome.rewritten.len(),
                "new_tip_oid": outcome.new_tip_oid.to_hex(),
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Absorbed {} hunk(s) across {} rewritten commit(s); {} hunk(s) left in `@`",
            outcome.plan.absorbed.len(),
            outcome.rewritten.len(),
            outcome.plan.unattributed.len()
        );
    }
    Ok(())
}
