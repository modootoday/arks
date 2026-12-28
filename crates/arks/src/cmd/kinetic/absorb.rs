//! `arks absorb [-n|--dry-run] [--json]`: routes working-copy hunks into their
//! owning mutable ancestor commits and restacks descendants non-modally.

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, load_view_and_dag, materialize_commit_to_worktree,
    open_kinetic_and_sync, set_workspace_head, wants_help_flag,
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

    if !dry_run {
        colocated::preflight_mutation("absorb")?;
    }

    let (mut repo, kstore, _) =
        open_kinetic_and_sync(!dry_run || crate::cmd::kinetic::current_at_op().is_none())?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view)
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

    colocated::run_kinetic_hook(&repo, "pre-commit", &[], None)?;
    let head_branch_at_wc = colocated::checked_out_branch_if_at(&repo, &wc_oid);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);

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
        emit_trailer,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut rewrites = Vec::with_capacity(outcome.rewritten.len());
    for (old_oid, new_oid, env) in &outcome.rewritten {
        kstore
            .pin_gc_keep_ref(&mut repo, new_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        view.record_change_commit(
            &env.change_uid.to_base32(),
            &new_oid.to_hex(),
            Some(&old_oid.to_hex()),
        );
        rewrites.push((*old_oid, *new_oid));
    }

    let _index = super::user_staging::hold_index(&repo)?;
    materialize_commit_to_worktree(&repo, &outcome.new_tip_oid, Some(&wc_oid))?;
    colocated::sync_colocated_head_and_index(
        &mut repo,
        &outcome.new_tip_oid,
        head_branch_at_wc.as_deref(),
    )?;
    colocated::record_colocated_head_in_view(&repo, &mut view);

    let tip_env = kstore
        .get_or_synth_envelope(&repo, &outcome.new_tip_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    set_workspace_head(
        &mut view,
        &ws_id,
        &outcome.new_tip_oid,
        Some(tip_env.change_uid.to_base32()),
    );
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
            vec!["arks".into(), "absorb".into()],
            format!(
                "absorb {} hunk(s), restacked {} commit(s)",
                outcome.plan.absorbed.len(),
                outcome.rewritten.len()
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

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
