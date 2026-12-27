//! Go on with a rebase of the apply backend that git has stopped.
//!
//! git keeps one numbered mail for each commit in `.git/rebase-apply`, and in `next` and `last`
//! where it is. arks goes on with a list of commits, which it makes here from the first line of
//! each mail. Without that list a rebase would look finished, and the commits that are left
//! would be missing from the branch.
//!
//! What git needs of these files was measured with git 2.43.0 and 2.56.1, by taking them away.
//! Cite: <https://git-scm.com/docs/git-rebase>.

use super::state::{
    is_touched_by_earlier, read_lines, read_oid, record_stopped, stopped_name, write_state,
    write_todo,
};
use super::{Kind, read_commit};
use crate::cmd::log_format::subject_line;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// Where git is. As long as they are here git can go on as well.
const OF_GIT: [&str; 3] = ["next", "author-script", "original-commit"];

/// A step for a mail that names no commit, up to the number of the mail.
const BAD_MAIL: &str = "pick .git/rebase-apply/";

/// The step for a mail that is missing: git passes over it, and the others keep their numbers.
const NO_MAIL: &str = "noop";

/// Write down for arks where git is in `dir`, if git has stopped this rebase.
pub(super) fn read(dir: &Path, is_skip: bool) -> CliResult<()> {
    if dir.ends_with("rebase-apply") {
        read_mails(dir, is_skip)?;
        // `--quiet` lasts until the first stop: git names the patches again after it.
        let _ = fs::remove_file(dir.join("opt-quiet"));
    }
    Ok(())
}

fn read_mails(dir: &Path, is_skip: bool) -> CliResult<()> {
    if dir.join("stopped-sha").exists() {
        // arks up to 1.3.16 and 2.2.5 has stopped here. What git reads is of an earlier step.
        for name in ["next", "author-script", "final-commit"] {
            let _ = fs::remove_file(dir.join(name));
        }
        fs::rename(dir.join("stopped-sha"), dir.join(stopped_name(dir)))?;
    }
    let is_touched = dir.join("next").exists() && is_touched_by_earlier(dir);
    let has_list = dir.join("git-rebase-todo").exists() && !is_touched;
    let done = read_lines(&dir.join("done")).len();
    if has_list && !dir.join("next").exists() {
        // arks has stopped here, or was killed in a step.
        let is_cut_off = !dir.join(stopped_name(dir)).exists();
        return if is_cut_off && !is_skip {
            take_back(dir)
        } else {
            Ok(())
        };
    }
    let (Some(next), Some(last)) = (number(dir, "next"), number(dir, "last")) else {
        return Err(refusal(
            "Stray .git/rebase-apply directory found.\nUse \"git am --abort\" to remove it.",
        ));
    };
    let needed = ["final-commit", "author-script", "original-commit"];
    let missing = needed.iter().find(|name| !dir.join(name).exists());
    if let Some(name) = missing.filter(|_| !is_skip) {
        let why = format!("cannot resume: .git/rebase-apply/{name} does not exist.");
        return Err(refusal(&why));
    }
    if has_list && done == next {
        // git has done nothing since arks wrote the list.
        return Ok(());
    }

    let repo = open_repo()?;
    // A process that is killed here leaves no list, and the next one reads again.
    let _ = fs::remove_file(dir.join("git-rebase-todo"));
    let mut done = lines(&repo, dir, 1..next);
    let stopped = read_oid(&dir.join(stopped_name(dir)));
    if next > 0 {
        done.extend(stopped.as_ref().map(|oid| line(&repo, oid)));
    }
    let text: String = done.iter().map(|line| format!("{line}\n")).collect();
    write_state(dir, "done", &text)?;
    write_state(dir, "apply", "")?;
    if dir.join("signoff").exists() {
        write_state(dir, "opt-signoff", "")?;
    }
    if let Ok(rewritten) = fs::read_to_string(dir.join("rewritten")) {
        write_state(dir, "rewritten-list", &rewritten)?;
    }
    let left = lines(&repo, dir, next + 1..last + 1);
    let Some(oid) = &stopped else {
        return write_todo(dir, &left);
    };
    write_todo(dir, &left)?;
    let commit = read_commit(&repo, oid)?;
    record_stopped(repo.git_dir(), dir, oid, &commit, Kind::Pick);
    Ok(())
}

/// arks was killed in a step. The step is made again, since nobody knows whether its commit is
/// there: if it is, the patch is found to be applied already.
fn take_back(dir: &Path) -> CliResult<()> {
    let mut done = read_lines(&dir.join("done"));
    let Some(step) = done.pop() else {
        return Ok(());
    };
    let mut left = read_lines(&dir.join("git-rebase-todo"));
    if left.first() != Some(&step) {
        left.insert(0, step);
        write_todo(dir, &left)?;
    }
    let text: String = done.iter().map(|line| format!("{line}\n")).collect();
    write_state(dir, "done", &text)
}

/// arks goes on: from here on git would do the same steps again.
pub(super) fn is_over(dir: &Path) {
    if dir.ends_with("rebase-apply") {
        for name in OF_GIT {
            let _ = fs::remove_file(dir.join(name));
        }
    }
}

/// The step `line` names no commit. As in git the rebase waits: `--continue` refuses then, and
/// `--skip` goes on after it.
pub(super) fn no_commit(dir: &Path, line: &str) -> CliError {
    let mail = line.strip_prefix(BAD_MAIL).map(str::to_owned);
    let mail = mail.unwrap_or_else(|| format!("{:04}", read_lines(&dir.join("done")).len()));
    refusal(&format!("could not parse .git/rebase-apply/{mail}"))
}

/// The steps for the mails with these numbers. As git does, a number without a mail is passed
/// over, and a mail that names no commit stops the rebase when its turn comes.
fn lines(repo: &Repository, dir: &Path, numbers: std::ops::Range<usize>) -> Vec<String> {
    let line = |n| {
        let name = format!("{n:04}");
        let Ok(mail) = fs::read(dir.join(&name)) else {
            return Some(NO_MAIL.into());
        };
        let first = mail.split(|byte| *byte == b'\n').next()?;
        let first = String::from_utf8_lossy(first);
        let id = first.strip_prefix("From ").unwrap_or_default();
        let oid = Oid::from_hex(id.split(' ').next()?).ok();
        let oid = oid.filter(|oid| read_commit(repo, oid).is_ok());
        Some(oid.map_or_else(|| format!("{BAD_MAIL}{name}"), |oid| line(repo, &oid)))
    };
    let names = fs::read_dir(dir).into_iter().flatten().flatten();
    let mails = names.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    // A number that is too high in `next` or `last` makes no steps.
    let end = numbers.end.min(mails.max().unwrap_or(0) + 1);
    (numbers.start..end).filter_map(line).collect()
}

fn line(repo: &Repository, oid: &Oid) -> String {
    let commit = read_commit(repo, oid);
    let subject = commit.map_or_else(|_| String::new(), |commit| subject_line(&commit.message));
    format!("pick {} {subject}", oid.to_hex())
}

/// The number in the file `name`. As in git it is 0 when it cannot be read as one.
fn number(dir: &Path, name: &str) -> Option<usize> {
    let text = fs::read_to_string(dir.join(name)).ok()?;
    Some(text.trim().parse().unwrap_or(0))
}

fn refusal(why: &str) -> CliError {
    CliError::Exit(1, format!("fatal: {why}"))
}
