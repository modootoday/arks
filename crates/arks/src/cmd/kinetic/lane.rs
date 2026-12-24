//! `arks lane`: Single-directory Kinetic Virtual Lanes CLI (`v2.0`).
//!
//! Subcommands: `create`, `list`, `status`, `apply`, `unapply`, `assign`,
//! `unassign`, `commit`, `absorb`, `retire`, `push` (all supporting `--json`, also
//! reachable via `arks kinetic lane <subcommand>`).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.

use crate::cmd::kinetic::{
    colocated, current_at_op, default_actor, default_author_signature, default_signature,
    emit_kinetic_disabled_notice, open_kinetic_and_sync, open_kinetic_if_enabled, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_kinetic::{
    AutoAttributeOutcome, KineticCommitSpec, KineticError, KineticStore, LaneOpSnapshot,
    LaneRecord, LeaseLaneScope, MutationCause, MutationEdge, RefState, Visibility,
    absorb_into_lanes, acquire_bookmarks_lock, acquire_lane_scoped_lock, acquire_worktree_lock,
    apply_bookmarks_for_change_rewrite_in_view, apply_lane, assign_all_unassigned,
    assign_file_with_options, assign_hunk_spec_with_converter,
    auto_attribute_unassigned_with_converter, commit_lane_with_hooks, create_lane, delete_lane_op,
    is_kinetic_enabled, lane_landed, lane_ref_name, lane_status_with_converter, list_lanes,
    list_lanes_filtered, load_lane, load_lane_op_snapshot, preview_lane_commit_tree_with_converter,
    repair_lanes, retire_lane_op, save_lane, save_lane_op_snapshot, try_acquire_worktree_lock,
    unapply_lane, unassign, validate_lane_name,
};
use arks_lease::IntentLeaseStore;
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::Path;

const LANE_HELP: &str = "\
Usage: arks lane <subcommand> [options]

Manage single-directory Kinetic Virtual Lanes (also `arks kinetic lane`).

Subcommands:
  create   <name> [--from <rev>] [--intent <summary>] [--no-apply] [--json]
  list     [--applied | --unapplied] [--json]
  status   [<name>] [--lane <name>] [--all] [--json]
  apply    <name> [--json]
  unapply  <name> [--force] [--json]
  assign   [<path-or-hunk-spec>...] [--lane <name>] [--all-unassigned] [--force] [--json]
  unassign <path-or-hunk-spec>... [--lane <name>] [--json]
  commit   [<name>] (-m <msg> | -F <file>) [--lane <name>] [--author <author>] [--allow-empty-message] [--all] [--amend] [--allow-revert] [--no-verify|-n] [--json]
  absorb   [--lane <name>] [-n|--dry-run] [--json]
  repair   [<name>] [--lane <name>] [--restore-content] [--json]
  delete   <name> [--force] [--json]
  retire   <name> [--json]     Remove a lane whose work already landed in HEAD (no --force)
  push     <name> [--remote <name|url>] [--onto <branch>] [--force-with-lease] [--json]

Environment:
  ARKS_LANE=<name>   Default virtual lane for status, assign, commit, and draft attribution.";

pub fn cmd_lane(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{LANE_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{LANE_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "create" => cmd_lane_create(rest),
        "list" | "ls" => cmd_lane_list(rest),
        "status" => cmd_lane_status(rest),
        "apply" => cmd_lane_apply(rest),
        "unapply" => cmd_lane_unapply(rest),
        "assign" => cmd_lane_assign(rest),
        "unassign" => cmd_lane_unassign(rest),
        "commit" => cmd_lane_commit(rest),
        "absorb" => cmd_lane_absorb(rest),
        "repair" => cmd_lane_repair(rest),
        "delete" | "rm" | "remove" => cmd_lane_delete(rest),
        "retire" => cmd_lane_retire(rest),
        "push" => cmd_lane_push(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks lane` subcommand `{other}` (expected create|list|status|apply|unapply|assign|unassign|commit|absorb|repair|delete|retire|push)"
        ))),
    }
}

fn env_lane_name() -> Option<String> {
    std::env::var("ARKS_LANE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn validate_lane_arg(name: &str) -> CliResult<()> {
    validate_lane_name(name).map_err(|e| CliError::Usage(e.to_string()))
}

/// Collect active `arks-lease v2` scoped intent leases bound to virtual lanes applied in `worktree_id`.
pub fn collect_lease_lane_scopes(common_dir: &Path, worktree_id: &str) -> Vec<LeaseLaneScope> {
    let Ok(store) = IntentLeaseStore::open(common_dir) else {
        return Vec::new();
    };
    let applied_lanes: BTreeSet<String> = list_lanes(common_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.is_applied_in(worktree_id))
        .map(|l| l.name)
        .collect();
    if applied_lanes.is_empty() {
        return Vec::new();
    }
    let mut scopes = Vec::new();
    for rec in store.list_active() {
        let bound_lane = rec
            .lane
            .as_deref()
            .filter(|l| applied_lanes.contains(*l))
            .map(ToOwned::to_owned)
            .or_else(|| {
                rec.intent_summary
                    .strip_prefix("lane:")
                    .map(|s| s.split_whitespace().next().unwrap_or("").trim())
                    .filter(|l| !l.is_empty() && applied_lanes.contains(*l))
                    .map(ToOwned::to_owned)
            });
        if let Some(lane) = bound_lane {
            scopes.push(LeaseLaneScope {
                lane,
                resource_id: rec.resource_id,
            });
        }
    }
    scopes
}

/// Check whether unleased `ARKS_LANE` auto-attribution is disabled by `.arks/policy.toml`
/// (`[kinetic] require_lease = true`) or Git config (`arks.lane.requireLease = true`).
pub fn is_lane_lease_required(repo: &Repository, work_tree: &Path) -> bool {
    if let Ok(Some(policy)) = arks_config::RepoPolicy::discover(work_tree)
        && policy.requires_kinetic_lease()
    {
        return true;
    }
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    for key in ["arks.lane.requireLease", "arks.lane.require-lease"] {
        if let Some(raw) = cfg.get(key) {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("true")
                || trimmed == "1"
                || trimmed.eq_ignore_ascii_case("yes")
            {
                return true;
            }
        }
    }
    false
}

/// Return `true` if `rec` covers repo-relative `rel_path` via `path:` or `symbol:`.
pub fn lease_covers_path(rec: &arks_lease::IntentLeaseRecord, rel_path: &str) -> bool {
    if let Some(prefix) = rec.path_prefix() {
        let p = prefix.trim_matches('/');
        p.is_empty() || rel_path == p || rel_path.starts_with(&format!("{p}/"))
    } else if let Some(sym) = rec.symbol_ref() {
        sym.path == rel_path
    } else {
        false
    }
}

/// Return `true` if `rec` belongs to `lane_name`.
pub fn lease_matches_lane(rec: &arks_lease::IntentLeaseRecord, lane_name: &str) -> bool {
    if let Some(ref rec_lane) = rec.lane {
        return rec_lane == lane_name;
    }
    if let Some(summary_lane) = rec
        .intent_summary
        .strip_prefix("lane:")
        .and_then(|s| s.split_whitespace().next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return summary_lane == lane_name;
    }
    rec.holder == lane_name
}

/// Format the fenced lease refusal message when another active lease holds a path.
pub fn format_lease_held_error(rec: &arks_lease::IntentLeaseRecord) -> String {
    let lane_suffix = rec
        .lane
        .as_deref()
        .map(|l| format!(", lane={l}"))
        .unwrap_or_default();
    format!(
        "lease for {} is held by {} (epoch {}{lane_suffix})",
        rec.resource_id, rec.holder, rec.journal_epoch
    )
}

/// Verify live-lease fencing unconditionally for every touched path in `touched_paths`
/// (refusing paths covered by a live lease held by another lane even when `require_lease = false`),
/// and under `[kinetic] require_lease = true`, also require `lane_name` to hold an active lease.
pub fn enforce_lane_lease_fencing(
    repo: &Repository,
    work_tree: &Path,
    lane_name: &str,
    touched_paths: &[String],
) -> CliResult<()> {
    let require_lease = is_lane_lease_required(repo, work_tree);
    let active = IntentLeaseStore::open(repo.common_dir())
        .map_err(|e| CliError::Msg(e.to_string()))?
        .list_active();
    for path in touched_paths {
        let covering: Vec<&arks_lease::IntentLeaseRecord> = active
            .iter()
            .filter(|r| lease_covers_path(r, path))
            .collect();
        if let Some(other) = covering.iter().find(|r| !lease_matches_lane(r, lane_name)) {
            return Err(CliError::Msg(format_lease_held_error(other)));
        }
        if require_lease && !covering.iter().any(|r| lease_matches_lane(r, lane_name)) {
            return Err(CliError::Msg(format!(
                "require_lease denied: lane `{lane_name}` does not hold an active lease for `{path}` (acquire or renew via `arks lease acquire --path {path} --lane {lane_name}`)"
            )));
        }
    }
    Ok(())
}

/// Object IDs staged for `paths` in the hook index at `index_path`.
fn hook_index_oids(
    repo: &Repository,
    index_path: &Path,
    paths: &[String],
) -> std::collections::BTreeMap<String, Oid> {
    let Ok(index) = arks_index::Index::read_path(index_path, repo.oid_kind()) else {
        return Default::default();
    };
    index
        .entries
        .iter()
        .filter(|e| paths.contains(&e.path))
        .map(|e| (e.path.clone(), e.oid))
        .collect()
}

/// Every stage-0 path of the hook index at `index_path`.
fn hook_index_paths(repo: &Repository, index_path: &Path) -> BTreeSet<String> {
    let Ok(index) = arks_index::Index::read_path(index_path, repo.oid_kind()) else {
        return Default::default();
    };
    index
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| e.path.clone())
        .collect()
}

/// Give `lane_name` the new files a `pre-commit` hook created and staged (#954).
///
/// `added` are the paths the hook index gained. A path that is gone from the working
/// tree again is skipped. A path the lane cannot take fails the commit, naming it.
fn adopt_hook_staged_new_files(
    repo: &mut Repository,
    kstore: &arks_kinetic::KineticStore,
    wt: &Path,
    lane_name: &str,
    added: &[String],
    actor: &str,
    ws_id: &str,
) -> CliResult<Vec<String>> {
    let mut adopted = Vec::new();
    for path in added {
        if !wt.join(path).is_file() {
            continue;
        }
        let refuse = |why: String| {
            CliError::Msg(format!(
                "pre-commit hook staged new file `{path}`, which lane `{lane_name}` cannot commit: {why}"
            ))
        };
        if let Some(owner) = list_lanes(repo.common_dir())
            .map_err(|e| CliError::Msg(e.to_string()))?
            .into_iter()
            .find(|l| l.name != lane_name && l.is_applied_in(ws_id) && l.owned_files.contains(path))
        {
            return Err(refuse(format!("lane `{}` owns it", owner.name)));
        }
        enforce_lane_lease_fencing(repo, wt, lane_name, std::slice::from_ref(path))
            .map_err(|e| refuse(e.to_string()))?;
        arks_kinetic::assign_file_with_converter(
            repo,
            kstore,
            wt,
            lane_name,
            path,
            actor,
            ws_id,
            Some(&lane_checkin_converter),
        )
        .map_err(|e| refuse(e.to_string()))?;
        adopted.push(path.clone());
    }
    Ok(adopted)
}

pub(crate) fn lane_checkin_converter(
    repo: &Repository,
    work_tree: &Path,
    rel: &str,
    entry_oid: Option<&Oid>,
    raw: &[u8],
) -> Result<Vec<u8>, KineticError> {
    crate::cmd::core::normalize_checkin_bytes(repo, work_tree, rel, entry_oid, raw)
        .map_err(|e| KineticError::InvalidOp(e.to_string()))
}

pub(crate) fn lane_commit_signer(
    repo: &Repository,
    commit: &Commit,
) -> Result<Option<String>, KineticError> {
    let (want_sign, key_override) = crate::cmd::sign::want_sign_commit(&[], repo)
        .map_err(|e| KineticError::InvalidOp(e.to_string()))?;
    if !want_sign {
        return Ok(None);
    }
    let mut signed = commit.clone();
    crate::cmd::sign::sign_commit(repo, &mut signed, key_override.as_deref())
        .map_err(|e| KineticError::InvalidOp(e.to_string()))?;
    Ok(signed.gpgsig)
}

/// Refusal text for a whole-working-tree snapshot (`draft`, `amend`) while lanes
/// applied in this worktree hold work in it (#993).
///
/// Such a snapshot takes every lane's applied commits and every uncommitted lane
/// edit into one anonymous commit and detaches `HEAD`; the lane holders are left
/// with nothing to commit. Returns `None` when no applied lane holds work.
pub(crate) fn applied_lane_work_blocking_snapshot(
    repo: &mut Repository,
    verb: &str,
) -> Option<String> {
    if !arks_kinetic::is_kinetic_enabled(repo.common_dir()) {
        return None;
    }
    let cur_wt = arks_kinetic::worktree_id_for_repo(repo);
    let lanes = arks_kinetic::list_lanes(repo.common_dir()).ok()?;
    if !lanes.iter().any(|l| l.is_applied_in(&cur_wt)) {
        return None;
    }
    let wt = crate::util::work_tree(repo).ok()?;
    let report =
        arks_kinetic::lane_status_with_converter(repo, &wt, None, Some(&lane_checkin_converter))
            .ok()?;
    let mut holding: Vec<String> = Vec::new();
    for entry in &report.lanes {
        if !entry.lane.is_applied_in(&cur_wt) {
            continue;
        }
        let committed =
            entry.lane.head_commit_oid != entry.lane.base_commit_oid && entry.landed.is_none();
        let pending = entry.pending_files + entry.pending_hunks;
        if committed || pending > 0 {
            holding.push(match (committed, pending) {
                (true, 0) => format!("{} (applied commits)", entry.lane.name),
                (true, n) => format!(
                    "{} (applied commits, {n} uncommitted change(s))",
                    entry.lane.name
                ),
                (false, n) => format!("{} ({n} uncommitted change(s))", entry.lane.name),
            });
        }
    }
    if holding.is_empty() {
        return None;
    }
    Some(format!(
        "refusing `arks {verb}`: it snapshots the whole working tree, which holds the work of applied lane(s): {}. Commit lane work with `arks lane commit <lane>`, or take the lanes out of the checkout with `arks lane unapply <lane>` first",
        holding.join(", ")
    ))
}

pub fn auto_attribute_for_env_and_leases(
    repo: &mut Repository,
    kstore: &KineticStore,
    work_tree: &Path,
    explicit_preferred: Option<&str>,
    actor: &str,
    ws_id: &str,
) -> CliResult<Option<AutoAttributeOutcome>> {
    if current_at_op().is_some() || !is_kinetic_enabled(repo.common_dir()) {
        return Ok(None);
    }
    let lanes = list_lanes(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    if lanes.is_empty() {
        return Ok(None);
    }

    let env_pref = match explicit_preferred {
        Some(p) => Some(p.to_string()),
        None => env_lane_name(),
    };
    if let Some(ref pref) = env_pref {
        validate_lane_arg(pref)?;
    }

    let require_lease = is_lane_lease_required(repo, work_tree);
    let preferred_applied = if require_lease {
        None
    } else {
        env_pref.as_deref().filter(|pref| {
            lanes
                .iter()
                .any(|l| l.name == *pref && l.is_applied_in(ws_id))
        })
    };
    let scopes = collect_lease_lane_scopes(repo.common_dir(), ws_id);
    if preferred_applied.is_none() && scopes.is_empty() {
        return Ok(None);
    }

    let outcome = auto_attribute_unassigned_with_converter(
        repo,
        kstore,
        work_tree,
        preferred_applied,
        &scopes,
        arks_kinetic::atomic::now_ms(),
        actor,
        ws_id,
        Some(&lane_checkin_converter),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    if !outcome.unleased_attributed_files.is_empty()
        || !outcome.unleased_attributed_hunks.is_empty()
    {
        let mut by_lane: BTreeMap<&str, usize> = BTreeMap::new();
        for (lane, _) in &outcome.unleased_attributed_files {
            *by_lane.entry(lane.as_str()).or_default() += 1;
        }
        for (lane, _) in &outcome.unleased_attributed_hunks {
            *by_lane.entry(lane.as_str()).or_default() += 1;
        }
        let summary = by_lane
            .into_iter()
            .map(|(lane, count)| format!("{count} item(s) -> `{lane}`"))
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "warning: [arks-lane] auto-attributed unleased edit(s) via ARKS_LANE ({summary}); acquire a scoped lease (`arks lease acquire --path <prefix> --lane <name>`) or enable `[kinetic] require_lease = true` in `.arks/policy.toml` (`arks config arks.lane.requireLease true`) in concurrent shared checkouts"
        );
    }
    Ok(Some(outcome))
}

fn cmd_lane_create(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks lane create <name> [--from <rev>] [--intent <summary>] [--no-apply] [--json]"
        );
        return Ok(());
    }
    let mut name: Option<String> = None;
    let mut from_rev: Option<String> = None;
    let mut intent: Option<String> = None;
    let mut no_apply = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from" if i + 1 < args.len() => {
                from_rev = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--from=") => {
                from_rev = Some(s["--from=".len()..].to_string());
                i += 1;
            }
            "--intent" if i + 1 < args.len() => {
                intent = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--intent=") => {
                intent = Some(s["--intent=".len()..].to_string());
                i += 1;
            }
            "--no-apply" => {
                no_apply = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                for s in &args[i + 1..] {
                    if name.is_none() {
                        name = Some(s.to_string());
                    } else {
                        return Err(CliError::Usage(format!(
                            "unexpected argument `{s}` for `arks lane create`"
                        )));
                    }
                }
                break;
            }
            s if !s.starts_with('-') && name.is_none() => {
                name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane create`"
                )));
            }
        }
    }

    let name = name.ok_or_else(|| {
        CliError::Usage(
            "usage: arks lane create <name> [--from <rev>] [--intent <summary>] [--no-apply] [--json]"
                .into(),
        )
    })?;
    validate_lane_arg(&name)?;
    colocated::preflight_mutation("lane create")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let resolved_from = if let Some(ref expr) = from_rev {
        let (_heads, view, dag) = crate::cmd::kinetic::load_view_and_dag(&repo, &kstore)?;
        Some(crate::cmd::kinetic::resolve_single_rev(expr, &repo, &kstore, &dag, &view)?.to_hex())
    } else {
        None
    };
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let rec = create_lane(
        &mut repo,
        &kstore,
        &name,
        resolved_from.as_deref(),
        intent.as_deref(),
        !no_apply,
        &actor,
        &ws_id,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rec).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Created virtual lane `{}` at {} (applied={}, change={})",
            rec.name,
            &rec.base_commit_oid[..8.min(rec.base_commit_oid.len())],
            rec.applied,
            &rec.change_uid[..8.min(rec.change_uid.len())]
        );
    }
    Ok(())
}

fn cmd_lane_list(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane list [--applied | --unapplied] [--json]");
        return Ok(());
    }
    let mut applied_filter: Option<bool> = None;
    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--applied" => {
                if applied_filter == Some(false) {
                    return Err(CliError::Usage(
                        "`--applied` and `--unapplied` cannot be combined".into(),
                    ));
                }
                applied_filter = Some(true);
            }
            "--unapplied" => {
                if applied_filter == Some(true) {
                    return Err(CliError::Usage(
                        "`--applied` and `--unapplied` cannot be combined".into(),
                    ));
                }
                applied_filter = Some(false);
            }
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane list`"
                )));
            }
        }
    }

    let Some((repo, _kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("lane list", json_out);
    };
    let lanes = list_lanes_filtered(repo.common_dir(), applied_filter)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        // `ref_missing` is additive and only present on a lane whose ref is gone (#908).
        let mut items = Vec::with_capacity(lanes.len());
        for l in &lanes {
            let mut item = serde_json::to_value(l).map_err(|e| CliError::Msg(e.to_string()))?;
            if arks_kinetic::lane_ref_missing(&repo, l)
                && let Some(obj) = item.as_object_mut()
            {
                obj.insert("ref_missing".into(), serde_json::Value::Bool(true));
            }
            items.push(item);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if lanes.is_empty() {
        println!("No virtual lanes registered.");
    } else {
        for l in &lanes {
            let state = if l.applied { "applied" } else { "unapplied" };
            let wt_tag = l
                .worktree_id
                .as_deref()
                .map(|w| format!(" worktree={w}"))
                .unwrap_or_default();
            let bm = l
                .bookmark
                .as_deref()
                .map(|b| format!(" bookmark={b}"))
                .unwrap_or_default();
            let ref_tag = if arks_kinetic::lane_ref_missing(&repo, l) {
                " [ref missing]"
            } else {
                ""
            };
            println!(
                "{}\t{state}\thead={}\tfiles={}\thunks={}{wt_tag}{bm}{ref_tag}",
                l.name,
                &l.head_commit_oid[..8.min(l.head_commit_oid.len())],
                l.owned_files.len(),
                l.owned_hunks.len()
            );
        }
    }
    Ok(())
}

fn cmd_lane_status(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane status [<name>] [--lane <name>] [--all] [--json]");
        return Ok(());
    }
    let mut pos_name: Option<String> = None;
    let mut lane_flag: Option<String> = None;
    let mut show_all = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--all" => {
                show_all = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane status`"
                )));
            }
        }
    }

    let env_lane = if show_all { None } else { env_lane_name() };
    let target_filter = lane_flag.or(pos_name).or(env_lane);
    if let Some(ref name) = target_filter {
        validate_lane_arg(name)?;
    }

    let Some((mut repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("lane status", json_out);
    };
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    // Keep read-only `lane status` non-blocking: only persist lease auto-attribution
    // if the worktree lock is immediately free.
    if let Ok(Some(_wt_lock)) = try_acquire_worktree_lock(repo.common_dir(), &ws_id, "lane status")
    {
        let _ = arks_kinetic::reanchor_landed_lanes_locked(&repo);
        let _ = auto_attribute_for_env_and_leases(&mut repo, &kstore, &wt, None, &actor, &ws_id)?;
    }

    let mut report = lane_status_with_converter(
        &mut repo,
        &wt,
        target_filter.as_deref(),
        Some(&lane_checkin_converter),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    let active_leases = IntentLeaseStore::open(repo.common_dir())
        .map(|s| s.list_active())
        .unwrap_or_default();
    let require_lease = is_lane_lease_required(&repo, &wt);
    for entry in &mut report.lanes {
        if !entry.lane.is_applied_in(&ws_id) {
            continue;
        }
        if let Some(behind) = arks_kinetic::lane_checkout_behind(&repo, &entry.lane) {
            entry.warnings.push(behind.message());
        }
        let mut pending_paths: BTreeSet<String> = entry.lane.owned_files.iter().cloned().collect();
        for h in &entry.lane.owned_hunks {
            pending_paths.insert(h.path.clone());
        }
        for path in pending_paths {
            let covering: Vec<&arks_lease::IntentLeaseRecord> = active_leases
                .iter()
                .filter(|r| lease_covers_path(r, &path))
                .collect();
            if let Some(other) = covering
                .iter()
                .find(|r| !lease_matches_lane(r, &entry.lane.name))
            {
                let lane_suffix = other
                    .lane
                    .as_deref()
                    .map(|l| format!(", lane={l}"))
                    .unwrap_or_default();
                entry.warnings.push(format!(
                    "lane `{}` owns `{path}` while lease for {} is held by {} (epoch {}{lane_suffix})",
                    entry.lane.name, other.resource_id, other.holder, other.journal_epoch
                ));
            } else if require_lease
                && !covering
                    .iter()
                    .any(|r| lease_matches_lane(r, &entry.lane.name))
            {
                entry.warnings.push(format!(
                    "lane `{}` owns `{path}` without an active lease (expired or missing)",
                    entry.lane.name
                ));
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        if report.lanes.is_empty() {
            println!("No virtual lanes registered.");
        } else {
            for entry in &report.lanes {
                let state = if entry.lane.applied {
                    "applied"
                } else {
                    "unapplied"
                };
                let wt_tag = entry
                    .lane
                    .worktree_id
                    .as_deref()
                    .map(|w| format!(" worktree={w}"))
                    .unwrap_or_default();
                let landed_tag = entry
                    .landed
                    .map(|by| format!(" [landed: {}]", by.as_str()))
                    .unwrap_or_default();
                println!(
                    "lane {} [{state}{wt_tag}] head={} files={} hunks={} conflicts={}{landed_tag}",
                    entry.lane.name,
                    &entry.lane.head_commit_oid[..8.min(entry.lane.head_commit_oid.len())],
                    entry.pending_files,
                    entry.pending_hunks,
                    entry.conflicts.len()
                );
                if let Some(rec) = entry.lane.apply_conflict.as_ref() {
                    for p in &rec.paths {
                        println!(
                            "  conflict  {} [{}] (applied onto {})",
                            p.path,
                            p.kind,
                            &rec.onto_commit_oid[..8.min(rec.onto_commit_oid.len())]
                        );
                    }
                }
                if entry.landed.is_some()
                    && entry.lane.owned_files.is_empty()
                    && entry.lane.owned_hunks.is_empty()
                    && (!entry.lane.applied || entry.lane.is_applied_in(&ws_id))
                {
                    println!("  retire with: arks lane retire {}", entry.lane.name);
                }
                for f in &entry.lane.owned_files {
                    if let Some(gc) = report.gitlink_changes.get(f) {
                        println!(
                            "  file  {f} (submodule {} -> {})",
                            &gc.old_oid[..7.min(gc.old_oid.len())],
                            &gc.new_oid[..7.min(gc.new_oid.len())]
                        );
                    } else if entry.vanished_files.contains(f) {
                        println!(
                            "  file  {f} (missing; run: arks lane repair {})",
                            entry.lane.name
                        );
                    } else {
                        println!("  file  {f}");
                    }
                }
                for h in &entry.lane.owned_hunks {
                    println!(
                        "  hunk  {}:{}-{}",
                        h.path,
                        h.base_start,
                        h.base_start + h.base_count.saturating_sub(1)
                    );
                }
                for w in &entry.warnings {
                    println!("  warning: {w}");
                }
            }
        }
        if let Some(msg) = arks_kinetic::unsupported_paths_message(&report.unsupported_paths) {
            println!("warning: {msg}");
        }
        if !report.unassigned_files.is_empty() || !report.unassigned_hunks.is_empty() {
            println!(
                "unassigned: {} file(s), {} hunk(s)",
                report.unassigned_files.len(),
                report.unassigned_hunks.len()
            );
            for f in &report.unassigned_files {
                if let Some(gc) = report.gitlink_changes.get(f) {
                    println!(
                        "  ? {f} (submodule {} -> {})",
                        &gc.old_oid[..7.min(gc.old_oid.len())],
                        &gc.new_oid[..7.min(gc.new_oid.len())]
                    );
                } else {
                    println!("  ? {f}");
                }
            }
            for h in &report.unassigned_hunks {
                println!(
                    "  ? {}:{}-{}",
                    h.path,
                    h.base_start,
                    h.base_start + h.base_count.saturating_sub(1)
                );
            }
        }
        if !report.conflicts.is_empty() {
            println!("conflicts ({}):", report.conflicts.len());
            for c in &report.conflicts {
                println!("  ! {} ({})", c.path, c.reason);
            }
        }
    }
    Ok(())
}

fn cmd_lane_apply(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane apply <name> [--json]");
        return Ok(());
    }
    crate::cmd::kinetic::reject_undeclared_args("lane apply", args, &["--json"], 1)?;
    let json_out = args.iter().any(|a| a == "--json");
    let name = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
        .or_else(env_lane_name)
        .ok_or_else(|| CliError::Usage("usage: arks lane apply <name> [--json]".into()))?;
    validate_lane_arg(&name)?;
    colocated::preflight_mutation("lane apply")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let outcome = apply_lane(&mut repo, &kstore, &wt, &name, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if outcome.conflicted_paths.is_empty() {
        println!("Applied virtual lane `{}`", outcome.lane.name);
    } else {
        println!(
            "Applied virtual lane `{}` with conflicts on: {}",
            outcome.lane.name,
            outcome.conflicted_paths.join(", ")
        );
        if outcome.lane.apply_conflict.is_some() {
            let n = &outcome.lane.name;
            println!(
                "hint: resolve the conflicts, then run `arks lane commit {n} -m <msg>`; or take one side with `arks conflict resolve --lane {n} --ours|--theirs`; or abort with `arks lane unapply {n}`"
            );
        }
    }
    Ok(())
}

fn cmd_lane_unapply(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane unapply <name> [--force] [--json]");
        return Ok(());
    }
    crate::cmd::kinetic::reject_undeclared_args(
        "lane unapply",
        args,
        &["--force", "-f", "--json"],
        1,
    )?;
    let _force = args.iter().any(|a| a == "--force" || a == "-f");
    let json_out = args.iter().any(|a| a == "--json");
    let name = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
        .or_else(env_lane_name)
        .ok_or_else(|| {
            CliError::Usage("usage: arks lane unapply <name> [--force] [--json]".into())
        })?;
    validate_lane_arg(&name)?;
    colocated::preflight_mutation("lane unapply")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let outcome = unapply_lane(&mut repo, &kstore, &wt, &name, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Unapplied virtual lane `{}`", outcome.lane.name);
    }
    Ok(())
}

fn cmd_lane_assign(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks lane assign [<path-or-hunk-spec>...] [--lane <name>] [--all-unassigned] [--force] [--json]"
        );
        return Ok(());
    }
    let mut lane_opt: Option<String> = None;
    let mut all_unassigned = false;
    let mut force = false;
    let mut json_out = false;
    let mut specs: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_opt = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_opt = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--all-unassigned" => {
                all_unassigned = true;
                i += 1;
            }
            "--force" | "-f" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                specs.extend(args[i + 1..].iter().cloned());
                break;
            }
            s if !s.starts_with('-') => {
                specs.push(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane assign`"
                )));
            }
        }
    }

    let lane_resolved = lane_opt.or_else(env_lane_name);
    if let Some(ref name) = lane_resolved {
        validate_lane_arg(name)?;
    }
    if !all_unassigned && specs.is_empty() {
        return Err(CliError::Usage(
            "usage: arks lane assign <path-or-hunk-spec>... --lane <name> (or `--all-unassigned`)"
                .into(),
        ));
    }
    if !all_unassigned && lane_resolved.is_none() {
        return Err(CliError::Usage(
            "`arks lane assign` requires `--lane <name>` or `ARKS_LANE=<name>`".into(),
        ));
    }

    colocated::preflight_mutation("lane assign")?;
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);

    if all_unassigned {
        let _wt_lock = acquire_worktree_lock(repo.common_dir(), &ws_id, "lane assign")
            .map_err(|e| CliError::Msg(e.to_string()))?;
        // Route active lane-bound leases first so sibling leased edits go to their owners.
        let lease_outcome =
            auto_attribute_for_env_and_leases(&mut repo, &kstore, &wt, None, &actor, &ws_id)?;
        if let Some(lane_name) = lane_resolved {
            let rec = assign_all_unassigned(&mut repo, &kstore, &wt, &lane_name, &actor, &ws_id)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rec).map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!(
                    "Assigned all unassigned edits to lane `{}` ({} file(s), {} hunk(s))",
                    rec.name,
                    rec.owned_files.len(),
                    rec.owned_hunks.len()
                );
            }
            return Ok(());
        }
        let outcome = lease_outcome.unwrap_or_default();
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Auto-attributed {} file(s) and {} hunk(s) via active lane leases",
                outcome.attributed_files.len(),
                outcome.attributed_hunks.len()
            );
        }
        return Ok(());
    }

    let lane_name = lane_resolved.expect("checked non-none above");
    let active_leases = IntentLeaseStore::open(repo.common_dir())
        .map_err(|e| CliError::Msg(e.to_string()))?
        .list_active();
    let pre_lanes = list_lanes(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let cur_wt = arks_kinetic::worktree_id_for_repo(&repo);
    let mut previous_owners: BTreeSet<String> = BTreeSet::new();
    let mut last_rec: Option<LaneRecord> = None;
    for spec in &specs {
        let rel_path = spec
            .split_once(':')
            .map(|(p, _)| p)
            .unwrap_or(spec.as_str())
            .trim_start_matches("./")
            .replace('\\', "/");
        if let Some(other) = active_leases
            .iter()
            .find(|r| lease_covers_path(r, &rel_path) && !lease_matches_lane(r, &lane_name))
        {
            return Err(CliError::Msg(format_lease_held_error(other)));
        }
        for other in &pre_lanes {
            if other.name == lane_name || !other.is_applied_in(&cur_wt) {
                continue;
            }
            let owns_file = other.owned_files.contains(&rel_path);
            let owns_hunks = other.owned_hunks.iter().any(|h| h.path == rel_path);
            if spec.contains(':') && !force && owns_file {
                return Err(CliError::Msg(format!(
                    "lane conflict: path `{rel_path}` is already assigned to lane `{}`; unassign it first or pass `--force`",
                    other.name
                )));
            }
            if owns_file || (owns_hunks && !spec.contains(':')) {
                previous_owners.insert(other.name.clone());
            }
        }
        let rec = if spec.contains(':') {
            assign_hunk_spec_with_converter(
                &mut repo,
                &kstore,
                &wt,
                &lane_name,
                spec,
                &actor,
                &ws_id,
                Some(&lane_checkin_converter),
            )
        } else {
            assign_file_with_options(
                &mut repo,
                &kstore,
                &wt,
                &lane_name,
                spec,
                &actor,
                &ws_id,
                force,
                Some(&lane_checkin_converter),
            )
        }
        .map_err(|e| CliError::Msg(e.to_string()))?;
        last_rec = Some(rec);
    }
    let rec = last_rec.ok_or_else(|| CliError::Msg("no paths or hunks assigned".into()))?;
    let prev_list: Vec<String> = previous_owners.into_iter().collect();
    if json_out {
        let mut val = serde_json::to_value(&rec).map_err(|e| CliError::Msg(e.to_string()))?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "previous_owners".into(),
                serde_json::Value::Array(
                    prev_list
                        .iter()
                        .cloned()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&val).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if prev_list.is_empty() {
        println!(
            "Assigned {} selector(s) to lane `{}` ({} file(s), {} hunk(s))",
            specs.len(),
            rec.name,
            rec.owned_files.len(),
            rec.owned_hunks.len()
        );
    } else {
        println!(
            "Moved {} selector(s) from [{}] to lane `{}` ({} file(s), {} hunk(s))",
            specs.len(),
            prev_list.join(", "),
            rec.name,
            rec.owned_files.len(),
            rec.owned_hunks.len()
        );
    }
    Ok(())
}

fn cmd_lane_unassign(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane unassign <path-or-hunk-spec>... --lane <name> [--json]");
        return Ok(());
    }
    let mut lane_opt: Option<String> = None;
    let mut json_out = false;
    let mut specs: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_opt = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_opt = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') => {
                specs.push(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane unassign`"
                )));
            }
        }
    }
    let lane_name = lane_opt
        .or_else(env_lane_name)
        .ok_or_else(|| CliError::Usage("`arks lane unassign` requires `--lane <name>`".into()))?;
    validate_lane_arg(&lane_name)?;
    if specs.is_empty() {
        return Err(CliError::Usage(
            "usage: arks lane unassign <path-or-hunk-spec>... --lane <name> [--json]".into(),
        ));
    }
    colocated::preflight_mutation("lane unassign")?;

    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let mut last_rec: Option<LaneRecord> = None;
    for spec in &specs {
        let rec = unassign(&repo, &kstore, &lane_name, spec, &actor, &ws_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        last_rec = Some(rec);
    }
    let rec = last_rec.ok_or_else(|| CliError::Msg("nothing unassigned".into()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rec).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Unassigned {} selector(s) from lane `{}`",
            specs.len(),
            rec.name
        );
    }
    Ok(())
}

fn read_commit_msg_file(path: &str) -> CliResult<String> {
    if path == "-" {
        use std::io::Read as _;
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        Ok(buf)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| CliError::Msg(format!("could not read `{path}`: {e}")))
    }
}

fn cmd_lane_commit(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks lane commit [<name>] (-m <msg> | -F <file>) [--lane <name>] [--author <author>] [--allow-empty-message] [--all] [--amend] [--allow-revert] [--no-verify|-n] [--json]"
        );
        return Ok(());
    }
    let mut pos_name: Option<String> = None;
    let mut lane_flag: Option<String> = None;
    let mut msg_parts: Vec<String> = Vec::new();
    let mut author_flag: Option<String> = None;
    let mut allow_empty_message = false;
    let mut include_all = false;
    let mut amend = false;
    let mut allow_revert = false;
    let mut no_verify = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg_parts.push(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--message=") => {
                msg_parts.push(s["--message=".len()..].to_string());
                i += 1;
            }
            "-F" | "--file" if i + 1 < args.len() => {
                msg_parts.push(read_commit_msg_file(&args[i + 1])?);
                i += 2;
            }
            s if s.starts_with("--file=") => {
                msg_parts.push(read_commit_msg_file(&s["--file=".len()..])?);
                i += 1;
            }
            s if s.starts_with("-F") && s.len() > 2 => {
                msg_parts.push(read_commit_msg_file(&s[2..])?);
                i += 1;
            }
            "--author" if i + 1 < args.len() => {
                author_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--author=") => {
                author_flag = Some(s["--author=".len()..].to_string());
                i += 1;
            }
            "--allow-empty-message" => {
                allow_empty_message = true;
                i += 1;
            }
            "--all" | "-a" => {
                include_all = true;
                i += 1;
            }
            "--amend" => {
                amend = true;
                i += 1;
            }
            "--allow-revert" => {
                allow_revert = true;
                i += 1;
            }
            "--no-verify" | "-n" => {
                no_verify = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                for s in &args[i + 1..] {
                    if pos_name.is_none() {
                        pos_name = Some(s.clone());
                    } else {
                        return Err(CliError::Usage(format!(
                            "unexpected argument `{s}` for `arks lane commit`"
                        )));
                    }
                }
                break;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane commit`"
                )));
            }
        }
    }

    let message = if msg_parts.is_empty() {
        None
    } else {
        let cleaned_parts: Vec<String> = msg_parts
            .iter()
            .map(|p| p.trim_end_matches(['\r', '\n']).to_string())
            .collect();
        let joined = cleaned_parts.join("\n\n");
        if joined.trim().is_empty() && !allow_empty_message {
            return Err(CliError::Msg(
                "Aborting commit due to empty commit message.".into(),
            ));
        }
        Some(if joined.trim().is_empty() {
            String::new()
        } else {
            format!("{joined}\n")
        })
    };

    let lane_name = lane_flag
        .or(pos_name)
        .or_else(env_lane_name)
        .ok_or_else(|| {
            CliError::Usage(
                "usage: arks lane commit <name> (-m <msg> | -F <file>) [--author <author>] [--allow-empty-message] [--all] [--amend] [--no-verify|-n] [--json]"
                    .into(),
            )
        })?;
    validate_lane_arg(&lane_name)?;
    colocated::preflight_mutation("lane commit")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);

    // Follow lane commits that already landed in the checkout, then refuse when the
    // checkout was moved back behind this lane's landed base (#899, #902).
    arks_kinetic::reanchor_landed_lanes(&repo).map_err(|e| CliError::Msg(e.to_string()))?;
    if let Ok(lane) = load_lane(repo.common_dir(), &lane_name)
        && lane.is_applied_in(&ws_id)
        && let Some(behind) = arks_kinetic::lane_checkout_behind(&repo, &lane)
    {
        return Err(CliError::Msg(behind.message()));
    }

    // Honor `ARKS_LANE` (for this lane) and active lane-bound leases before committing.
    let env_pref = env_lane_name();
    let pref_for_commit = env_pref.as_deref().filter(|p| *p == lane_name);
    let _ = auto_attribute_for_env_and_leases(
        &mut repo,
        &kstore,
        &wt,
        pref_for_commit,
        &actor,
        &ws_id,
    )?;

    let pre_lane =
        load_lane(repo.common_dir(), &lane_name).map_err(|e| CliError::Msg(e.to_string()))?;
    if pre_lane.applied && pre_lane.effective_worktree_id() != ws_id {
        return Err(CliError::Msg(format!(
            "cannot commit lane `{lane_name}`: lane is applied in worktree `{}` (current worktree is `{ws_id}`)",
            pre_lane.effective_worktree_id()
        )));
    }
    let old_head_oid =
        Oid::from_hex(&pre_lane.head_commit_oid).map_err(|e| CliError::Msg(e.to_string()))?;

    if pre_lane.apply_conflict.is_some() {
        // A lane applied with conflicts is finished by a merge onto `HEAD` (#982).
        if amend {
            return Err(CliError::Msg(format!(
                "cannot amend lane `{lane_name}` while its apply conflict is unfinished; run `arks lane commit {lane_name} -m <msg>` to finish it"
            )));
        }
        let Some(mut msg) = message else {
            return Err(CliError::Usage(
                "`arks lane commit` requires `-m <msg>` to finish an apply conflict".into(),
            ));
        };
        // The commit hooks run as for any lane commit, with an index of the
        // merge being recorded, and can refuse it (as `git commit` concluding a merge).
        let hooks_disabled = !crate::cmd::hooks::hooks_enabled_in_config(&repo);
        crate::cmd::policy::enforce_require_hooks_runtime(&wt, "lane commit", hooks_disabled)?;
        let skip_hooks = no_verify || hooks_disabled;
        let (merge_tree, merge_paths) =
            arks_kinetic::lanes::apply_conflict::preview_apply_conflict_resolution(
                &mut repo,
                &wt,
                &lane_name,
                Some(&lane_checkin_converter),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let paths_joined = merge_paths.join("\n");
        {
            let temp_idx =
                crate::cmd::hooks::build_temp_index_for_tree(&repo, Some(&wt), &merge_tree)?;
            let hook_envs: Vec<(&str, OsString)> = vec![
                (
                    "GIT_INDEX_FILE",
                    OsString::from(crate::cmd::hooks::shell_path_arg(temp_idx.path())),
                ),
                ("ARKS_LANE", OsString::from(&lane_name)),
                ("ARKS_LANE_PATHS", OsString::from(&paths_joined)),
            ];
            let hook_env_refs: Vec<(&str, &OsStr)> =
                hook_envs.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
            crate::cmd::hooks::run_sync_hook_with_env(
                &repo,
                skip_hooks,
                "pre-commit",
                &[],
                None,
                &hook_env_refs,
            )?;
            crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
                &repo,
                skip_hooks,
                &mut msg,
                "merge",
                None,
                &hook_env_refs,
            )?;
            crate::cmd::hooks::run_commit_msg_hook_with_env(
                &repo,
                skip_hooks,
                &mut msg,
                &hook_env_refs,
            )?;
        }
        let mut author_sig = default_author_signature(&repo);
        if let Some(ref spec) = author_flag {
            let (n, e) = crate::cmd::commit_author::author_from_arg(&repo, spec)?;
            author_sig.name = n;
            author_sig.email = e;
        }
        let committer_sig = default_signature(&repo);
        let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
        let outcome = arks_kinetic::lanes::apply_conflict::finish_apply_conflict(
            &mut repo,
            &kstore,
            &wt,
            &lane_name,
            &msg,
            None,
            author_sig,
            committer_sig,
            emit_trailer,
            &actor,
            &ws_id,
            Some(&lane_checkin_converter),
            Some(&lane_commit_signer),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
        print_apply_conflict_finish(&outcome, json_out)?;
        let post_envs = [
            ("ARKS_LANE", OsStr::new(lane_name.as_str())),
            ("ARKS_LANE_PATHS", OsStr::new(paths_joined.as_str())),
        ];
        crate::cmd::hooks::run_post_commit_hook_best_effort(&repo, skip_hooks, &post_envs);
        return Ok(());
    }

    let can_amend_head = amend && pre_lane.head_commit_oid != pre_lane.base_commit_oid;
    let mut effective_msg = match message {
        Some(m) => m,
        None if can_amend_head => {
            let raw = repo.get_object(&old_head_oid)?;
            Commit::decode(&raw.payload)?.message
        }
        None => {
            return Err(CliError::Usage(
                "`arks lane commit` requires `-m <msg>` (unless `--amend` on an existing lane commit)"
                    .into(),
            ));
        }
    };

    let amend_msg_only = can_amend_head
        && pre_lane.owned_files.is_empty()
        && pre_lane.owned_hunks.is_empty()
        && !include_all;
    let hooks_disabled = !crate::cmd::hooks::hooks_enabled_in_config(&repo);
    crate::cmd::policy::enforce_require_hooks_runtime(&wt, "lane commit", hooks_disabled)?;
    let skip_hooks = no_verify || hooks_disabled;

    let (preview_tree_oid, preview_paths) = if amend_msg_only {
        let old_commit = Commit::decode(&repo.get_object(&old_head_oid)?.payload)?;
        (old_commit.tree, Vec::new())
    } else {
        preview_lane_commit_tree_with_converter(
            &mut repo,
            &wt,
            &lane_name,
            include_all,
            Some(&lane_checkin_converter),
            allow_revert,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?
    };
    if !amend_msg_only {
        enforce_lane_lease_fencing(&repo, &wt, &lane_name, &preview_paths)?;
    }
    let lane_paths_joined = preview_paths.join("\n");
    {
        // Hooks see the checked-out `HEAD` plus this commit's own change (#978).
        let hook_tree_oid =
            arks_kinetic::lane_commit_hook_tree(&mut repo, &old_head_oid, preview_tree_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?;
        let temp_idx =
            crate::cmd::hooks::build_temp_index_for_tree(&repo, Some(&wt), &hook_tree_oid)?;
        let hook_envs: Vec<(&str, OsString)> = vec![
            (
                "GIT_INDEX_FILE",
                OsString::from(crate::cmd::hooks::shell_path_arg(temp_idx.path())),
            ),
            ("ARKS_LANE", OsString::from(&lane_name)),
            ("ARKS_LANE_PATHS", OsString::from(&lane_paths_joined)),
        ];
        let hook_env_refs: Vec<(&str, &OsStr)> =
            hook_envs.iter().map(|(k, v)| (*k, v.as_os_str())).collect();
        // A hook may rewrite a lane file and stage it again (formatter + `git add`).
        // Remember what was staged and which hunks existed, so the re-staged edits can
        // follow the lane as they would follow `git commit` (#900).
        let track_restage = !skip_hooks && !amend_msg_only && !preview_paths.is_empty();
        let staged_before = if track_restage {
            hook_index_oids(&repo, temp_idx.path(), &preview_paths)
        } else {
            Default::default()
        };
        let track_new_files = !skip_hooks && !amend_msg_only;
        let index_paths_before = if track_new_files {
            hook_index_paths(&repo, temp_idx.path())
        } else {
            Default::default()
        };
        let hunks_before = if track_restage {
            arks_kinetic::working_tree_hunk_hashes(
                &mut repo,
                &wt,
                &preview_paths,
                Some(&lane_checkin_converter),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?
        } else {
            Default::default()
        };
        crate::cmd::hooks::run_sync_hook_with_env(
            &repo,
            skip_hooks,
            "pre-commit",
            &[],
            None,
            &hook_env_refs,
        )?;
        if track_restage {
            let staged_after = hook_index_oids(&repo, temp_idx.path(), &preview_paths);
            let restaged: Vec<String> = preview_paths
                .iter()
                .filter(|p| staged_before.get(*p) != staged_after.get(*p))
                .cloned()
                .collect();
            if !restaged.is_empty() {
                arks_kinetic::adopt_hook_restaged_hunks(
                    &mut repo,
                    &kstore,
                    &wt,
                    &lane_name,
                    &restaged,
                    &hunks_before,
                    &actor,
                    &ws_id,
                    Some(&lane_checkin_converter),
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;
            }
        }
        if track_new_files {
            let added: Vec<String> = hook_index_paths(&repo, temp_idx.path())
                .difference(&index_paths_before)
                .cloned()
                .collect();
            adopt_hook_staged_new_files(
                &mut repo, &kstore, &wt, &lane_name, &added, &actor, &ws_id,
            )?;
        }
        let (prep_source, prep_sha) = if can_amend_head {
            ("commit", Some(old_head_oid.to_hex()))
        } else {
            ("message", None)
        };
        crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
            &repo,
            skip_hooks,
            &mut effective_msg,
            prep_source,
            prep_sha.as_deref(),
            &hook_env_refs,
        )?;
        crate::cmd::hooks::run_commit_msg_hook_with_env(
            &repo,
            skip_hooks,
            &mut effective_msg,
            &hook_env_refs,
        )?;
    }

    let post_envs = [
        ("ARKS_LANE", OsStr::new(lane_name.as_str())),
        ("ARKS_LANE_PATHS", OsStr::new(lane_paths_joined.as_str())),
    ];

    let mut author_sig = default_author_signature(&repo);
    let author_explicit = if let Some(ref spec) = author_flag {
        let (n, e) = crate::cmd::commit_author::author_from_arg(&repo, spec)?;
        author_sig.name = n;
        author_sig.email = e;
        true
    } else {
        false
    };
    let committer_sig = default_signature(&repo);

    if amend_msg_only {
        amend_lane_head_in_place(
            &mut repo,
            &kstore,
            pre_lane,
            old_head_oid,
            effective_msg,
            author_explicit.then_some(&author_sig),
            &actor,
            &ws_id,
            json_out,
        )?;
        crate::cmd::hooks::run_post_commit_hook_best_effort(&repo, skip_hooks, &post_envs);
        return Ok(());
    }

    if !amend_msg_only {
        enforce_lane_lease_fencing(&repo, &wt, &lane_name, &preview_paths)?;
    }

    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let mut outcome = commit_lane_with_hooks(
        &mut repo,
        &kstore,
        &wt,
        &lane_name,
        &effective_msg,
        author_sig,
        committer_sig,
        include_all,
        emit_trailer,
        &actor,
        &ws_id,
        Some(&lane_checkin_converter),
        Some(&lane_commit_signer),
        can_amend_head,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    if can_amend_head {
        outcome =
            squash_amended_lane_commit(&mut repo, &kstore, outcome, old_head_oid, &actor, &ws_id)?;
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        for w in &outcome.warnings {
            eprintln!("warning: {w}");
        }
        println!(
            "Committed lane `{}` -> {} (change={})",
            outcome.lane.name,
            &outcome.commit_oid[..8.min(outcome.commit_oid.len())],
            &outcome.change_uid[..8.min(outcome.change_uid.len())]
        );
    }
    crate::cmd::hooks::run_post_commit_hook_best_effort(&repo, skip_hooks, &post_envs);
    Ok(())
}

/// Output of a finished apply conflict (#982): the merge commit and the new base.
pub(crate) fn print_apply_conflict_finish(
    outcome: &arks_kinetic::LaneCommitOutcome,
    json_out: bool,
) -> CliResult<()> {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }
    for w in &outcome.warnings {
        eprintln!("warning: {w}");
    }
    let base = &outcome.lane.base_commit_oid;
    println!(
        "Committed lane `{}` -> {} (merge onto {}; the lane continues from there)",
        outcome.lane.name,
        &outcome.commit_oid[..8.min(outcome.commit_oid.len())],
        &base[..8.min(base.len())]
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn amend_lane_head_in_place(
    repo: &mut Repository,
    kstore: &KineticStore,
    mut lane: LaneRecord,
    old_head_oid: Oid,
    new_message: String,
    author_override: Option<&arks_object::Signature>,
    actor: &str,
    ws_id: &str,
    json_out: bool,
) -> CliResult<()> {
    let old_commit = Commit::decode(&repo.get_object(&old_head_oid)?.payload)?;
    let old_env = kstore
        .get_or_synth_envelope(repo, &old_head_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let mut preds = old_env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: old_head_oid.to_hex(),
        cause: MutationCause::Amend,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.to_string(),
    });
    let sig = default_signature(repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(repo);
    let old_had_sig = old_commit.gpgsig.is_some();
    let (new_oid, new_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        repo,
        kstore,
        KineticCommitSpec {
            tree_oid: old_commit.tree,
            parents: old_commit.parents,
            author: author_override.cloned().unwrap_or(old_commit.author),
            committer: sig,
            message: new_message,
            change_uid: old_env.change_uid,
            predecessors: preds,
            conflict_manifest: None,
            provenance: old_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&old_head_oid, old_had_sig)),
    )?;
    kstore
        .pin_gc_keep_ref(repo, &new_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let op = {
        let _wt_lock = acquire_worktree_lock(repo.common_dir(), ws_id, "lane commit --amend")
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let _bm_lock = acquire_bookmarks_lock(repo.common_dir(), "lane commit --amend")
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let _lane_lock =
            acquire_lane_scoped_lock(repo.common_dir(), &lane.name, "lane commit --amend")
                .map_err(|e| CliError::Msg(e.to_string()))?;

        let mut pre_lanes = BTreeMap::new();
        for l in list_lanes(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))? {
            pre_lanes.insert(l.name.clone(), l);
        }
        let (heads, mut view) = kstore
            .journal()
            .current_view()
            .map_err(|e| CliError::Msg(e.to_string()))?;
        view.record_change_commit(
            &new_env.change_uid.to_base32(),
            &new_oid.to_hex(),
            Some(&old_head_oid.to_hex()),
        );
        let lref = lane_ref_name(&lane.name);
        colocated::cas_update_ref(repo, &lref, &new_oid)?;
        view.refs.insert(lref, RefState::Resolved(new_oid.to_hex()));
        if let Some(ref bm) = lane.bookmark {
            let refname = if bm.starts_with("refs/") {
                bm.clone()
            } else {
                format!("refs/heads/{bm}")
            };
            colocated::cas_update_ref(repo, &refname, &new_oid)?;
            view.refs
                .insert(refname, RefState::Resolved(new_oid.to_hex()));
        }
        apply_bookmarks_for_change_rewrite_in_view(
            repo,
            kstore,
            &mut view,
            new_env.change_uid,
            &old_head_oid,
            &new_oid,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
        lane.head_commit_oid = new_oid.to_hex();
        lane.updated_at_ms = arks_kinetic::atomic::now_ms();
        save_lane(repo.common_dir(), &lane).map_err(|e| CliError::Msg(e.to_string()))?;

        let mut post_lanes = BTreeMap::new();
        for l in list_lanes(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))? {
            post_lanes.insert(l.name.clone(), l);
        }
        let op = kstore
            .journal()
            .commit_op(
                heads,
                &view,
                actor,
                ws_id,
                vec![
                    "arks".into(),
                    "lane".into(),
                    "commit".into(),
                    "--amend".into(),
                    lane.name.clone(),
                ],
                format!("amend virtual lane `{}` -> {}", lane.name, new_oid.to_hex()),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        save_lane_op_snapshot(
            repo.common_dir(),
            &LaneOpSnapshot {
                op_id: op.op_id.clone(),
                pre_lanes,
                post_lanes,
                pre_wt_tree_oid: None,
                post_wt_tree_oid: None,
                pre_index_tree_oid: None,
                post_index_tree_oid: None,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
        op
    };

    let out = arks_kinetic::LaneCommitOutcome {
        lane,
        commit_oid: new_oid.to_hex(),
        tree_oid: old_commit.tree.to_hex(),
        change_uid: new_env.change_uid.to_base32(),
        op_id: op.op_id,
        refreshed_lanes: Vec::new(),
        warnings: Vec::new(),
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Amended lane `{}` -> {} (change={})",
            out.lane.name,
            &out.commit_oid[..8.min(out.commit_oid.len())],
            &out.change_uid[..8.min(out.change_uid.len())]
        );
    }
    Ok(())
}

fn squash_amended_lane_commit(
    repo: &mut Repository,
    kstore: &KineticStore,
    mut outcome: arks_kinetic::LaneCommitOutcome,
    old_head_oid: Oid,
    actor: &str,
    ws_id: &str,
) -> CliResult<arks_kinetic::LaneCommitOutcome> {
    let intermediate_oid =
        Oid::from_hex(&outcome.commit_oid).map_err(|e| CliError::Msg(e.to_string()))?;
    let inter_commit = Commit::decode(&repo.get_object(&intermediate_oid)?.payload)?;
    let old_head_commit = Commit::decode(&repo.get_object(&old_head_oid)?.payload)?;
    let old_env = kstore
        .get_or_synth_envelope(repo, &old_head_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut preds = old_env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: old_head_oid.to_hex(),
        cause: MutationCause::Amend,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.to_string(),
    });
    let sig = default_signature(repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(repo);
    let old_had_sig = old_head_commit.gpgsig.is_some();
    let (amended_oid, amended_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        repo,
        kstore,
        KineticCommitSpec {
            tree_oid: inter_commit.tree,
            parents: old_head_commit.parents,
            author: old_head_commit.author,
            committer: sig,
            message: inter_commit.message,
            change_uid: old_env.change_uid,
            predecessors: preds,
            conflict_manifest: None,
            provenance: old_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&old_head_oid, old_had_sig)),
    )?;
    kstore
        .pin_gc_keep_ref(repo, &amended_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let _bm_lock = acquire_bookmarks_lock(repo.common_dir(), "lane commit --amend")
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_snap = load_lane_op_snapshot(repo.common_dir(), &outcome.op_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    view.record_change_commit(
        &amended_env.change_uid.to_base32(),
        &amended_oid.to_hex(),
        Some(&intermediate_oid.to_hex()),
    );
    // The amended commit also replaces the old lane head under the same `ChangeUid`;
    // leaving it indexed would make the change read as two commits (#952).
    view.record_change_commit(
        &amended_env.change_uid.to_base32(),
        &amended_oid.to_hex(),
        Some(&old_head_oid.to_hex()),
    );
    let lref = lane_ref_name(&outcome.lane.name);
    colocated::cas_update_ref(repo, &lref, &amended_oid)?;
    view.refs
        .insert(lref, RefState::Resolved(amended_oid.to_hex()));
    if let Some(ref bm) = outcome.lane.bookmark {
        let refname = if bm.starts_with("refs/") {
            bm.clone()
        } else {
            format!("refs/heads/{bm}")
        };
        colocated::cas_update_ref(repo, &refname, &amended_oid)?;
        view.refs
            .insert(refname, RefState::Resolved(amended_oid.to_hex()));
    }
    apply_bookmarks_for_change_rewrite_in_view(
        repo,
        kstore,
        &mut view,
        amended_env.change_uid,
        &old_head_oid,
        &amended_oid,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    outcome.lane.head_commit_oid = amended_oid.to_hex();
    outcome.lane.updated_at_ms = arks_kinetic::atomic::now_ms();
    save_lane(repo.common_dir(), &outcome.lane).map_err(|e| CliError::Msg(e.to_string()))?;

    let mut post_lanes = BTreeMap::new();
    for l in list_lanes(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))? {
        post_lanes.insert(l.name.clone(), l);
    }
    let op = kstore
        .journal()
        .commit_op(
            heads,
            &view,
            actor,
            ws_id,
            vec![
                "arks".into(),
                "lane".into(),
                "commit".into(),
                "--amend".into(),
                outcome.lane.name.clone(),
            ],
            format!(
                "amend virtual lane `{}` -> {}",
                outcome.lane.name,
                amended_oid.to_hex()
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if let Some(snap) = prev_snap {
        save_lane_op_snapshot(
            repo.common_dir(),
            &LaneOpSnapshot {
                op_id: op.op_id.clone(),
                pre_lanes: snap.pre_lanes,
                post_lanes,
                pre_wt_tree_oid: snap.pre_wt_tree_oid,
                post_wt_tree_oid: snap.post_wt_tree_oid,
                pre_index_tree_oid: snap.pre_index_tree_oid,
                post_index_tree_oid: snap.post_index_tree_oid,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    }

    outcome.commit_oid = amended_oid.to_hex();
    outcome.change_uid = amended_env.change_uid.to_base32();
    outcome.op_id = op.op_id;
    Ok(outcome)
}

fn cmd_lane_absorb(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane absorb [--lane <name>] [-n|--dry-run] [--json]");
        return Ok(());
    }
    let mut target_lane: Option<String> = None;
    let mut dry_run = false;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                target_lane = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                target_lane = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "-n" | "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane absorb`"
                )));
            }
        }
    }
    if let Some(ref name) = target_lane {
        validate_lane_arg(name)?;
    }

    let (mut repo, kstore, _) = if dry_run {
        let Some(opened) = open_kinetic_if_enabled(false)? else {
            return emit_kinetic_disabled_notice("lane absorb", json_out);
        };
        opened
    } else {
        colocated::preflight_mutation("lane absorb")?;
        open_kinetic_and_sync(false)?
    };
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let plan = absorb_into_lanes(
        &mut repo,
        &kstore,
        &wt,
        target_lane.as_deref(),
        dry_run,
        &actor,
        &ws_id,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let prefix = if plan.dry_run { "Dry run: " } else { "" };
        println!(
            "{prefix}routed {} change(s) into lanes ({} ambiguous)",
            plan.routed.len(),
            plan.ambiguous.len()
        );
        for item in &plan.routed {
            println!("  -> {}  {} ({})", item.lane, item.path, item.reason);
        }
        for amb in &plan.ambiguous {
            println!("  !  {} ({})", amb.path, amb.reason);
        }
    }
    Ok(())
}

fn cmd_lane_repair(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane repair [<name>] [--lane <name>] [--restore-content] [--json]");
        return Ok(());
    }
    let mut pos_name: Option<String> = None;
    let mut lane_flag: Option<String> = None;
    let mut restore_content = false;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--restore-content" => {
                restore_content = true;
                i += 1;
            }
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane repair`"
                )));
            }
        }
    }
    let target_lane = lane_flag.or(pos_name);
    if let Some(ref name) = target_lane {
        validate_lane_arg(name)?;
    }
    colocated::preflight_mutation("lane repair")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let scopes = collect_lease_lane_scopes(repo.common_dir(), &ws_id);
    // Put reverted lane content back first, so the repair below drops the hunk records
    // that described its removal (#950).
    let restored_content = if restore_content {
        arks_kinetic::restore_reverted_lane_content(
            &mut repo,
            &wt,
            target_lane.as_deref(),
            Some(&lane_checkin_converter),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?
    } else {
        Vec::new()
    };
    let mut outcome = repair_lanes(
        &mut repo,
        &kstore,
        &wt,
        target_lane.as_deref(),
        &scopes,
        arks_kinetic::atomic::now_ms(),
        &actor,
        &ws_id,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    outcome.restored_content = restored_content;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        for path in &outcome.restored_content {
            println!("restored {path}");
        }
        println!(
            "Repaired {} lane(s) ({} conflict warning(s))",
            outcome.repaired_lanes.len(),
            outcome.skipped_conflicts.len()
        );
        for entry in &outcome.repaired_lanes {
            println!(
                "  {}  -stale_hunks={} -dup_hunks={} -clean_files={} +files={} +hunks={} +refs={}",
                entry.lane,
                entry.removed_stale_hunks,
                entry.removed_duplicate_hunks,
                entry.removed_clean_files,
                entry.attributed_files,
                entry.attributed_hunks,
                entry.refs_restored
            );
            if entry.refs_restored > 0 {
                println!("    restored {}", arks_kinetic::lane_ref_name(&entry.lane));
            }
        }
    }
    Ok(())
}

fn cmd_lane_push(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks lane push [<name>] [--lane <name>] [--remote <name|url>] [--onto <branch>] [--force-with-lease] [--json]"
        );
        return Ok(());
    }
    let mut pos_name: Option<String> = None;
    let mut lane_flag: Option<String> = None;
    let mut remote_arg: Option<String> = None;
    let mut onto_arg: Option<String> = None;
    let mut force_with_lease = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--remote" | "-R" if i + 1 < args.len() => {
                remote_arg = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--remote=") => {
                remote_arg = Some(s["--remote=".len()..].to_string());
                i += 1;
            }
            "--onto" if i + 1 < args.len() => {
                onto_arg = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--onto=") => {
                onto_arg = Some(s["--onto=".len()..].to_string());
                i += 1;
            }
            "--force-with-lease" => {
                force_with_lease = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane push`"
                )));
            }
        }
    }

    let lane_name = lane_flag
        .or(pos_name)
        .or_else(env_lane_name)
        .ok_or_else(|| {
            CliError::Usage(
                "usage: arks lane push <name> [--remote <name|url>] [--onto <branch>] [--force-with-lease] [--json]"
                    .into(),
            )
        })?;
    validate_lane_arg(&lane_name)?;
    colocated::preflight_mutation("lane push")?;

    let repo = open_repo()?;
    let lane =
        load_lane(repo.common_dir(), &lane_name).map_err(|e| CliError::Msg(e.to_string()))?;
    drop(repo);

    if let Some(target_branch) = onto_arg {
        let mut onto_args = vec![
            "--onto".to_string(),
            target_branch,
            "-r".to_string(),
            lane.head_commit_oid.clone(),
            "--base".to_string(),
            lane.base_commit_oid.clone(),
        ];
        if let Some(rem) = remote_arg {
            onto_args.push(rem);
        }
        if json_out {
            onto_args.push("--json".to_string());
        }
        return crate::cmd::kinetic::push_onto::cmd_push_onto(&onto_args);
    }

    let remote = remote_arg.unwrap_or_else(|| "origin".to_string());
    let target_branch = lane.bookmark.clone().unwrap_or_else(|| lane.name.clone());
    let refname = format!("refs/heads/{target_branch}");
    let mut push_args = Vec::new();
    if json_out {
        push_args.push("--quiet".to_string());
    }
    if force_with_lease {
        push_args.push("--force-with-lease".to_string());
    }
    push_args.push(remote.clone());
    push_args.push(format!("{}:{refname}", lane.head_commit_oid));
    crate::cmd::push::cmd_push(&push_args)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "lane": lane.name,
                "remote": remote,
                "refname": refname,
                "commit_oid": lane.head_commit_oid,
                "force_with_lease": force_with_lease
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Pushed lane `{}` ({}) -> {} ({})",
            lane.name,
            &lane.head_commit_oid[..8.min(lane.head_commit_oid.len())],
            refname,
            remote
        );
    }
    Ok(())
}

fn release_lane_intent_leases(common_dir: &Path, lane_name: &str) {
    if let Ok(mut store) = IntentLeaseStore::open(common_dir) {
        let to_release: Vec<(String, String)> = store
            .list_active()
            .into_iter()
            .filter(|r| r.lane.as_deref() == Some(lane_name))
            .map(|r| (r.resource_id, r.holder))
            .collect();
        if !to_release.is_empty() {
            for (res, holder) in to_release {
                let _ = store.release(&res, &holder);
            }
            let _ = store.save();
        }
    }
}

fn cmd_lane_delete(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane delete <name> [--force] [--json]");
        return Ok(());
    }
    let mut lane_flag: Option<String> = None;
    let mut pos_name: Option<String> = None;
    let mut force = false;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--force" | "-f" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane delete`"
                )));
            }
        }
    }
    let lane_name = lane_flag.or(pos_name).ok_or_else(|| {
        CliError::Usage("usage: arks lane delete <name> [--force] [--json]".into())
    })?;
    validate_lane_arg(&lane_name)?;
    colocated::preflight_mutation("lane delete")?;

    let Some((mut repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("lane delete", json_out);
    };
    let wt = work_tree(&repo)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let landed_by = if force {
        load_lane(repo.common_dir(), &lane_name)
            .ok()
            .and_then(|l| lane_landed(&repo, &l))
    } else {
        None
    };
    let outcome = delete_lane_op(&mut repo, &kstore, &wt, &lane_name, force, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    release_lane_intent_leases(repo.common_dir(), &lane_name);
    if let Some(by) = landed_by
        && !json_out
    {
        eprintln!(
            "note: lane `{}` had already landed in HEAD ({}); `arks lane retire {}` removes landed lanes without --force",
            outcome.name,
            by.as_str(),
            outcome.name
        );
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "deleted": outcome.name,
                "deleted_ref": outcome.deleted_ref,
                "had_unintegrated_commits": outcome.had_unintegrated_commits,
                "landed_by": landed_by.map(|b| b.as_str()),
                "op_id": outcome.op_id,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Deleted virtual lane `{}`.", outcome.name);
    }
    Ok(())
}

fn cmd_lane_retire(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks lane retire <name> [--json]");
        return Ok(());
    }
    let mut lane_flag: Option<String> = None;
    let mut pos_name: Option<String> = None;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane_flag = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--lane=") => {
                lane_flag = Some(s["--lane=".len()..].to_string());
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && pos_name.is_none() => {
                pos_name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks lane retire`"
                )));
            }
        }
    }
    let lane_name = lane_flag
        .or(pos_name)
        .ok_or_else(|| CliError::Usage("usage: arks lane retire <name> [--json]".into()))?;
    validate_lane_arg(&lane_name)?;
    colocated::preflight_mutation("lane retire")?;

    let Some((mut repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("lane retire", json_out);
    };
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let outcome = retire_lane_op(&mut repo, &kstore, &lane_name, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    release_lane_intent_leases(repo.common_dir(), &lane_name);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "retired": outcome.name,
                "landed_by": outcome.landed_by.as_str(),
                "deleted_ref": outcome.deleted_ref,
                "op_id": outcome.op_id,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Retired landed virtual lane `{}` (landed by {}).",
            outcome.name,
            outcome.landed_by.as_str()
        );
    }
    Ok(())
}
