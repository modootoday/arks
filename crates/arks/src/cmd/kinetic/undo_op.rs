#![forbid(unsafe_code)]
//! `arks undo [N] [--preview|-i] [--json]`, `arks redo [--json]`, and `arks op log|restore|revert [--json]`.

use crate::cmd::kinetic::user_staging::UserStaging;
use crate::cmd::kinetic::{
    colocated, commit_subject, default_actor, emit_kinetic_disabled_notice,
    materialize_commit_to_worktree, open_kinetic_and_sync, open_kinetic_if_enabled, tui,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{KineticStore, RefState, RepoView, Visibility};
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_UNDO_TUI_STEPS: usize = 30;
const MAX_SMARTLOG_PREVIEW_COMMITS: usize = 12;
const MAX_REDO_BOOKKEEPING_OPS: usize = 16;

const OP_HELP: &str = "\
Usage: arks op <log|restore|revert> [<args>]

Inspect or travel through immutable K-Journal operation history (also `arks kinetic op`).

Subcommands:
  log     [-n|--limit <N>] [--json]        Show recent K-Journal operations
  restore <op-id-prefix> [--json]          Restore repository state to a historical operation
  revert  <op-id-prefix> [--json]          Revert the effect of a specific operation";

fn short_ref_state(state: &RefState) -> String {
    match state {
        RefState::Resolved(hex) => hex[..8.min(hex.len())].to_string(),
        RefState::Conflicted(targets) => {
            let parts: Vec<String> = targets
                .iter()
                .map(|h| h[..8.min(h.len())].to_string())
                .collect();
            format!("conflict({})", parts.join("|"))
        }
    }
}

fn format_ref_change(
    rname: &str,
    before: Option<&RefState>,
    after: Option<&RefState>,
) -> Option<String> {
    match (before, after) {
        (None, Some(a)) => Some(format!("+ {rname} -> {}", short_ref_state(a))),
        (Some(b), None) => Some(format!("- {rname} (was {})", short_ref_state(b))),
        (Some(b), Some(a)) => Some(format!(
            "~ {rname}: {} -> {}",
            short_ref_state(b),
            short_ref_state(a)
        )),
        (None, None) => None,
    }
}

fn format_head_summary(repo: &Repository, hex: &str) -> String {
    let short = &hex[..8.min(hex.len())];
    if let Ok(oid) = Oid::from_hex(hex)
        && let Ok(raw) = repo.get_object(&oid)
        && let Ok(commit) = Commit::decode(&raw.payload)
    {
        return format!("{short} {}", commit_subject(&commit.message));
    }
    short.to_string()
}

fn render_view_smartlog_lines(
    repo: &Repository,
    kstore: &KineticStore,
    view: &RepoView,
) -> Vec<String> {
    let target_wc = colocated::current_wc_oid_for_repo(repo, view);
    let mut bookmarks_by_oid: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut trunk_hexes: BTreeSet<String> = BTreeSet::new();
    for (rname, state) in &view.refs {
        if let Some(short) = rname.strip_prefix("refs/heads/") {
            for t in state.targets() {
                bookmarks_by_oid
                    .entry(t.to_string())
                    .or_default()
                    .push(short.to_string());
                if matches!(short, "main" | "master") {
                    trunk_hexes.insert(t.to_string());
                }
            }
        } else if rname.starts_with("refs/remotes/") {
            for t in state.targets() {
                trunk_hexes.insert(t.to_string());
            }
        }
    }

    let mut queue: VecDeque<Oid> = VecDeque::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let push_hex = |hex: &str, q: &mut VecDeque<Oid>, s: &mut BTreeSet<String>| {
        if let Ok(oid) = Oid::from_hex(hex)
            && s.insert(oid.to_hex())
        {
            q.push_back(oid);
        }
    };
    if let Some(wc) = target_wc {
        push_hex(&wc.to_hex(), &mut queue, &mut seen);
    }
    if let Some(ref h) = view.head_oid {
        push_hex(h, &mut queue, &mut seen);
    }
    for h in &view.visible_heads {
        push_hex(h, &mut queue, &mut seen);
    }
    for (rname, state) in &view.refs {
        if rname.starts_with("refs/heads/") {
            for t in state.targets() {
                push_hex(t, &mut queue, &mut seen);
            }
        }
    }

    let mut rows: Vec<String> = Vec::new();
    while let Some(oid) = queue.pop_front() {
        if rows.len() >= MAX_SMARTLOG_PREVIEW_COMMITS {
            break;
        }
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        let hex = oid.to_hex();
        let env = kstore.get_or_synth_envelope(repo, &oid).ok();
        let short_uid = env
            .as_ref()
            .map(|e| {
                let u = e.change_uid.to_base32();
                format!("k-{}", &u[..8.min(u.len())])
            })
            .unwrap_or_else(|| "k-????????".to_string());
        let is_wc = target_wc == Some(oid);
        let is_trunk = trunk_hexes.contains(&hex)
            || env
                .as_ref()
                .is_some_and(|e| e.visibility == Visibility::Public);
        let glyph = if is_wc {
            "@"
        } else if is_trunk {
            "*"
        } else {
            "o"
        };
        let bm_badge = match bookmarks_by_oid.get(&hex) {
            Some(list) if !list.is_empty() => format!(" [{}]", list.join(",")),
            _ => String::new(),
        };
        rows.push(format!(
            "{glyph} {short_uid} {}{} {}",
            &hex[..8.min(hex.len())],
            bm_badge,
            commit_subject(&commit.message)
        ));
        for parent in &commit.parents {
            let phex = parent.to_hex();
            if seen.insert(phex) {
                queue.push_back(*parent);
            }
        }
    }

    let mut out = Vec::with_capacity(rows.len().saturating_mul(2));
    for (idx, row) in rows.iter().enumerate() {
        out.push(row.clone());
        if idx + 1 < rows.len() {
            out.push("|".to_string());
        }
    }
    out
}

fn build_undo_candidates(
    repo: &Repository,
    kstore: &KineticStore,
) -> CliResult<(Vec<tui::UndoCandidate>, Vec<String>)> {
    let mut candidates = Vec::new();
    let mut target_op_ids = Vec::new();
    for step in 1..=MAX_UNDO_TUI_STEPS {
        let Ok(preview) = kstore.journal().preview_undo(step) else {
            break;
        };
        let (target_op, target_view) = kstore
            .journal()
            .load_at_op(&preview.target_op_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let refs_changed: Vec<String> = preview
            .refs_changed
            .iter()
            .filter_map(|(rname, before, after)| {
                format_ref_change(rname, before.as_ref(), after.as_ref())
            })
            .collect();
        let heads_added: Vec<String> = preview
            .heads_added
            .iter()
            .map(|h| format_head_summary(repo, h))
            .collect();
        let heads_removed: Vec<String> = preview
            .heads_removed
            .iter()
            .map(|h| format_head_summary(repo, h))
            .collect();
        let smartlog_lines = render_view_smartlog_lines(repo, kstore, &target_view);
        let command = if target_op.command.is_empty() {
            "arks".to_string()
        } else {
            target_op.command.join(" ")
        };
        target_op_ids.push(target_op.op_id.clone());
        candidates.push(tui::UndoCandidate {
            step,
            op_id_short: target_op.op_id[..12.min(target_op.op_id.len())].to_string(),
            timestamp: tui::format_timestamp_utc(target_op.timestamp_ms),
            command,
            summary: target_op.description,
            refs_changed,
            heads_added,
            heads_removed,
            smartlog_lines,
        });
    }
    Ok((candidates, target_op_ids))
}

pub(crate) struct UndoExecOutcome {
    pub op_id: String,
    pub target_op_id: String,
    pub working_copy_oid: Option<String>,
    pub restored_lanes: Option<Vec<String>>,
    pub undone: Vec<serde_json::Value>,
    pub undone_ops: Vec<arks_kinetic::Operation>,
    pub notes: Vec<String>,
}

/// Undo `steps` latest K-Journal operations on an explicit `repo` and `kstore`.
pub(crate) fn undo_steps_in_repo(
    repo: &mut Repository,
    kstore: &KineticStore,
    steps: usize,
    chosen_target_op_id: Option<String>,
    include_external: bool,
    actor: &str,
    ws_id: &str,
) -> CliResult<UndoExecOutcome> {
    let (_, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(repo, &cur_view);

    let explicit_target = chosen_target_op_id.is_some();
    let target_op_id = match chosen_target_op_id {
        Some(id) => id,
        None => {
            kstore
                .journal()
                .preview_undo_strict(steps)
                .map_err(|e| CliError::Msg(e.to_string()))?
                .target_op_id
        }
    };

    let heads_now = kstore.journal().head_op_ids().unwrap_or_default();
    let undone = undone_operations(kstore, heads_now.last(), &target_op_id);
    if !include_external {
        refuse_external_import(&undone)?;
    }
    let undone_json: Vec<serde_json::Value> = undone
        .iter()
        .map(|op| serde_json::json!({ "op_id": op.op_id, "description": op.description }))
        .collect();
    let workspace_notes = workspace_notes(repo, &undone);

    let mut is_lane_op = false;
    if !explicit_target
        && let Some(tip_id) = heads_now.last()
        && let Ok(mut cur) = kstore.journal().load_op(tip_id)
    {
        let mut walk_ok = true;
        let mut all_undone_are_lane = steps > 0;
        for _ in 0..steps {
            if arks_kinetic::load_lane_op_snapshot(repo.common_dir(), &cur.op_id)
                .ok()
                .flatten()
                .is_none()
            {
                all_undone_are_lane = false;
            }
            if let Some(pid) = cur.parent_ops.first().cloned()
                && let Ok(parent) = kstore.journal().load_op(&pid)
            {
                cur = parent;
            } else {
                walk_ok = false;
                break;
            }
        }
        if walk_ok && all_undone_are_lane {
            is_lane_op = true;
        }
    }

    if is_lane_op && let Ok(wt) = crate::util::work_tree(repo) {
        let outcome = arks_kinetic::undo_lane_op(repo, kstore, &wt, steps, actor, ws_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        return Ok(UndoExecOutcome {
            op_id: outcome.undo_op_id,
            target_op_id: outcome.restored_target_op_id,
            working_copy_oid: None,
            restored_lanes: Some(outcome.restored_lanes),
            undone: undone_json,
            undone_ops: undone,
            notes: workspace_notes,
        });
    }

    // Load and verify target view, sync Git refs/HEAD/index/worktree, record the exact
    // colocated HEAD state, and commit the undo op atomically so the next command sees
    // zero HEAD mismatch (preserving `arks undo` -> `arks redo`).
    let (heads, _) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let (_, mut restored_view) = kstore
        .journal()
        .load_at_op(&target_op_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(
        repo,
        kstore,
        &restored_view,
        Some(target_op_id.as_str()),
        prev_wc.as_ref(),
        "undo",
    )?;
    colocated::record_colocated_head_in_view(repo, &mut restored_view);
    sync_unmanaged_refs_in_view(repo, &mut restored_view)?;
    let (pre_lanes, post_lanes, _restored_lanes) =
        arks_kinetic::restore_lanes_and_refs_at_op(repo, kstore, &target_op_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let surviving_lanes: BTreeSet<String> = post_lanes.keys().cloned().collect();
    if let Ok(mut istore) = arks_lease::IntentLeaseStore::open(repo.common_dir()) {
        let _ = istore.prune_to_op_state(&surviving_lanes, restored_view.lease_epoch);
    }
    let op = kstore
        .journal()
        .commit_op(
            heads,
            &restored_view,
            actor,
            ws_id,
            vec!["arks".into(), "undo".into(), steps.to_string()],
            format!(
                "undo {steps} op(s) -> {}",
                &target_op_id[..12.min(target_op_id.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = arks_kinetic::save_lane_op_snapshot(
        repo.common_dir(),
        &arks_kinetic::LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    );

    Ok(UndoExecOutcome {
        op_id: op.op_id,
        target_op_id,
        working_copy_oid: colocated::current_wc_oid_for_repo(repo, &restored_view)
            .map(|o| o.to_hex()),
        restored_lanes: None,
        undone: undone_json,
        undone_ops: undone,
        notes: workspace_notes,
    })
}

pub fn cmd_undo(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks undo [<N>] [--preview|-n|--dry-run] [-i|--interactive] [--include-external] [--json]\n\n\
             Atomically undo the last N K-Journal operations (default: 1; also `arks kinetic undo`).\n\
             The operations that were undone are listed. An operation that records changes made\n\
             with Git outside arks is undone only with --include-external. Workspace directories\n\
             are not created or removed by undo; use `arks ws remove` / `arks ws spawn`."
        );
        return Ok(());
    }
    let mut steps: usize = 1;
    let mut steps_set = false;
    let mut preview = false;
    let mut interactive = false;
    let mut json_out = false;
    let mut include_external = false;

    for a in args {
        match a.as_str() {
            "--include-external" => include_external = true,
            "--preview" | "--dry-run" | "-n" => preview = true,
            "-i" | "--interactive" => interactive = true,
            "--json" => json_out = true,
            s if !s.starts_with('-') && !steps_set => {
                steps = s
                    .parse()
                    .map_err(|_| CliError::Usage(format!("invalid undo step count `{s}`")))?;
                steps_set = true;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks undo`"
                )));
            }
        }
    }

    if interactive && !preview {
        tui::ensure_interactive_available(tui::TuiFlow::Undo, json_out)?;
    }

    if !preview {
        colocated::preflight_mutation("undo")?;
    }

    let mut chosen_target_op_id: Option<String> = None;
    if interactive && !preview {
        // Strictly read-only pre-TUI inspection: never enable Kinetic or commit ops on cancel.
        let ro_repo = crate::util::open_repo()?;
        let Some(ro_kstore) = KineticStore::open_readonly(ro_repo.common_dir())
            .map_err(|e| CliError::Msg(e.to_string()))?
        else {
            return Err(CliError::Msg(
                "Kinetic mode is not enabled in this repository; no operations available to undo"
                    .into(),
            ));
        };
        let (candidates, target_op_ids) = build_undo_candidates(&ro_repo, &ro_kstore)?;
        drop(ro_kstore);
        drop(ro_repo);
        let Some(chosen_steps) = tui::run_undo_tui(&candidates, json_out)? else {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "cancelled": true
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!("undo cancelled");
            }
            return Ok(());
        };
        steps = chosen_steps;
        chosen_target_op_id = chosen_steps
            .checked_sub(1)
            .and_then(|idx| target_op_ids.get(idx).cloned());
    }

    if preview {
        let Some((_repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
            return emit_kinetic_disabled_notice("undo", json_out);
        };
        let p = kstore
            .journal()
            .preview_undo_strict(steps)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&p).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Undo preview ({steps} step(s)): target op {} ({})",
                &p.target_op_id[..12.min(p.target_op_id.len())],
                p.target_description
            );
            println!("  refs changed:   {}", p.refs_changed.len());
            println!("  heads added:    {}", p.heads_added.len());
            println!("  heads removed:  {}", p.heads_removed.len());
            for (rname, _, _) in &p.refs_changed {
                println!("    ~ ref {rname}");
            }
            for h in &p.heads_added {
                println!("    + head {}", &h[..8.min(h.len())]);
            }
            for h in &p.heads_removed {
                println!("    - head {}", &h[..8.min(h.len())]);
            }
        }
        return Ok(());
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let actor = default_actor();
    let res = undo_steps_in_repo(
        &mut repo,
        &kstore,
        steps,
        chosen_target_op_id,
        include_external,
        &actor,
        &ws_id,
    )?;

    if let Some(ref lanes) = res.restored_lanes {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "steps": steps,
                    "op_id": res.op_id,
                    "target_op_id": res.target_op_id,
                    "restored_lanes": lanes,
                    "undone": res.undone,
                    "notes": res.notes,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Undid {steps} lane operation(s) -> op {} (restored lanes: {})",
                &res.op_id[..12.min(res.op_id.len())],
                lanes.join(", ")
            );
            print_undone(&res.undone_ops, &res.notes);
        }
        return Ok(());
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "steps": steps,
                "op_id": res.op_id,
                "target_op_id": res.target_op_id,
                "working_copy_oid": res.working_copy_oid,
                "undone": res.undone,
                "notes": res.notes,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Undid {steps} operation(s) -> op {}",
            &res.op_id[..12.min(res.op_id.len())]
        );
        print_undone(&res.undone_ops, &res.notes);
    }
    Ok(())
}

/// The operations an undo to `target_op_id` reverses, newest first.
fn undone_operations(
    kstore: &KineticStore,
    tip: Option<&String>,
    target_op_id: &str,
) -> Vec<arks_kinetic::Operation> {
    let mut out = Vec::new();
    let mut cur = tip.cloned();
    while let Some(id) = cur.take() {
        if id == target_op_id || out.len() >= 4096 {
            break;
        }
        let Ok(op) = kstore.journal().load_op(&id) else {
            break;
        };
        cur = op.parent_ops.first().cloned();
        out.push(op);
    }
    out
}

/// `arks lane auto-attribute`: ownership bookkeeping recorded by lane commands that read.
fn is_lane_bookkeeping(op: &arks_kinetic::Operation) -> bool {
    op.command.len() == 3
        && op.command[0] == "arks"
        && op.command[1] == "lane"
        && op.command[2] == "auto-attribute"
}

fn is_external_import(op: &arks_kinetic::Operation) -> bool {
    op.command.len() == 2 && op.command[0] == "git" && op.command[1] == "external-import"
}

/// Refuse when the undo would reverse changes made with Git outside arks (#976).
fn refuse_external_import(undone: &[arks_kinetic::Operation]) -> CliResult<()> {
    let Some(op) = undone.iter().find(|op| is_external_import(op)) else {
        return Ok(());
    };
    Err(CliError::Msg(format!(
        "refusing to undo op {} ({}): it records changes made with Git outside arks, such as a commit, and undoing it moves those refs back and takes the files out of the working tree\n\
         hint: `arks undo --preview` shows the refs that would move; pass `--include-external` to undo it as well (the commits stay in the reflog)\n\
         hint: `arks undo` goes back in order, so an arks operation recorded before this one is reached only by undoing this one too",
        &op.op_id[..12.min(op.op_id.len())],
        op.description
    )))
}

/// Notes for undone `ws spawn` / `ws remove` operations: undo restores the journal view
/// and leaves the workspace directory and its registration as they are (#977).
fn workspace_notes(repo: &Repository, undone: &[arks_kinetic::Operation]) -> Vec<String> {
    let mut notes = Vec::new();
    for op in undone {
        let [arks, ws, verb, id] = op.command.as_slice() else {
            continue;
        };
        if arks != "arks" || ws != "ws" {
            continue;
        }
        let exists = arks_kinetic::load_workspace_record(repo.common_dir(), id).is_ok();
        match (verb.as_str(), exists) {
            ("spawn", true) => notes.push(format!(
                "workspace `{id}` was not removed: undo does not delete workspace directories; remove it with `arks ws remove {id}`"
            )),
            ("remove", false) => notes.push(format!(
                "workspace `{id}` was not created again: undo does not restore workspace directories; create it with `arks ws spawn {id}`"
            )),
            _ => {}
        }
    }
    notes
}

fn print_undone(undone: &[arks_kinetic::Operation], notes: &[String]) {
    for op in undone {
        println!(
            "  undone: {} {}",
            &op.op_id[..12.min(op.op_id.len())],
            op.description
        );
    }
    for note in notes {
        println!("note: {note}");
    }
}

pub fn cmd_redo(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks redo [--json]\n\n\
             Redo the most recent undo operation in the K-Journal (also `arks kinetic redo`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("redo")?;

    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks redo`"
                )));
            }
        }
    }
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let (heads, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &cur_view);
    let log = kstore
        .journal()
        .op_log(MAX_REDO_BOOKKEEPING_OPS + 1)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if log.is_empty() {
        return Err(CliError::Msg("nothing to redo".into()));
    }
    // Lane bookkeeping that a read command such as `arks lane status` records
    // after the undo does not end the redo window (#991).
    let bookkeeping = log.iter().take_while(|op| is_lane_bookkeeping(op)).count();
    let is_undo = |op: &arks_kinetic::Operation| {
        op.description.starts_with("undo") || op.command.iter().any(|a| a == "undo")
    };
    if !log.get(bookkeeping).is_some_and(is_undo) {
        return Err(CliError::Msg(
            "latest operation is not an `undo`; use `arks op restore <op>` instead".into(),
        ));
    }
    let p = kstore
        .journal()
        .preview_undo(bookkeeping + 1)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let (_, mut restored_view) = kstore
        .journal()
        .load_at_op(&p.target_op_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(
        &mut repo,
        &kstore,
        &restored_view,
        Some(p.target_op_id.as_str()),
        prev_wc.as_ref(),
        "redo",
    )?;
    colocated::record_colocated_head_in_view(&repo, &mut restored_view);
    sync_unmanaged_refs_in_view(&repo, &mut restored_view)?;
    // Lane manifests and `refs/arks/lanes/*` follow the journal as they do on undo (#990).
    let (pre_lanes, post_lanes, _) =
        arks_kinetic::restore_lanes_and_refs_at_op(&mut repo, &kstore, &p.target_op_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let op = kstore
        .journal()
        .commit_op(
            heads,
            &restored_view,
            default_actor(),
            &ws_id,
            vec!["arks".into(), "redo".into()],
            format!(
                "redo -> {}",
                &p.target_op_id[..12.min(p.target_op_id.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = arks_kinetic::save_lane_op_snapshot(
        repo.common_dir(),
        &arks_kinetic::LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    );
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "op_id": op.op_id,
                "working_copy_oid": colocated::current_wc_oid_for_repo(&repo, &restored_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Redid operation -> op {}",
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

pub fn cmd_op(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{OP_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{OP_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "log" => cmd_op_log(rest),
        "restore" => cmd_op_restore(rest),
        "revert" => cmd_op_revert(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks op` subcommand `{other}` (expected log|restore|revert)"
        ))),
    }
}

fn cmd_op_log(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op log [-n|--limit <N>] [--json]");
        return Ok(());
    }
    let mut limit: usize = 30;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--limit" if i + 1 < args.len() => {
                limit = args[i + 1]
                    .parse()
                    .map_err(|_| CliError::Usage("invalid -n limit".into()))?;
                i += 2;
            }
            "-n" | "--limit" => {
                return Err(CliError::Usage(format!(
                    "option `{}` requires a limit value",
                    args[i]
                )));
            }
            s if s.starts_with("--limit=") => {
                limit = s["--limit=".len()..]
                    .parse()
                    .map_err(|_| CliError::Usage("invalid --limit".into()))?;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks op log`"
                )));
            }
        }
    }
    let Some((_repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("op log", json_out);
    };
    let ops = kstore
        .journal()
        .op_log(limit)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&ops).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }
    if ops.is_empty() {
        println!("(no operations recorded yet)");
        return Ok(());
    }
    for (idx, op) in ops.iter().enumerate() {
        let marker = if idx == 0 { "@" } else { "○" };
        println!(
            "{marker} {} [{}@{}] {}",
            &op.op_id[..12.min(op.op_id.len())],
            op.actor,
            op.workspace_id,
            op.description
        );
    }
    Ok(())
}

fn cmd_op_restore(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op restore <op-id-prefix> [--json]");
        return Ok(());
    }
    colocated::preflight_mutation("op restore")?;

    let mut json_out = false;
    let mut target_opt: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            s if !s.starts_with('-') && target_opt.is_none() => {
                target_opt = Some(s.to_string());
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks op restore`"
                )));
            }
        }
    }
    let Some(target) = target_opt.as_deref() else {
        return Err(CliError::Usage(
            "usage: arks op restore <op-id-prefix> [--json]".into(),
        ));
    };
    // `HEAD`, the index and the files are compared before they are written.
    let _lock = colocated::hold_work_tree("op restore")?;
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let (heads, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &cur_view);

    let (target_op, mut restored_view) = kstore
        .journal()
        .load_at_op(target)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(
        &mut repo,
        &kstore,
        &restored_view,
        Some(target_op.op_id.as_str()),
        prev_wc.as_ref(),
        "op restore",
    )?;
    colocated::record_colocated_head_in_view(&repo, &mut restored_view);
    sync_unmanaged_refs_in_view(&repo, &mut restored_view)?;
    let (pre_lanes, post_lanes, restored_lanes) =
        arks_kinetic::restore_lanes_and_refs_at_op(&mut repo, &kstore, &target_op.op_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let surviving_lanes: BTreeSet<String> = post_lanes.keys().cloned().collect();
    let pruned_leases = arks_lease::IntentLeaseStore::open(repo.common_dir())
        .ok()
        .and_then(|mut istore| {
            istore
                .prune_to_op_state(&surviving_lanes, restored_view.lease_epoch)
                .ok()
        })
        .unwrap_or(0);
    let op = kstore
        .journal()
        .commit_op(
            heads,
            &restored_view,
            default_actor(),
            &ws_id,
            vec![
                "arks".into(),
                "op".into(),
                "restore".into(),
                target_op.op_id.clone(),
            ],
            format!(
                "restore op {}",
                &target_op.op_id[..12.min(target_op.op_id.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = arks_kinetic::save_lane_op_snapshot(
        repo.common_dir(),
        &arks_kinetic::LaneOpSnapshot {
            op_id: op.op_id.clone(),
            pre_lanes,
            post_lanes,
            pre_wt_tree_oid: None,
            post_wt_tree_oid: None,
            pre_index_tree_oid: None,
            post_index_tree_oid: None,
        },
    );
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "restored_target": target,
                "op_id": op.op_id,
                "restored_lanes": restored_lanes,
                "pruned_leases": pruned_leases,
                "working_copy_oid": colocated::current_wc_oid_for_repo(&repo, &restored_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Restored repository to op {} -> new op {}",
            target,
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

fn cmd_op_revert(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op revert <op-id-prefix> [--json]");
        return Ok(());
    }
    colocated::preflight_mutation("op revert")?;

    let mut json_out = false;
    let mut target_opt: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            s if !s.starts_with('-') && target_opt.is_none() => {
                target_opt = Some(s.to_string());
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks op revert`"
                )));
            }
        }
    }
    let Some(target) = target_opt.as_deref() else {
        return Err(CliError::Usage(
            "usage: arks op revert <op-id-prefix> [--json]".into(),
        ));
    };
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let (heads, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &cur_view);

    let (target_op, target_view) = kstore
        .journal()
        .load_at_op(target)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let parent_view = match target_op.parent_ops.first() {
        Some(pid) => {
            kstore
                .journal()
                .load_at_op(pid)
                .map_err(|e| CliError::Msg(e.to_string()))?
                .1
        }
        None => arks_kinetic::RepoView::default(),
    };
    let mut reverted_view =
        arks_kinetic::RepoView::merge_three_way(&target_view, &cur_view, &parent_view);
    sync_git_refs_and_worktree(
        &mut repo,
        &kstore,
        &reverted_view,
        None,
        prev_wc.as_ref(),
        "op revert",
    )?;
    colocated::record_colocated_head_in_view(&repo, &mut reverted_view);
    sync_unmanaged_refs_in_view(&repo, &mut reverted_view)?;
    let op = kstore
        .journal()
        .commit_op(
            heads,
            &reverted_view,
            default_actor(),
            &ws_id,
            vec![
                "arks".into(),
                "op".into(),
                "revert".into(),
                target_op.op_id.clone(),
            ],
            format!(
                "revert op {}",
                &target_op.op_id[..12.min(target_op.op_id.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "reverted_target": target,
                "op_id": op.op_id,
                "working_copy_oid": colocated::current_wc_oid_for_repo(&repo, &reverted_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Reverted op {} -> new op {}",
            target,
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

fn verify_view_objects_exist(
    repo: &arks_repo::Repository,
    target_view: &arks_kinetic::RepoView,
) -> CliResult<()> {
    for (ref_name, state) in &target_view.refs {
        if !(ref_name.starts_with("refs/heads/") || ref_name.starts_with("refs/tags/")) {
            continue;
        }
        if let arks_kinetic::RefState::Resolved(hex) = state {
            let oid = Oid::from_hex(hex).map_err(|e| {
                CliError::Msg(format!(
                    "cannot restore ref `{ref_name}`: invalid OID `{hex}` ({e})"
                ))
            })?;
            if repo.get_object(&oid).is_err() {
                return Err(CliError::Msg(format!(
                    "cannot restore ref `{ref_name}`: object `{hex}` is missing from the Git object store (it may have been garbage-collected)"
                )));
            }
        }
    }
    if let Some(ref h_hex) = target_view.head_oid {
        let oid = Oid::from_hex(h_hex).map_err(|e| {
            CliError::Msg(format!("cannot restore HEAD: invalid OID `{h_hex}` ({e})"))
        })?;
        if repo.get_object(&oid).is_err() {
            return Err(CliError::Msg(format!(
                "cannot restore HEAD: object `{h_hex}` is missing from the Git object store (it may have been garbage-collected)"
            )));
        }
    }
    if let Some(wc_oid) = colocated::current_wc_oid_for_repo(repo, target_view)
        && repo.get_object(&wc_oid).is_err()
    {
        return Err(CliError::Msg(format!(
            "cannot restore working copy `@`: object `{}` is missing from the Git object store (it may have been garbage-collected)",
            wc_oid.to_hex()
        )));
    }
    Ok(())
}

/// Move refs, `HEAD`, the index and the working tree to `target_view`.
///
/// The working tree receives only the difference between what it projects now
/// and what it projects at the target (`HEAD` plus applied lanes on each
/// side), so uncommitted edits elsewhere, applied lane content and untracked
/// files stay. The user's staged entries are carried over. A path in that
/// difference whose content on disk matches neither side stops the restore
/// before anything is changed (#975, #991).
fn sync_git_refs_and_worktree(
    repo: &mut arks_repo::Repository,
    kstore: &KineticStore,
    target_view: &arks_kinetic::RepoView,
    target_lanes_op: Option<&str>,
    prev_wc: Option<&Oid>,
    verb: &str,
) -> CliResult<()> {
    verify_view_objects_exist(repo, target_view)?;

    let target_wc = colocated::current_wc_oid_for_repo(repo, target_view).or_else(|| {
        target_view
            .head_oid
            .as_deref()
            .and_then(|h| Oid::from_hex(h).ok())
    });
    let projection = arks_kinetic::restore_projection_trees(
        repo,
        kstore,
        target_lanes_op,
        prev_wc,
        target_wc.as_ref(),
    )
    .ok();
    if let Some((cur_tree, target_tree)) = projection {
        let blocking =
            crate::cmd::kinetic::worktree_paths_blocking_tree_change(repo, cur_tree, target_tree)?;
        if !blocking.is_empty() {
            return Err(CliError::Msg(format!(
                "Your local changes to the following files would be overwritten by {verb}:\n  {}\nPlease commit your changes or stash them before you {verb}; nothing was changed.",
                blocking.join("\n  ")
            )));
        }
    }
    let staging = UserStaging::capture(repo, repo.head_oid().ok().as_ref())?;

    for (ref_name, state) in &target_view.refs {
        if !(ref_name.starts_with("refs/heads/") || ref_name.starts_with("refs/tags/")) {
            continue;
        }
        if let arks_kinetic::RefState::Resolved(hex) = state {
            let oid = Oid::from_hex(hex)?;
            colocated::cas_update_ref(repo, ref_name, &oid)?;
        }
    }

    // Delete local branches and tags created after the restored operation.
    let live_refs = repo.refs().list_refs("refs/")?;
    for (live_name, _) in live_refs {
        if !(live_name.starts_with("refs/heads/") || live_name.starts_with("refs/tags/")) {
            continue;
        }
        if !target_view.refs.contains_key(&live_name) {
            crate::cmd::delete_ref::delete_ref_any(repo, &live_name)?;
        }
    }

    let new_wc = colocated::current_wc_oid_for_repo(repo, target_view);

    // Restore HEAD (symbolic if it agrees with working copy, else detached).
    if let Some(ref head_ref) = target_view.head_ref {
        let branch_oid = repo.refs().resolve(head_ref).ok();
        if branch_oid.is_some() && (new_wc.is_none() || branch_oid == new_wc) {
            colocated::cas_set_symbolic_ref(repo, "HEAD", head_ref)?;
        } else if let Some(wc) = new_wc {
            colocated::cas_update_ref(repo, "HEAD", &wc)?;
        } else if let Some(ref h_hex) = target_view.head_oid {
            let h_oid = Oid::from_hex(h_hex)?;
            colocated::cas_update_ref(repo, "HEAD", &h_oid)?;
        }
    } else if let Some(wc) = new_wc {
        colocated::cas_update_ref(repo, "HEAD", &wc)?;
    } else if let Some(ref h_hex) = target_view.head_oid {
        let h_oid = Oid::from_hex(h_hex)?;
        colocated::cas_update_ref(repo, "HEAD", &h_oid)?;
    }

    let mat_oid = new_wc.or_else(|| repo.head_oid().ok());
    if let Some(oid) = mat_oid {
        match projection {
            Some((cur_tree, target_tree)) => {
                crate::cmd::kinetic::materialize_tree_difference(repo, cur_tree, target_tree)?;
            }
            None => materialize_commit_to_worktree(repo, &oid, prev_wc)?,
        }
        colocated::sync_index_to_tree(repo, &oid)?;
        for path in staging.restore(repo, &oid)? {
            eprintln!(
                "warning: `{path}` was staged before the {verb} and the {verb} also changed it; the staged entry was kept, review it before committing"
            );
        }
    }
    Ok(())
}

/// Synchronize refs not rewritten by `sync_git_refs_and_worktree` (such as `refs/remotes/*`)
/// with the live Git ref store so the next command's `reconcile_external_git` does not append
/// a spurious reconcile op immediately after `undo`/`redo`/`op restore`/`op revert`.
fn sync_unmanaged_refs_in_view(
    repo: &arks_repo::Repository,
    view: &mut arks_kinetic::RepoView,
) -> CliResult<()> {
    view.refs
        .retain(|k, _| k.starts_with("refs/heads/") || k.starts_with("refs/tags/"));
    for (name, oid) in repo.refs().list_refs("refs/")? {
        if name.starts_with("refs/heads/")
            || name.starts_with("refs/tags/")
            || name.starts_with("refs/arks/")
            || name.starts_with("refs/notes/arks/")
            || name == "refs/stash"
        {
            continue;
        }
        view.refs
            .insert(name, arks_kinetic::RefState::resolved(oid.to_hex()));
    }
    Ok(())
}
