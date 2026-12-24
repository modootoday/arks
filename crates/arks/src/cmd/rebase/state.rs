//! The state of a rebase on disk: the todo list, what is done, and the recorded
//! stop.

use super::{Kind, kind_name};
use crate::error::CliResult;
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

/// Move `line` from the todo list to `done`, as git does before a step runs. A process
/// that is killed in the step leaves it there: it is not run again.
pub(super) fn begin_step(dir: &Path, line: &str, rest: &[String]) -> CliResult<()> {
    append_done(dir, line)?;
    write_todo(dir, rest)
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
}

/// Stash the local edits. When that is refused, the state in `dir` goes: no rebase is in
/// progress then.
pub(super) fn set_edits_aside(dir: &Path) -> CliResult<bool> {
    crate::cmd::stash::autostash_push().inspect_err(|_| {
        let _ = fs::remove_dir_all(dir);
    })
}
