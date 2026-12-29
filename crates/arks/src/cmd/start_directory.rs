//! The directory below the top of the work tree that a command was started in.
//!
//! git keeps it: a command that would leave it empty lets it stand, and a command that has to
//! put a file in its place is refused before anything is changed. Measured with git 2.43.0 and
//! 2.56.1. The `stash` that saves does not keep it, and `pull` only on a branch without a commit.
//! Primary: <https://git-scm.com/docs/git-switch>, release notes of git 2.35.0.

use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static START: OnceLock<Option<PathBuf>> = OnceLock::new();
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Note the directory before the command can leave it or take it away.
pub(crate) fn remember(command: &str, args: &[String]) {
    START.get_or_init(|| {
        GIVEN_UP.store(command == "pull", Ordering::Relaxed);
        let first = args.first().map_or("push", String::as_str);
        let saves = matches!(first, "push" | "save") || first.starts_with('-');
        match command {
            "stash" if saves => None,
            _ => here(),
        }
    });
}

fn here() -> Option<PathBuf> {
    std::env::current_dir().and_then(fs::canonicalize).ok()
}

fn start() -> Option<&'static Path> {
    let start = START.get_or_init(here).as_deref();
    start.filter(|_| !GIVEN_UP.load(Ordering::Relaxed))
}

/// `merge` on a branch without a commit does not keep the start directory.
pub(crate) fn give_up() {
    GIVEN_UP.store(true, Ordering::Relaxed);
}

/// `pull` on a branch without a commit keeps it.
pub(crate) fn keep() {
    GIVEN_UP.store(false, Ordering::Relaxed);
}

/// Work from the top of the work tree, as git does: what the command brings may not have the
/// directory it was started in. Relative names of the repository still count from there.
pub(crate) fn go_to_the_top() -> CliResult<()> {
    let Ok(work) = open_repo().and_then(|repo| work_tree(&repo)) else {
        return Ok(());
    };
    let (Ok(top), Ok(here)) = (work.canonicalize(), std::env::current_dir()) else {
        return Ok(());
    };
    let here = here.canonicalize()?;
    if here != top && here.starts_with(&top) {
        // Not `top`: on Windows that has the `\\?\` form, which shells do not accept.
        std::env::set_current_dir(&work)?;
    }
    Ok(())
}

/// The path of the start directory in the work tree, `None` at the top and outside.
pub(crate) fn place(work: &Path) -> Option<String> {
    let top = work.canonicalize().ok()?;
    let path = start()?.strip_prefix(top).ok()?.to_str()?;
    (!path.is_empty()).then(|| path.replace(MAIN_SEPARATOR, "/"))
}

/// Whether the command was started in the directory `dir` or below it.
pub(crate) fn is_in(dir: &Path) -> bool {
    start().is_some_and(|start| dir.canonicalize().is_ok_and(|dir| start.starts_with(dir)))
}

/// Remove the directories above `file` that are empty, up to the top `work` and to the start
/// directory.
pub(crate) fn remove_empty_parents(work: &Path, file: &Path) {
    let is_start = |dir: &Path| {
        start().is_some_and(|start| {
            start.file_name() == dir.file_name() && dir.canonicalize().is_ok_and(|dir| dir == start)
        })
    };
    let mut above = file.parent();
    while let Some(dir) = above {
        if dir == work || !dir.starts_with(work) || is_start(dir) || fs::remove_dir(dir).is_err() {
            break;
        }
        above = dir.parent();
    }
}

/// Remove the directory `dir` when it holds nothing but empty directories. A file has to be in its
/// place, so also a start directory below it goes.
pub(crate) fn remove_empty_directories(dir: &Path) {
    if fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            remove_empty_directories(&entry.path());
        }
        let _ = fs::remove_dir(dir);
    }
}

/// Refused with 128, before anything is changed, when the index or `target` has a file in the place
/// of the start directory: `reset --hard`, `checkout -f` and `switch -f`. A file that both have is
/// written back over the directory.
pub(crate) fn refuse_a_target(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let Some(place) = place(work) else {
        return Ok(());
    };
    let is_file = |mode: u32| mode != 0o160000;
    let index = read_index(repo)?;
    let staged = index
        .entries
        .iter()
        .any(|e| e.path == place && is_file(e.mode));
    let files = crate::cmd::switch_tree::commit_files(repo, target)?;
    if staged == files.get(&place).is_some_and(|file| is_file(file.mode)) {
        return Ok(());
    }
    Err(refusal(&place))
}

pub(crate) fn refusal(place: &str) -> CliError {
    let text =
        format!("error: Refusing to remove '{place}' since it is the current working directory.");
    CliError::Exit(128, text)
}

/// The same for `reset`, which ends with a line of its own.
pub(crate) fn refuse_a_reset(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    last: &str,
) -> CliResult<()> {
    refuse_a_target(repo, work, target).map_err(|why| match why {
        CliError::Exit(code, text) => CliError::Exit(code, format!("{text}\nfatal: {last}")),
        other => other,
    })
}

/// The text for a merge or a switch that has to replace it, without `error: `.
pub(crate) fn merge_refusal<'a>(
    work: &Path,
    written: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let path = place(work)?;
    written.into_iter().find(|file| **file == path)?;
    Some(format!(
        "Refusing to remove the current working directory:\n\t{path}\n\nAborting"
    ))
}
