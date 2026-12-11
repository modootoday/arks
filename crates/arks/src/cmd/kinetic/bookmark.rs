//! `arks bookmark`: First-class Kinetic bookmarks (`v2.0`).
//!
//! Subcommands: `create`, `move`, `rename`, `delete`, `track`, `untrack`, `list`
//! (all supporting `--json`, also reachable via `arks kinetic bookmark <subcommand>`).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.1–§3.2.

use crate::cmd::kinetic::{
    colocated, default_actor, load_view_and_dag, open_kinetic_and_sync, resolve_single_rev,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_kinetic::{
    RefState, create_bookmark, delete_bookmark, list_bookmarks_readonly, list_lanes, move_bookmark,
    rename_bookmark, save_lane, track_bookmark, untrack_bookmark, validate_bookmark_name,
};
use arks_oid::Oid;

const BOOKMARK_HELP: &str = "\
Usage: arks bookmark <subcommand> [options]

Manage ChangeUid-tracked Kinetic bookmarks bidirectionally synced with `refs/heads/<name>`
(also `arks kinetic bookmark`).

Subcommands:
  create  <name> [-r <rev>] [--json]
  move    <name> [--to <rev>] [--allow-backwards] [--json]
  rename  <old> <new> [--json]
  delete  <name> [--json]
  track   <name>@<remote> [--json]
  untrack <name> [--json]
  list    [--all] [--conflicted] [--json]";

pub fn cmd_bookmark(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{BOOKMARK_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{BOOKMARK_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "create" => cmd_bookmark_create(rest),
        "move" => cmd_bookmark_move(rest),
        "rename" => cmd_bookmark_rename(rest),
        "delete" | "rm" => cmd_bookmark_delete(rest),
        "track" => cmd_bookmark_track(rest),
        "untrack" => cmd_bookmark_untrack(rest),
        "list" | "ls" => cmd_bookmark_list(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks bookmark` subcommand `{other}` (expected create|move|rename|delete|track|untrack|list)"
        ))),
    }
}

fn validate_bm(name: &str) -> CliResult<String> {
    validate_bookmark_name(name).map_err(|e| CliError::Usage(e.to_string()))
}

fn resolve_target_commit(
    rev_expr: Option<&str>,
    repo: &arks_repo::Repository,
    kstore: &arks_kinetic::KineticStore,
) -> CliResult<Oid> {
    let (_heads, view, dag) = load_view_and_dag(repo, kstore)?;
    if let Some(expr) = rev_expr {
        resolve_single_rev(expr, repo, kstore, &dag, &view)
    } else if let Some(wc) = colocated::current_wc_oid_for_repo(repo, &view) {
        Ok(wc)
    } else {
        repo.head_oid()
            .map_err(|_| CliError::Msg("cannot resolve target commit (unborn HEAD)".into()))
    }
}

fn cmd_bookmark_create(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark create <name> [-r <rev>] [--json]");
        return Ok(());
    }
    let mut name: Option<String> = None;
    let mut rev_expr: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" | "--rev" if i + 1 < args.len() => {
                rev_expr = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--rev=") => {
                rev_expr = Some(s["--rev=".len()..].to_string());
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && name.is_none() => {
                name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks bookmark create`"
                )));
            }
        }
    }

    let name = name.ok_or_else(|| {
        CliError::Usage("usage: arks bookmark create <name> [-r <rev>] [--json]".into())
    })?;
    let valid_name = validate_bm(&name)?;
    colocated::preflight_mutation("bookmark create")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let target_oid = resolve_target_commit(rev_expr.as_deref(), &repo, &kstore)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let info = create_bookmark(&mut repo, &kstore, &valid_name, &target_oid, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let oid = info.target_oid.as_deref().unwrap_or("?");
        println!(
            "Created bookmark `{}` -> {} (change={})",
            info.name,
            &oid[..8.min(oid.len())],
            info.change_uid
                .as_deref()
                .map(|u| &u[..8.min(u.len())])
                .unwrap_or("-")
        );
    }
    Ok(())
}

pub(crate) fn find_checked_out_worktrees(
    repo: &arks_repo::Repository,
    branch_name: &str,
) -> Vec<(String, std::path::PathBuf)> {
    let target_head = format!("ref: refs/heads/{branch_name}");
    let mut hits = Vec::new();
    let common = repo.common_dir();

    let main_head = common.join("HEAD");
    if let Ok(content) = std::fs::read_to_string(&main_head)
        && content.trim() == target_head
    {
        let label = common
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| common.display().to_string());
        hits.push((label, common.to_path_buf()));
    }

    let wt_dir = common.join("worktrees");
    if let Ok(entries) = std::fs::read_dir(&wt_dir) {
        for entry in entries.flatten() {
            let wt_admin = entry.path();
            if !wt_admin.is_dir() {
                continue;
            }
            if let Ok(head_raw) = std::fs::read_to_string(wt_admin.join("HEAD"))
                && head_raw.trim() == target_head
            {
                let label = std::fs::read_to_string(wt_admin.join("gitdir"))
                    .ok()
                    .and_then(|s| {
                        let p = std::path::PathBuf::from(s.trim());
                        p.parent().map(|d| d.display().to_string())
                    })
                    .unwrap_or_else(|| wt_admin.display().to_string());
                hits.push((label, wt_admin));
            }
        }
    }
    hits
}

fn cmd_bookmark_move(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark move <name> [--to <rev>] [--allow-backwards] [--json]");
        return Ok(());
    }
    let mut name: Option<String> = None;
    let mut to_rev: Option<String> = None;
    let mut allow_backwards = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--to" | "-r" | "--rev" if i + 1 < args.len() => {
                to_rev = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--to=") => {
                to_rev = Some(s["--to=".len()..].to_string());
                i += 1;
            }
            "--allow-backwards" | "-B" => {
                allow_backwards = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && name.is_none() => {
                name = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks bookmark move`"
                )));
            }
        }
    }

    let name = name.ok_or_else(|| {
        CliError::Usage(
            "usage: arks bookmark move <name> [--to <rev>] [--allow-backwards] [--json]".into(),
        )
    })?;
    let valid_name = validate_bm(&name)?;
    colocated::preflight_mutation("bookmark move")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let checked = find_checked_out_worktrees(&repo, &valid_name);
    if let Some((where_str, _)) = checked
        .iter()
        .find(|(_, git_dir)| *git_dir != repo.git_dir())
    {
        return Err(CliError::Msg(format!(
            "cannot move bookmark `{valid_name}` checked out in another worktree at `{where_str}`"
        )));
    }
    let target_oid = resolve_target_commit(to_rev.as_deref(), &repo, &kstore)?;
    // Moving the branch this worktree has checked out would leave its index and
    // files behind the ref: the difference then shows up as staged changes and
    // the next commit reverts it. Stock `git branch -f` refuses the same (#996).
    let checked_out_here = checked
        .iter()
        .any(|(_, git_dir)| *git_dir == repo.git_dir());
    let current = repo
        .refs()
        .resolve(&format!("refs/heads/{valid_name}"))
        .ok();
    if checked_out_here && current.is_some_and(|cur| cur != target_oid) {
        return Err(CliError::Msg(format!(
            "cannot move bookmark `{valid_name}`: it is checked out in this worktree, and moving it would leave the index and files behind; use `arks reset --hard {target}` (or `--soft` / `--mixed`) to move the checked-out branch, or check out another branch first",
            target = &target_oid.to_hex()[..12]
        )));
    }
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let info = move_bookmark(
        &mut repo,
        &kstore,
        &valid_name,
        &target_oid,
        allow_backwards,
        &actor,
        &ws_id,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let oid = info.target_oid.as_deref().unwrap_or("?");
        println!(
            "Moved bookmark `{}` -> {}",
            info.name,
            &oid[..8.min(oid.len())]
        );
    }
    Ok(())
}

fn cmd_bookmark_rename(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark rename <old> <new> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    if pos.len() != 2 {
        return Err(CliError::Usage(
            "usage: arks bookmark rename <old> <new> [--json]".into(),
        ));
    }
    let old_valid = validate_bm(pos[0])?;
    let new_valid = validate_bm(pos[1])?;
    colocated::preflight_mutation("bookmark rename")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let checked = find_checked_out_worktrees(&repo, &old_valid);
    if let Some((where_str, _)) = checked
        .iter()
        .find(|(_, git_dir)| *git_dir != repo.git_dir())
    {
        return Err(CliError::Msg(format!(
            "cannot rename bookmark `{old_valid}` checked out in another worktree at `{where_str}`"
        )));
    }
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let info = rename_bookmark(&mut repo, &kstore, &old_valid, &new_valid, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    // Keep virtual lane bookmark back-references synchronized.
    if let Ok(lanes) = list_lanes(repo.common_dir()) {
        for mut lane in lanes {
            if lane.bookmark.as_deref() == Some(old_valid.as_str()) {
                lane.bookmark = Some(new_valid.clone());
                let _ = save_lane(repo.common_dir(), &lane);
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Renamed bookmark `{old_valid}` -> `{new_valid}`");
    }
    Ok(())
}

fn cmd_bookmark_delete(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark delete <name> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    if pos.len() != 1 {
        return Err(CliError::Usage(
            "usage: arks bookmark delete <name> [--json]".into(),
        ));
    }
    let valid_name = validate_bm(pos[0])?;
    colocated::preflight_mutation("bookmark delete")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let checked = find_checked_out_worktrees(&repo, &valid_name);
    if let Some((where_str, _)) = checked.first() {
        return Err(CliError::Msg(format!(
            "cannot delete bookmark `{valid_name}` checked out at `{where_str}`"
        )));
    }
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    delete_bookmark(&mut repo, &kstore, &valid_name, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if let Ok(lanes) = list_lanes(repo.common_dir()) {
        for mut lane in lanes {
            if lane.bookmark.as_deref() == Some(valid_name.as_str()) {
                lane.bookmark = None;
                let _ = save_lane(repo.common_dir(), &lane);
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "deleted": valid_name,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Deleted bookmark `{valid_name}`");
    }
    Ok(())
}

fn cmd_bookmark_track(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark track <name>@<remote> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let (name, remote) = match pos.as_slice() {
        [spec] => spec.split_once('@').ok_or_else(|| {
            CliError::Usage("usage: arks bookmark track <name>@<remote> [--json]".into())
        })?,
        [n, r] => (*n, *r),
        _ => {
            return Err(CliError::Usage(
                "usage: arks bookmark track <name>@<remote> [--json]".into(),
            ));
        }
    };
    let valid_name = validate_bm(name)?;
    colocated::preflight_mutation("bookmark track")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let info = track_bookmark(&mut repo, &kstore, &valid_name, remote, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Bookmark `{valid_name}` now tracks `{remote}`");
    }
    Ok(())
}

fn cmd_bookmark_untrack(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark untrack <name> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    if pos.len() != 1 {
        return Err(CliError::Usage(
            "usage: arks bookmark untrack <name> [--json]".into(),
        ));
    }
    let raw_name = pos[0].split_once('@').map(|(n, _)| n).unwrap_or(pos[0]);
    let valid_name = validate_bm(raw_name)?;
    colocated::preflight_mutation("bookmark untrack")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let actor = default_actor();
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let info = untrack_bookmark(&mut repo, &kstore, &valid_name, &actor, &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Untracked bookmark `{valid_name}`");
    }
    Ok(())
}

fn cmd_bookmark_list(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks bookmark list [--all] [--conflicted] [--json]");
        return Ok(());
    }
    let mut conflicted_only = false;
    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--all" => {}
            "--conflicted" => conflicted_only = true,
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks bookmark list`"
                )));
            }
        }
    }

    let repo = open_repo()?;
    let mut items = list_bookmarks_readonly(&repo).map_err(|e| CliError::Msg(e.to_string()))?;
    if conflicted_only {
        items.retain(|b| matches!(b.state, RefState::Conflicted(_)));
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if items.is_empty() {
        println!("No bookmarks found.");
    } else {
        for b in &items {
            let target = match &b.state {
                RefState::Resolved(oid) => oid[..8.min(oid.len())].to_string(),
                RefState::Conflicted(targets) => {
                    let short: Vec<String> = targets
                        .iter()
                        .map(|t| t[..8.min(t.len())].to_string())
                        .collect();
                    format!("conflicted({})", short.join(","))
                }
            };
            let track = b
                .tracking
                .as_ref()
                .map(|t| format!(" @{remote}", remote = t.remote))
                .unwrap_or_default();
            let uid = b
                .change_uid
                .as_deref()
                .map(|u| format!(" k-{}", &u[..8.min(u.len())]))
                .unwrap_or_default();
            println!("{}{track}: {target}{uid}", b.name);
        }
    }
    Ok(())
}
