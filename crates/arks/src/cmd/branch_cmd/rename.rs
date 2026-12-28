//! `branch -m` and `branch -c`: the ref, its reflog, every `HEAD` that names it, its settings,
//! in this order. What fails stops the steps after it, and what was done before it stays.
//!
//! Cite: <https://git-scm.com/docs/git-branch>, <https://git-scm.com/docs/git-worktree>.

use super::{named, refuse_update_of_a_checked_out_branch};
use crate::cmd::config::move_branch_settings;
use crate::cmd::worktree::{branch_left_for_a_while_at, git_dirs, work_tree_of};
use crate::error::{CliError, CliResult};
use crate::reflog::kept::KeptLogs;
use crate::reflog::{append_reflog, log_path_for_ref};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError, ref_lock_path};
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// `branch -m`/`-M` with one or two names, or with `copy` `-c`/`-C`. `force` replaces a branch.
pub(super) fn rename_branch(pos: &[String], force: bool, copy: bool) -> CliResult<()> {
    let mut repo = open_repo()?;
    let current = branch_of(&repo);
    let (old, new) = match pos {
        [new] => (
            current.clone().ok_or_else(|| {
                CliError::fatal(if copy {
                    "cannot copy the current branch while not on any"
                } else {
                    "cannot rename the current branch while not on any"
                })
            })?,
            named(new),
        ),
        [old, new] => (named(old), named(new)),
        _ => return Err(CliError::fatal("too many arguments for a rename operation")),
    };
    let [old_short, new_short] = [&old, &new].map(|name| short(name));
    if !arks_refs::is_valid_refname(&new) {
        return Err(CliError::fatal(format!(
            "'{new_short}' is not a valid branch name"
        )));
    }
    let oid = commit_of(&repo, &old, current.as_deref())?;
    // A branch without a commit is only the name in a `HEAD`.
    if oid.is_none() && (copy || on_branch(&repo, &old)?.is_empty()) {
        return Err(CliError::fatal(if on_branch(&repo, &old)?.is_empty() {
            format!("no branch named '{old_short}'")
        } else {
            format!("no commit on branch '{old_short}' yet")
        }));
    }
    if old != new && repo.refs().resolve(&new).is_ok() {
        if !force {
            return Err(CliError::fatal(format!(
                "a branch named '{new_short}' already exists"
            )));
        }
        refuse_update_of_a_checked_out_branch(&repo, &new)?;
    }
    if let Some((at, what)) = branch_left_for_a_while_at(&repo, &old)? {
        return Err(CliError::fatal(format!(
            "branch {old} is being {what} at {}",
            at.display()
        )));
    }
    if let Some(oid) = &oid {
        if let Ok(RefTarget::Symbolic(_)) = repo.refs().read(&old) {
            let what = if copy { "copying" } else { "renaming" };
            let why = format!("refname {old} is a symbolic ref, {what} it is not supported");
            return Err(failed(&why, copy));
        }
        let done = if copy {
            let at = repo.common_dir().join(&new);
            let made = repo.refs_mut().update(&new, oid, None);
            made.map_err(|why| failed(&refusal(&why, &new, &at), copy))?;
            "copied"
        } else {
            move_ref(&mut repo, &old, &new, oid)?;
            "renamed"
        };
        if old != new {
            take_log_along(&repo, &old, &new, copy);
        }
        let message = format!("Branch: {done} {old} to {new}");
        log(&repo, &new, Some(oid), oid, &message);
    }
    if !copy {
        move_heads(&repo, &old, &new, oid.as_ref())?;
    }
    if copy && old == new {
        return Ok(());
    }
    move_branch_settings(&repo, old_short, new_short, copy)
}

fn short(full: &str) -> &str {
    full.strip_prefix("refs/heads/").unwrap_or(full)
}

/// The commit of the branch `full`, or `None` if there is no such branch. A ref that cannot be
/// read is no branch either, but never one that has no commit yet.
fn commit_of(repo: &Repository, full: &str, current: Option<&str>) -> CliResult<Option<Oid>> {
    match repo.refs().resolve(full) {
        Ok(oid) => Ok(Some(oid)),
        Err(RefsError::NotFound(_) | RefsError::InvalidRefname(_)) => Ok(None),
        Err(_) if current == Some(full) => {
            Err(CliError::fatal("failed to resolve HEAD as a valid ref"))
        }
        Err(_) => Err(CliError::fatal(format!(
            "no branch named '{}'",
            short(full)
        ))),
    }
}

/// The branch that a commit in the work tree of `repo` would move: a symbolic ref in between is
/// followed.
fn branch_of(repo: &Repository) -> Option<String> {
    let mut target = repo.head_target().ok()?;
    let mut branch = None;
    // As many as git follows.
    for _ in 0..5 {
        let RefTarget::Symbolic(next) = target else {
            break;
        };
        let read = repo.refs().read(&next);
        branch = Some(next);
        let Ok(next) = read else {
            break;
        };
        target = next;
    }
    branch
}

/// The work trees on the branch `full`. One that does not say where it is does not count.
fn on_branch(repo: &Repository, full: &str) -> CliResult<Vec<Repository>> {
    let trees = git_dirs(repo)?.into_iter();
    let trees = trees.filter(|dir| work_tree_of(repo, dir).is_ok());
    let trees = trees.filter_map(|dir| Repository::open(dir).ok());
    Ok(trees
        .filter(|tree| branch_of(tree).as_deref() == Some(full))
        .collect())
}

fn is_own(repo: &Repository, tree: &Repository) -> bool {
    let real = |dir: &Path| dir.canonicalize().ok();
    repo.git_dir() == tree.git_dir() || real(repo.git_dir()) == real(tree.git_dir())
}

/// The message of git when the ref itself cannot be moved.
fn failed(first: &str, copy: bool) -> CliError {
    let what = if copy { "copy" } else { "rename" };
    CliError::Exit(128, format!("error: {first}\nfatal: branch {what} failed"))
}

/// Gives the ref `old` the name `new`. `old` goes first, so that it does not stand in the way of
/// a name like `<old>/x`; when `new` cannot be written, `old` comes back.
fn move_ref(repo: &mut Repository, old: &str, new: &str, oid: &Oid) -> CliResult<()> {
    let [old_at, new_at] = [old, new].map(|name| repo.common_dir().join(name));
    if old != new {
        // The deletion of the branch of this work tree is recorded in the log of its `HEAD`.
        let head = repo.git_dir().join("HEAD");
        let own = matches!(repo.head_target(), Ok(RefTarget::Symbolic(s)) if s == old);
        let gone = if own && ref_lock_path(&head).exists() {
            Err(format!("cannot lock ref '{old}': {}", locked(&head)))
        } else {
            let deleted = repo.refs_mut().delete(old, Some(oid));
            deleted.map_err(|why| refusal(&why, old, &old_at))
        };
        gone.map_err(|why| failed(&format!("{why}\nerror: unable to delete old {old}"), false))?;
        // Measured: this line stays when `new` cannot be written and `old` comes back.
        if own {
            log_gone(repo, oid, &renamed(old, new));
        }
    }
    let Err(why) = repo.refs_mut().update(new, oid, None) else {
        return Ok(());
    };
    let mut why = refusal(&why, new, &new_at);
    if old != new
        && let Err(lost) = repo.refs_mut().update(old, oid, None)
    {
        let lost = refusal(&lost, old, &old_at);
        why += &format!("\nerror: unable to write {oid} back into {old}: {lost}");
    }
    Err(failed(&why, false))
}

/// Why the ref `name`, whose file is `path`, could not be written.
fn refusal(why: &RefsError, name: &str, path: &Path) -> String {
    let RefsError::LockFailed(_) = why else {
        return why.to_string();
    };
    if ref_lock_path(path).exists() {
        return format!("cannot lock ref '{name}': {}", locked(path));
    }
    let packed = path.ancestors().find(|dir| dir.ends_with("refs"));
    let packed = packed.map(|refs| refs.with_file_name("packed-refs"));
    match packed {
        Some(packed) if ref_lock_path(&packed).exists() => locked(&packed),
        _ => why.to_string(),
    }
}

fn locked(path: &Path) -> String {
    let lock = ref_lock_path(path);
    let lock = lock.display();
    format!(
        "Unable to create '{lock}': File exists.\n\n\
         Another git process seems to be running in this repository, or the lock file may be stale"
    )
}

/// The reflog of `old` becomes that of `new`, or the start of it for a copy. Measured: without
/// one, a rename removes the log that `new` had, and a copy keeps it.
fn take_log_along(repo: &Repository, old: &str, new: &str, copy: bool) {
    let (from, to) = (log_path_for_ref(repo, old), log_path_for_ref(repo, new));
    let there = from.is_file();
    if !there && copy {
        return;
    }
    if !copy {
        let _ = fs::remove_file(&to);
    }
    if !there {
        return;
    }
    // One of the two names can be a directory of the other.
    let between = log_path_for_ref(repo, "refs/.renamed-log");
    let source = if copy {
        &from
    } else if fs::rename(&from, &between).is_ok() {
        &between
    } else {
        return;
    };
    arks_refs::remove_empty_directories(&to);
    if let Some(parent) = to.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if copy {
        let _ = fs::copy(source, &to);
    } else if fs::rename(source, &to).is_err() {
        let _ = fs::rename(source, &from);
    }
}

/// Each `HEAD` that names `old` names `new` afterwards, in whatever work tree. One that cannot be
/// written does not stop the others.
fn move_heads(repo: &Repository, old: &str, new: &str, oid: Option<&Oid>) -> CliResult<()> {
    let mut failed = String::new();
    let message = renamed(old, new);
    // `old` is gone, so a symbolic ref that leads to it still says so.
    for mut tree in on_branch(repo, old)? {
        let direct = matches!(tree.head_target(), Ok(RefTarget::Symbolic(s)) if s == old);
        if let Err(why) = tree.refs_mut().set_symbolic("HEAD", new) {
            let why = refusal(&why, "HEAD", &tree.git_dir().join("HEAD"));
            let at = work_tree_of(repo, tree.git_dir());
            let at = at.unwrap_or_else(|_| tree.git_dir().to_path_buf());
            let at = at.display();
            failed += &format!("error: {why}\nerror: HEAD of working tree {at} is not updated\n");
            continue;
        }
        if let (Some(oid), true) = (oid, old == new && direct && is_own(repo, &tree)) {
            log_gone(&tree, oid, &message);
        }
        if let Ok(now) = tree.refs().resolve(new) {
            let before = oid.filter(|_| old == new);
            log(&tree, "HEAD", before, &now, &message);
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    let last = format!(
        "fatal: branch renamed to {}, but HEAD is not updated",
        short(new)
    );
    Err(CliError::Exit(128, failed + &last))
}

fn renamed(old: &str, new: &str) -> String {
    format!("Branch: renamed {old} to {new}")
}

/// The line in the log of `HEAD` for its branch, which was at `oid` and is gone.
fn log_gone(repo: &Repository, oid: &Oid, message: &str) {
    if let Ok(none) = Oid::from_hex(&"0".repeat(oid.to_hex().len())) {
        log(repo, "HEAD", Some(oid), &none, message);
    }
}

/// A line in the reflog of `name` where it gets one. The ref has moved, so a log that cannot be
/// written stops nothing.
fn log(repo: &Repository, name: &str, old: Option<&Oid>, new: &Oid, message: &str) {
    if KeptLogs::of(repo).is_ok_and(|kept| kept.takes(repo, name)) {
        let _ = append_reflog(repo, name, old, new, message);
    }
}
