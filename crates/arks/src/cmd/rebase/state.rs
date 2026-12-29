//! The state of a rebase on disk: the todo list, what is done, and the recorded
//! stop.

use super::Kind;
use super::squash::melds;
use crate::error::CliResult;
use arks_object::Commit;
use arks_oid::Oid;
use std::fs;
use std::path::Path;

/// The first line of the list while the apply backend waits; the stopped commit is the second.
/// arks up to 1.3.16 and 2.2.5 does not know [`stopped_name`] and would go on without that
/// commit. It refuses this line, and when it is asked again it applies the commit once more.
const FOR_EARLIER: &str = "go-on-with-a-later-arks-or-git";

/// The steps in the list or in `done`.
pub(super) fn read_lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    let skipped = if text.starts_with(FOR_EARLIER) { 2 } else { 0 };
    text.lines()
        .skip(skipped)
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && *l != FOR_EARLIER)
        .map(String::from)
        .collect()
}

/// Whether arks up to 1.3.16 or 2.2.5 has tried to go on: it has taken lines from the list.
pub(super) fn is_touched_by_earlier(dir: &Path) -> bool {
    let done = fs::read_to_string(dir.join("done")).unwrap_or_default();
    done.lines().any(|line| line == FOR_EARLIER)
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

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Pick => "pick",
        Kind::Reword => "reword",
        Kind::Edit => "edit",
        Kind::Squash => "squash",
        Kind::Fixup => "fixup",
        Kind::FixupUseMsg => "fixup-C",
        Kind::FixupReword => "fixup-c",
    }
}

/// Record that the step stopped with its result in the index: `--continue`
/// commits it. The id comes last, since it is what `--continue` reads.
pub(super) fn record_stopped(git_dir: &Path, dir: &Path, oid: &Oid, c: &Commit, kind: Kind) {
    let _ = fs::write(git_dir.join("REBASE_HEAD"), format!("{}\n", oid.to_hex()));
    let _ = fs::write(dir.join("message"), &c.message);
    let _ = write_state(dir, "kind", kind_name(kind));
    if dir.ends_with("rebase-apply") {
        let mut list = vec![FOR_EARLIER.to_owned(), format!("pick {}", oid.to_hex())];
        list.extend(read_lines(&dir.join("git-rebase-todo")));
        let _ = write_todo(dir, &list);
    }
    let _ = fs::write(dir.join(stopped_name(dir)), format!("{}\n", oid.to_hex()));
}

/// Where the id of the stopped commit is. For the apply backend it is the name that git reads:
/// git does not end a rebase while a `stopped-sha` is in `rebase-apply`.
pub(super) fn stopped_name(dir: &Path) -> &'static str {
    if dir.ends_with("rebase-apply") {
        "original-commit"
    } else {
        "stopped-sha"
    }
}

pub(super) fn read_oid(path: &Path) -> Option<Oid> {
    Oid::from_hex(fs::read_to_string(path).ok()?.trim()).ok()
}

/// The commit whose step stopped, for `--continue`. When a commit was already made at an `edit`
/// or a `reword`, Git records that commit in `amend` and the step in `stopped-sha`: nothing is
/// left to commit, what is staged goes into HEAD.
pub(super) fn stopped_step(dir: &Path) -> Option<Oid> {
    let is_made = dir.join("amend").exists() && !last_done(dir).is_some_and(|l| melds(&l));
    read_oid(&dir.join(stopped_name(dir))).filter(|_| !is_made)
}

/// The step that stopped. Git writes no `kind`, but the line in `done`, and in `current-fixups`
/// the run of squashes.
pub(super) fn stopped_kind(dir: &Path) -> Kind {
    // The messages of the steps before this one are in files that only Git reads.
    if read_lines(&dir.join("current-fixups")).len() == 1 {
        let line = last_done(dir).unwrap_or_default();
        let mut words = line.split_whitespace();
        return match (words.next().unwrap_or(""), words.next()) {
            ("squash" | "s", _) => Kind::Squash,
            ("fixup" | "f", Some("-C")) => Kind::FixupUseMsg,
            ("fixup" | "f", Some("-c")) => Kind::FixupReword,
            ("fixup" | "f", _) => Kind::Fixup,
            _ => Kind::Pick,
        };
    }
    match fs::read_to_string(dir.join("kind")).ok().as_deref() {
        Some("squash") => Kind::Squash,
        Some("fixup") => Kind::Fixup,
        Some("fixup-C") => Kind::FixupUseMsg,
        Some("fixup-c") => Kind::FixupReword,
        _ => Kind::Pick,
    }
}

fn last_done(dir: &Path) -> Option<String> {
    read_lines(&dir.join("done")).pop()
}

pub(super) fn forget_stop(dir: &Path) {
    for f in ["stopped-sha", "amend", "squash-stopped"] {
        let _ = fs::remove_file(dir.join(f));
    }
    super::from_git::is_over(dir);
}
