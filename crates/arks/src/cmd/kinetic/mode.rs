//! `arks kinetic` — canonical Kinetic VCS v2.0 umbrella namespace.
//!
//! Owns lifecycle & maintenance (`enable`, `disable`, `status`, `gc-journal`), forwards `lease`
//! to unified `arks lease`, and transparently forwards all Kinetic workflow and
//! multi-agent verbs (`sl`, `draft`, `amend`, `absorb`, `undo`, `workspace`/`ws`,
//! `sandbox`, `swarm`, `stack`, `ui`, `compose`, `converge`, `fabric`, …).

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, load_view_and_dag, materialize_commit_to_worktree, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::factory::core::{CommandContext, cli_result_to_exit_with_json};
use crate::factory::help_render;
use crate::util::open_repo;
use arks_kinetic::{
    KEEP_REF_PREFIX, KineticStore, disable_kinetic_marker, is_kinetic_enabled,
    purge_kinetic_sidecar, refuse_purge_while_views_exist,
};
use arks_lease::IntentLeaseStore;
use std::process::ExitCode;

pub fn cmd_kinetic(ctx: &CommandContext<'_>, args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        help_render::print_kinetic_help(ctx.registry);
        return ExitCode::SUCCESS;
    };
    if matches!(sub, "-h" | "--help" | "help") {
        if sub == "help"
            && let Some(target) = args.get(1).map(String::as_str)
        {
            return dispatch_umbrella(ctx, target, &["--help".to_string()]);
        }
        help_render::print_kinetic_help(ctx.registry);
        return ExitCode::SUCCESS;
    }
    dispatch_umbrella(ctx, sub, &args[1..])
}

fn dispatch_umbrella(ctx: &CommandContext<'_>, sub: &str, rest: &[String]) -> ExitCode {
    match sub {
        "enable" => cli_result_to_exit_with_json(rest, true, cmd_enable(rest)),
        "disable" => cli_result_to_exit_with_json(rest, true, cmd_disable(rest)),
        "status" => cli_result_to_exit_with_json(rest, true, cmd_status(rest)),
        "gc-journal" => cli_result_to_exit_with_json(rest, true, cmd_gc_journal(rest)),
        "history" => cli_result_to_exit_with_json(
            rest,
            true,
            crate::cmd::kinetic::history::cmd_history(rest),
        ),
        other => {
            if let Some(cmd) = ctx.registry.resolve_umbrella(other) {
                let child = ctx.child(other, true);
                return cmd.execute(&child, rest);
            }
            let err = Err(CliError::Usage(format!(
                "unknown `arks kinetic` subcommand `{other}` (run `arks kinetic --help` to list all v2.0 commands)"
            )));
            if other == "--json" {
                let json_flag = [String::from("--json")];
                cli_result_to_exit_with_json(&json_flag, true, err)
            } else {
                cli_result_to_exit_with_json(rest, true, err)
            }
        }
    }
}

fn cmd_enable(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic enable [--json]\n\n\
             Initialize `.git/arks/kinetic/` Kinetic mode in the current Git repository without altering `.git/objects`."
        );
        return Ok(());
    }
    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks kinetic enable`"
                )));
            }
        }
    }
    colocated::reject_at_op_on_mutation("kinetic enable")?;

    let repo = open_repo()?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let report = kstore
        .reconcile_external_git(&repo, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::ensure_kinetic_repo_config(&repo);
    if let Some(reason) = std::env::var("ARKS_POLICY_OVERRIDE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let _ = crate::cmd::policy::record_policy_override_in_journal(
            &repo,
            &kstore,
            &reason,
            &[
                String::from("arks"),
                String::from("kinetic"),
                String::from("enable"),
            ],
            &[String::from("policy")],
        );
    }
    let mut imported_notes = 0usize;
    if repo
        .refs()
        .resolve(arks_kinetic::notes_history::HISTORY_NOTES_REF)
        .is_ok()
        && let Ok(imp) =
            arks_kinetic::notes_history::import_kinetic_history_from_notes(&repo, &kstore)
    {
        imported_notes = imp.imported;
        if imported_notes > 0 {
            let _ = crate::cmd::kinetic::history::sync_imported_envelopes_into_view(&repo, &kstore);
        }
    }
    let ref_warnings = colocated::collect_mirror_or_wildcard_push_warnings(&repo);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "enabled": true,
                "common_dir": repo.common_dir().display().to_string(),
                "imported_refs": report.changed_refs.len(),
                "imported_notes": imported_notes,
                "warnings": ref_warnings
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Kinetic mode enabled (common_dir={}, imported_refs={}, imported_notes={})",
            repo.common_dir().display(),
            report.changed_refs.len(),
            imported_notes
        );
        for w in &ref_warnings {
            eprintln!("warning: {w}");
        }
    }
    Ok(())
}

fn cmd_disable(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic disable [--branch <name> | --detach] [--purge] [--allow-conflicts] [--json]\n\n\
             Cleanly exit Kinetic mode back to pure classic Git (materializes active `@`, syncs HEAD and `.git/index`,\n\
             and unpins internal keep-refs).\n\n\
             Default mode is a soft disable that marks Kinetic disabled while preserving `.git/arks/kinetic/` and\n\
             Kinetic `.git/config` entries for lossless re-enable. Pass `--purge` to delete `.git/arks/kinetic/` and\n\
             remove the Kinetic `.git/config` keys (`transfer.hideRefs`, `log.excludeDecoration`, `notes.rewriteRef`,\n\
             `notes.rewrite.amend`, and `notes.rewrite.rebase`)."
        );
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("kinetic disable")?;

    let mut branch_arg: Option<String> = None;
    let mut detach = false;
    let mut purge = false;
    let mut allow_conflicts = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--branch" | "-b" if i + 1 < args.len() => {
                branch_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--branch" | "-b" => {
                return Err(CliError::Usage(format!(
                    "option `{}` requires a branch name",
                    args[i]
                )));
            }
            s if s.starts_with("--branch=") => {
                branch_arg = Some(s["--branch=".len()..].to_string());
                i += 1;
            }
            "--detach" => {
                detach = true;
                i += 1;
            }
            "--purge" => {
                purge = true;
                i += 1;
            }
            "--allow-conflicts" => {
                allow_conflicts = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks kinetic disable`"
                )));
            }
        }
    }

    if branch_arg.is_some() && detach {
        return Err(CliError::Usage(
            "`--branch` and `--detach` cannot be combined".into(),
        ));
    }

    let mut repo = open_repo()?;
    let common_dir = repo.common_dir().to_path_buf();
    let enabled = is_kinetic_enabled(&common_dir);

    if purge {
        // Before any change: `arks view discard` owns `arks/views/` and the view
        // locks inside the sidecar (views ADR, Decision 10 (4)).
        refuse_purge_while_views_exist(&common_dir).map_err(|e| CliError::Msg(e.to_string()))?;
    }

    if !enabled && !purge {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "disabled": true,
                    "already_disabled": true,
                    "purged": false,
                    "branch": Option::<String>::None,
                    "head_oid": repo.head_oid().ok().map(|o| o.to_hex()),
                    "unpinned_keep_refs": 0usize
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!("Kinetic mode is already disabled in this repository.");
        }
        return Ok(());
    }

    let mut chosen_branch: Option<String> = None;
    let mut head_oid_out: Option<String> = repo.head_oid().ok().map(|o| o.to_hex());
    let mut unpinned_keep_refs: usize = 0;

    if enabled {
        let kstore = KineticStore::open(&common_dir).map_err(|e| CliError::Msg(e.to_string()))?;
        let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
        let wc_opt = colocated::current_wc_oid_for_repo(&repo, &view);

        if !allow_conflicts {
            let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
            let mut conflicted_oids: Vec<String> = Vec::new();
            if let Ok(c_oids) = arks_revset::evaluate("conflicts()", &ctx) {
                for coid in c_oids {
                    let short = coid.to_hex()[..8].to_string();
                    if !conflicted_oids.contains(&short) {
                        conflicted_oids.push(short);
                    }
                }
            }
            if let Some(wc) = wc_opt
                && kstore
                    .get_envelope(&wc)
                    .ok()
                    .flatten()
                    .is_some_and(|e| e.has_conflicts())
            {
                let short = wc.to_hex()[..8].to_string();
                if !conflicted_oids.contains(&short) {
                    conflicted_oids.push(short);
                }
            }
            if !conflicted_oids.is_empty() {
                return Err(CliError::Msg(format!(
                    "cannot disable Kinetic mode while unresolved conflicts exist in revision(s) {}; resolve them with `arks conflict resolve` first or pass `--allow-conflicts`",
                    conflicted_oids.join(", ")
                )));
            }
        }

        if let Some(wc) = wc_opt {
            let prev_head = repo.head_oid().ok();
            let needs_materialize = prev_head.as_ref() != Some(&wc);
            if needs_materialize {
                ensure_worktree_safe_for_disable(&repo, prev_head.as_ref(), &wc)?;
            }
            let matching_branch = colocated::checked_out_branch_if_at(&repo, &wc).or_else(|| {
                repo.refs()
                    .list_refs("refs/heads/")
                    .ok()
                    .and_then(|list| list.into_iter().find(|(_, o)| *o == wc).map(|(n, _)| n))
            });

            let target_branch = if let Some(ref br) = branch_arg {
                let full_ref = if br.starts_with("refs/") {
                    br.clone()
                } else {
                    format!("refs/heads/{br}")
                };
                Some(full_ref)
            } else if detach {
                None
            } else {
                matching_branch
            };

            let _index = super::user_staging::hold_index(&repo)?;
            if needs_materialize {
                materialize_commit_to_worktree(&repo, &wc, prev_head.as_ref())?;
            }
            colocated::sync_colocated_head_and_index(&mut repo, &wc, target_branch.as_deref())?;
            chosen_branch = target_branch;
            head_oid_out = Some(wc.to_hex());
        }

        unpinned_keep_refs = kstore
            .unpin_all_keep_refs(&mut repo)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    } else if purge {
        // Already disabled via marker; still clean any residual keep-refs before purge.
        if let Ok(keeps) = repo.refs().list_refs(KEEP_REF_PREFIX) {
            for (ref_name, _) in keeps {
                if crate::cmd::delete_ref::delete_ref_any(&mut repo, &ref_name).is_ok() {
                    unpinned_keep_refs += 1;
                }
            }
        }
    }

    if purge {
        if let Err(e) = colocated::configure_kinetic_hide_refs(&repo, false) {
            eprintln!("warning: could not remove repository hideRefs entries: {e}");
        }
        if let Err(e) = colocated::remove_notes_rewrite_from_config(&common_dir) {
            eprintln!("warning: could not remove repository notes.rewrite entries: {e}");
        }
        purge_kinetic_sidecar(&common_dir).map_err(|e| CliError::Msg(e.to_string()))?;
    } else {
        disable_kinetic_marker(&common_dir).map_err(|e| CliError::Msg(e.to_string()))?;
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "disabled": true,
                "purged": purge,
                "branch": chosen_branch,
                "head_oid": head_oid_out,
                "unpinned_keep_refs": unpinned_keep_refs
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let head_desc = match (&chosen_branch, &head_oid_out) {
            (Some(b), Some(h)) => format!("branch {b} ({})", &h[..8.min(h.len())]),
            (None, Some(h)) => format!("detached HEAD ({})", &h[..8.min(h.len())]),
            _ => "(unborn)".to_string(),
        };
        println!(
            "Kinetic mode {} (HEAD={}, unpinned_keep_refs={})",
            if purge {
                "disabled and purged"
            } else {
                "disabled"
            },
            head_desc,
            unpinned_keep_refs
        );
    }
    Ok(())
}

/// Fail closed before `arks kinetic disable` materializes `target_wc` over a working tree
/// whose tracked files contain unsnapshotted local modifications relative to `prev_head`.
fn ensure_worktree_safe_for_disable(
    repo: &arks_repo::Repository,
    prev_head: Option<&arks_oid::Oid>,
    target_wc: &arks_oid::Oid,
) -> CliResult<()> {
    let Ok(wt) = crate::util::work_tree(repo) else {
        return Ok(());
    };
    if !wt.is_dir() {
        return Ok(());
    }
    let oid_kind = repo.oid_kind();
    let wc_commit = arks_object::Commit::decode(&repo.get_object(target_wc)?.payload)?;
    let wc_flat = crate::cmd::kinetic::flatten_tree_local(repo, oid_kind, wc_commit.tree)?;
    let prev_flat = match prev_head {
        Some(ph) => {
            let pc = arks_object::Commit::decode(&repo.get_object(ph)?.payload)?;
            crate::cmd::kinetic::flatten_tree_local(repo, oid_kind, pc.tree)?
        }
        None => std::collections::BTreeMap::new(),
    };

    for (path, (wc_mode, wc_oid)) in &wc_flat {
        if *wc_mode == arks_object::TreeMode::Gitlink {
            continue;
        }
        let full = wt.join(path);
        let Ok(meta) = std::fs::symlink_metadata(&full) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Ok(disk_bytes) = std::fs::read(&full) else {
            continue;
        };
        let matches_wc = repo
            .get_object(wc_oid)
            .ok()
            .is_some_and(|raw| raw.payload == disk_bytes);
        if matches_wc {
            continue;
        }
        let matches_prev = prev_flat
            .get(path)
            .and_then(|(_, poid)| repo.get_object(poid).ok())
            .is_some_and(|raw| raw.payload == disk_bytes);
        if !matches_prev {
            return Err(CliError::Msg(format!(
                "cannot disable Kinetic mode: working tree has uncommitted modification to `{path}` that would be overwritten; commit, snapshot (`arks sl --snapshot`), or discard it first"
            )));
        }
    }
    Ok(())
}

fn cmd_status(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic status [--json]\n\n\
             Show Kinetic mode status, working copy `@`, journal heads, K-DAG size, and active leases."
        );
        return Ok(());
    }
    crate::cmd::kinetic::reject_undeclared_args("kinetic status", args, &["--json"], 0)?;
    let json_out = args.iter().any(|a| a == "--json");
    let repo = open_repo()?;
    let enabled = is_kinetic_enabled(repo.common_dir());
    if !enabled {
        if json_out {
            println!("{}", serde_json::json!({ "enabled": false }));
        } else {
            println!("Kinetic mode: disabled (run `arks kinetic enable` to opt in)");
        }
        return Ok(());
    }
    let Some(kstore) =
        KineticStore::open_readonly(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?
    else {
        if json_out {
            println!("{}", serde_json::json!({ "enabled": false }));
        } else {
            println!("Kinetic mode: disabled (run `arks kinetic enable` to opt in)");
        }
        return Ok(());
    };
    let (heads, view, dag) = super::load_view_and_dag_readonly(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc = colocated::current_wc_oid_for_repo(&repo, &view).map(|o| o.to_hex());
    let leases = IntentLeaseStore::open(repo.common_dir())
        .map(|s| s.list_active())
        .unwrap_or_default();
    let divergent = view.divergent_changes().len();
    let dirstate = arks_kinetic::DirstateV2::load(repo.common_dir(), &ws_id)
        .ok()
        .flatten();
    let dirstate_cached_files = dirstate
        .as_ref()
        .map(|ds| ds.root.file_count().max(ds.blob_cache.len()));
    let dirstate_merkle = dirstate
        .as_ref()
        .and_then(|ds| (!ds.root.merkle_hash.is_empty()).then(|| ds.root.merkle_hash.clone()));
    let dirstate_json = dirstate.as_ref().map(|ds| {
        serde_json::json!({
            "workspace_id": ws_id,
            "version": ds.version,
            "cached_files": ds.root.file_count().max(ds.blob_cache.len()),
            "merkle_hash": (!ds.root.merkle_hash.is_empty()).then_some(ds.root.merkle_hash.as_str()),
        })
    });
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "enabled": true,
                "working_copy_oid": wc,
                "journal_heads": heads,
                "dag_nodes": dag.len(),
                "lease_epoch": view.lease_epoch,
                "active_intent_leases": leases.len(),
                "divergent_changes": divergent,
                "dirstate_cached_files": dirstate_cached_files,
                "dirstate_merkle": dirstate_merkle,
                "dirstate": dirstate_json,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Kinetic mode: enabled");
        println!("Working copy (@): {}", wc.as_deref().unwrap_or("(unborn)"));
        println!("Journal heads: {}", heads.len());
        println!("Indexed commits (K-DAG): {}", dag.len());
        println!("Lease epoch: {}", view.lease_epoch);
        println!("Active intent leases: {}", leases.len());
        println!("Divergent changes: {divergent}");
        if let Some(ref ds) = dirstate {
            let count = ds.root.file_count().max(ds.blob_cache.len());
            let merkle: String = if ds.root.merkle_hash.is_empty() {
                "(blob-cache)".to_string()
            } else {
                ds.root.merkle_hash.chars().take(16).collect()
            };
            println!("Dirstate-v2 cache: {count} file(s) (merkle={merkle})");
        } else {
            println!("Dirstate-v2 cache: (not initialized)");
        }
    }
    Ok(())
}

/// Run bounded K-Journal & sidecar compaction when Kinetic mode is enabled (zero-op on classic repos).
pub fn compact_kinetic_if_enabled(repo: &mut arks_repo::Repository) -> CliResult<()> {
    if !is_kinetic_enabled(repo.common_dir()) {
        return Ok(());
    }
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let retain = cfg
        .get("arks.journal.retain")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(64)
        .max(1);
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .gc_and_prune_all(repo, retain)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Public entry point shared by `arks kinetic gc-journal` and `arks maintenance gc-journal`.
pub fn run_gc_journal_cmd(args: &[String]) -> CliResult<()> {
    cmd_gc_journal(args)
}

fn cmd_gc_journal(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic gc-journal [--retain <N>] [--force] [--json]\n\n\
             Compact old K-Journal operations, views, metadata, conflict manifests, and obsolete keep-refs\n\
             while retaining the most recent N operations and protecting active lease/lane roots (default: `arks.journal.retain` or 64)."
        );
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("gc-journal")?;

    let mut retain_opt: Option<usize> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--retain" && i + 1 < args.len() {
            retain_opt = Some(
                args[i + 1]
                    .parse()
                    .map_err(|_| CliError::Usage("invalid --retain value".into()))?,
            );
            i += 2;
        } else if let Some(val) = args[i].strip_prefix("--retain=") {
            retain_opt = Some(
                val.parse()
                    .map_err(|_| CliError::Usage("invalid --retain value".into()))?,
            );
            i += 1;
        } else if args[i] == "--force" || args[i] == "-f" {
            // Accepted for backward compatibility; compaction safely pins live lease and lane roots.
            i += 1;
        } else if args[i] == "--json" {
            json_out = true;
            i += 1;
        } else {
            // Compaction is not reversible: an argument this verb does not know,
            // `--dry-run` included, must stop it (#983).
            return Err(CliError::Usage(format!(
                "unexpected argument `{}` for `arks kinetic gc-journal`",
                args[i]
            )));
        }
    }
    let mut repo = open_repo()?;
    crate::cmd::hooks::sweep_stale_hook_indexes(repo.git_dir());
    if !is_kinetic_enabled(repo.common_dir()) {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "kinetic_enabled": false,
                    "retained_ops": 0,
                    "pruned_ops": 0,
                    "pruned_views": 0,
                    "pruned_kmeta": 0,
                    "pruned_conflicts": 0,
                    "pruned_keep_refs": 0
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!("Kinetic mode is not enabled in this repository (nothing to compact).");
        }
        return Ok(());
    }

    let retain = retain_opt
        .unwrap_or_else(|| {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            cfg.get("arks.journal.retain")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(64)
        })
        .max(1);

    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let (rep, pruned_kmeta, pruned_conflicts, pruned_keep_refs) = kstore
        .gc_and_prune_all(&mut repo, retain)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "retain": retain,
                "retained_ops": rep.retained_ops,
                "pruned_ops": rep.pruned_ops,
                "pruned_views": rep.pruned_views,
                "pruned_kmeta": pruned_kmeta,
                "pruned_conflicts": pruned_conflicts,
                "pruned_keep_refs": pruned_keep_refs
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "K-Journal GC complete: retained_ops={} pruned_ops={} pruned_views={} pruned_kmeta={} pruned_conflicts={} pruned_keep_refs={}",
            rep.retained_ops,
            rep.pruned_ops,
            rep.pruned_views,
            pruned_kmeta,
            pruned_conflicts,
            pruned_keep_refs
        );
    }
    Ok(())
}
