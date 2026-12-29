//! Changes of the user that a rebase must not write over.

use super::state::line_commit;
use crate::cmd::in_the_way::InTheWay;
use crate::cmd::marked::{Refusal, left_outside};
use crate::cmd::merge_engine::{edited, untracked_in_the_way};
use crate::cmd::merge_reset::make_room;
use crate::cmd::replay_room::Room;
use crate::cmd::shared::resolve_rev;
use crate::cmd::status_report::{Untracked, collect};
use crate::cmd::working_tree::{hard_reset_tree, may_reset_hard};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// The way back of `--abort` and `--skip` to the files of `target`, all of it under the lock of
/// the index. `fatal` is the last line that git says when it does not go through.
pub(super) fn go_back(repo: &Repository, work: &Path, target: &Oid, fatal: &str) -> CliResult<()> {
    let _lock = super::lock::hold_to_go_back(repo, fatal)?;
    refuse_or_make_room(repo, work, target, fatal)?;
    hard_reset_tree(repo, work, target, Refusal::All(fatal))
}

/// `--abort` and `--skip` give up edits to tracked files, but no untracked file
/// at a path that `target` has, or in a directory in the place of one. All that the reset is
/// refused for is looked at before the first file is removed. A file that stands for a tracked
/// directory is such an edit; it is removed, as is what is ignored.
fn refuse_or_make_room(repo: &Repository, work: &Path, target: &Oid, fatal: &str) -> CliResult<()> {
    let files = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    let tracked: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    let submodule = 0o160000;
    let is_dir = |path: &str| fs::symlink_metadata(work.join(path)).is_ok_and(|m| m.is_dir());
    // The reset leaves alone what stands there.
    let outside = left_outside(repo, work, &index.entries, &files)?;
    let mut paths: Vec<&str> = files.keys().map(String::as_str).collect();
    paths.retain(|path| !outside.contains_key(*path));
    paths.sort_unstable();
    let new = paths.iter().filter(|p| !tracked.contains(*p)).copied();
    let files_there = untracked_in_the_way(repo, work, new)?;
    let mut in_the_way = InTheWay {
        files: files_there.into_iter().map(str::to_owned).collect(),
        ..InTheWay::default()
    };
    let mut room = Room::new(work, |path: &str| tracked.contains(path));
    let dirs = paths.iter().filter(|p| files[**p].mode != submodule);
    let dirs: Vec<&str> = dirs.filter(|p| is_dir(p)).copied().collect();
    for dir in &dirs {
        if room.untracked_in_the_way(dir, false).is_some() {
            in_the_way.dirs.insert((*dir).to_owned());
        }
    }
    if !in_the_way.is_empty() {
        let text = in_the_way.text(&[], "reset", "reset");
        return Err(CliError::Exit(
            128,
            format!("error: {text}\nfatal: {fatal}"),
        ));
    }
    may_reset_hard(repo, work, target, Refusal::All(fatal))?;
    for path in paths {
        make_room(work, path)?;
    }
    for dir in dirs {
        room.make(dir, false);
    }
    Ok(())
}

pub(super) const UNSTAGED: &str =
    "You must edit all merge conflicts and then\nmark them as resolved using git add";

/// Unstaged changes to tracked files (an unmerged path counts), and staged ones.
pub(super) fn local_changes(repo: &Repository) -> CliResult<(bool, bool)> {
    let d = collect(repo, Untracked::No)?;
    let mut unstaged = !d.unmerged.is_empty();
    if !unstaged && !d.unstaged.is_empty() {
        let index = read_index(repo)?;
        let work = work_tree(repo)?;
        for (path, code) in &d.unstaged {
            let entry = index.entries.iter().find(|e| &e.path == path);
            // What is in the place of a submodule is no change here (measured, git 2.43.0 and
            // 2.56.1).
            if entry.is_some_and(|e| e.mode == 0o160_000) {
                continue;
            }
            // `status` compares without the clean filter.
            if *code != 'M' || entry.is_none_or(|e| edited(repo, &work, e).unwrap_or(true)) {
                unstaged = true;
                break;
            }
        }
    }
    Ok((unstaged, !d.staged.is_empty()))
}

/// How git goes on after an `exec` line. `left` is its refusal over changes to
/// tracked files, if the command left some.
pub(super) fn after_exec(command: &str, ok: bool, left: Option<&str>) -> CliResult<()> {
    let text = match (ok, left) {
        (true, None) => return Ok(()),
        (false, None) => format!(
            "warning: execution failed: {command}\nYou can fix the problem, and then run\n\n  git rebase --continue\n"
        ),
        (ok, Some(left)) => {
            let left = left
                .strip_suffix("\nerror: Please commit or stash them.")
                .unwrap_or(left);
            let said = if ok {
                format!(
                    "warning: execution succeeded: {command}\nbut left changes to the index and/or the working tree.\nCommit or stash your changes, and then run"
                )
            } else {
                format!(
                    "warning: execution failed: {command}\nand made changes to the index and/or the working tree.\nYou can fix the problem, and then run"
                )
            };
            format!("{left}\n{said}\n\n  git rebase --continue\n")
        }
    };
    Err(CliError::Exit(1, text))
}

/// `e` with more lines after its text.
pub(super) fn with_line(e: CliError, line: &str) -> CliError {
    match e {
        CliError::Exit(code, text) if text.is_empty() => CliError::Exit(code, line.into()),
        CliError::Exit(code, text) => CliError::Exit(code, format!("{text}\n{line}")),
        other => CliError::Exit(1, format!("error: {other}\n{line}")),
    }
}

/// A step that went back on the todo list, with git's advice.
pub(super) fn rescheduled(e: CliError, line: &str) -> CliError {
    // git names the commit in full.
    let full = line_commit(line)
        .and_then(|rev| Some((rev, resolve_rev(&open_repo().ok()?, rev).ok()?)))
        .map(|(rev, oid)| line.replacen(rev, &oid.to_hex(), 1));
    let line = full.as_deref().unwrap_or(line);
    with_line(
        super::lock::refused_step(e),
        &format!(
            "hint: Could not execute the todo command\nhint: \nhint:     {line}\nhint: \nhint: It has been rescheduled; To edit the command before continuing, please\nhint: edit the todo list first:\nhint: \nhint:     git rebase --edit-todo\nhint:     git rebase --continue"
        ),
    )
}
