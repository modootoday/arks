//! The state of a rebase on disk: the todo list, what is done, the running
//! step and the recorded stop.

use super::{Kind, current_head, kind_name};
use crate::cmd::shared::is_ancestor;
use crate::error::CliResult;
use crate::util::open_repo;
use arks_object::Commit;
use arks_oid::Oid;
use std::fs;
use std::path::Path;

pub(super) fn read_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .map(|t| {
            t.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// Replace a state file in one step, so that a killed process leaves the old
/// or the new content, never a part of it.
pub(super) fn write_state(dir: &Path, name: &str, text: &str) -> CliResult<()> {
    let tmp = dir.join(format!("{name}.new"));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

pub(super) fn write_todo<S: AsRef<str>>(dir: &Path, lines: &[S]) -> CliResult<()> {
    let text: String = lines.iter().map(|l| format!("{}\n", l.as_ref())).collect();
    write_state(dir, "git-rebase-todo", &text)
}

pub(super) fn append_done(dir: &Path, line: &str) -> CliResult<()> {
    let mut done = fs::read_to_string(dir.join("done")).unwrap_or_default();
    done.push_str(line);
    done.push('\n');
    write_state(dir, "done", &done)
}

/// The commit a todo line names, for the commands that take one.
pub(super) fn line_commit(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    let verb = words.next()?;
    if !matches!(
        verb,
        "pick" | "p" | "reword" | "r" | "edit" | "e" | "squash" | "s" | "fixup" | "f"
    ) {
        return None;
    }
    words.find(|w| !matches!(*w, "-C" | "-c"))
}

/// Move `line` from the todo list to `done`, as git does before a step runs.
/// `running` names a step whose loss would lose a commit or a ref, with the
/// number of lines after it: a process that dies before the step ends leaves
/// the file, and [`interrupted`] puts the line back.
pub(super) fn begin_step(dir: &Path, line: &str, rest: &[String]) -> CliResult<()> {
    if line_commit(line).is_some() || line.starts_with('u') {
        write_state(dir, "running", &format!("{} {line}\n", rest.len()))?;
    }
    append_done(dir, line)?;
    write_todo(dir, rest)
}

pub(super) fn end_step(dir: &Path) {
    let _ = fs::remove_file(dir.join("running"));
}

/// Note the commit the running step is about to put HEAD on.
pub(super) fn step_commits(dir: &Path, new: &Oid) -> CliResult<()> {
    match fs::read_to_string(dir.join("running")) {
        Ok(step) => {
            let line = step.lines().next().unwrap_or_default();
            write_state(dir, "running", &format!("{line}\n{}\n", new.to_hex()))
        }
        Err(_) => Ok(()),
    }
}

/// The step a killed process left unfinished.
pub(super) struct RunningStep {
    /// Number of todo lines after it.
    pub after: usize,
    pub line: String,
    /// The commit it was about to put HEAD on.
    pub commit: Option<Oid>,
}

pub(super) fn running_step(dir: &Path) -> Option<RunningStep> {
    let text = fs::read_to_string(dir.join("running")).ok()?;
    let mut lines = text.lines();
    let (after, line) = lines.next()?.split_once(' ')?;
    Some(RunningStep {
        after: after.parse().ok()?,
        line: line.to_string(),
        commit: lines.next().and_then(|h| Oid::from_hex(h).ok()),
    })
}

/// Is the running step still (or again) the first line of the todo list?
pub(super) fn is_listed(todo: &[String], step: &RunningStep) -> bool {
    todo.len() == step.after + 1 && todo.first() == Some(&step.line)
}

/// Put the step of a killed process back at the front of the todo list, unless
/// it stopped for the user or HEAD has the commit it made. A step that left
/// HEAD alone (its result was empty) runs again with the same outcome. Returns
/// the line put back; it stays recorded until [`end_step`].
pub(super) fn interrupted(dir: &Path) -> CliResult<Option<String>> {
    let Some(step) = running_step(dir) else {
        return Ok(None);
    };
    let repo = open_repo()?;
    let committed = match (step.commit, current_head(&repo, dir)) {
        (Some(new), Some(head)) => is_ancestor(&repo, &new, &head)?,
        _ => false,
    };
    if committed || dir.join("stopped-sha").exists() {
        end_step(dir);
        return Ok(None);
    }
    let mut todo = read_lines(&dir.join("git-rebase-todo"));
    if !is_listed(&todo, &step) {
        todo.insert(0, step.line.clone());
        write_todo(dir, &todo)?;
    }
    Ok(Some(step.line))
}

/// Record that the step stopped with its result in the index: `--continue`
/// commits it. `stopped-sha` comes last, since it is what `--continue` reads.
pub(super) fn record_stopped(git_dir: &Path, dir: &Path, oid: &Oid, c: &Commit, kind: Kind) {
    let _ = fs::write(git_dir.join("REBASE_HEAD"), format!("{}\n", oid.to_hex()));
    let _ = fs::write(dir.join("message"), &c.message);
    let _ = fs::write(dir.join("kind"), kind_name(kind));
    let _ = fs::write(dir.join("stopped-sha"), format!("{}\n", oid.to_hex()));
}

pub(super) fn read_oid(path: &Path) -> Option<Oid> {
    Oid::from_hex(fs::read_to_string(path).ok()?.trim()).ok()
}

pub(super) fn forget_stop(dir: &Path) {
    for f in ["stopped-sha", "amend", "squash-stopped"] {
        let _ = fs::remove_file(dir.join(f));
    }
    end_step(dir);
}
