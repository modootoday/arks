//! The records of linked worktrees that are no longer of use: `worktree prune`, `gc`, and
//! what `worktree list` calls prunable.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (`prune`, `--expire`),
//! <https://git-scm.com/docs/git-gc> (`gc.worktreePruneExpire`).

use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// How `prune` works.
pub(crate) struct Prune {
    /// Records of missing worktrees go when their index is not newer than this time.
    pub expire: i64,
    pub dry_run: bool,
    pub verbose: bool,
    /// For `gc`: a record that `worktree add` has not finished is left alone.
    pub skip_unfinished: bool,
}

/// The time that `--expire=<text>` means.
fn expiry(text: &str) -> CliResult<i64> {
    crate::cmd::config::expiry_date(text)
        .ok_or_else(|| CliError::fatal(format!("malformed expiration date '{text}'")))
}

/// The time of `--expire`. `--no-expire` is `never`; without either, every record of a
/// missing worktree counts as old.
pub(crate) fn expire_option(p: &crate::cmd::opt_parse::Parsed) -> CliResult<i64> {
    match (p.value("expire"), p.flag("expire")) {
        (Some(text), _) => expiry(&text),
        (None, Some(false)) => Ok(0),
        (None, _) => Ok(i64::MAX),
    }
}

/// The time that `gc` uses: `gc.worktreePruneExpire`, or three months ago. The value has to
/// be `now` or a time before the present.
pub(crate) fn gc_expiry(config: &arks_config::ConfigSet) -> CliResult<i64> {
    let is_key = |entry: &&arks_config::ConfigEntry| entry.key == "gc.worktreepruneexpire";
    let Some(entry) = config.entries().iter().rev().find(is_key) else {
        return expiry("3.months.ago");
    };
    let key = &entry.key;
    match entry.value.as_deref() {
        None => Err(bad_config(entry, &format!("missing value for '{key}'"))),
        Some(value) if value == "now" || crate::cmd::date_text::is_past(value) => expiry(value),
        Some(value) => Err(bad_config(entry, &format!("Invalid {key}: '{value}'"))),
    }
}

fn bad_config(entry: &arks_config::ConfigEntry, why: &str) -> CliError {
    let key = &entry.key;
    let place = match &entry.origin {
        Some(file) => format!("bad config variable '{key}' in file '{}'", shown(file)),
        None => format!("unable to parse '{key}' from command-line config"),
    };
    CliError::Exit(128, format!("error: {why}\nfatal: {place}"))
}

/// Why the record in `dir` can go, or the `.git` that it belongs to when it stays. `None` in
/// that place: the record is locked.
fn judge(dir: &Path, expire: i64) -> Result<Option<PathBuf>, String> {
    if !dir.is_dir() {
        return Err("not a valid directory".into());
    }
    if dir.join("locked").symlink_metadata().is_ok() {
        return Ok(None);
    }
    let bytes = match std::fs::read(dir.join("gitdir")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err("gitdir file does not exist".into());
        }
        Err(e) => return Err(format!("unable to read gitdir file ({})", reason(&e))),
    };
    let end = bytes.iter().rposition(|b| !matches!(b, b'\n' | b'\r'));
    let Some(end) = end else {
        return Err("invalid gitdir file".into());
    };
    let named = path_of(&bytes[..=end]);
    let git_file = match named.is_absolute() {
        true => named,
        false => {
            let path = dir.join(named);
            path.canonicalize().unwrap_or(path)
        }
    };
    if git_file.symlink_metadata().is_ok() || used_after(dir, expire) {
        return Ok(Some(git_file));
    }
    Err("gitdir file points to non-existent location".into())
}

/// Whether the index of the record is newer than `expire`. Without an index nobody uses it.
fn used_after(dir: &Path, expire: i64) -> bool {
    let changed = std::fs::metadata(dir.join("index")).and_then(|m| m.modified());
    changed.is_ok_and(|time| match time.duration_since(UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX) > expire,
        Err(_) => expire < 0,
    })
}

/// What `worktree list` says after `prunable`.
pub(crate) fn prunable(dir: &Path, expire: i64) -> Option<String> {
    judge(dir, expire).err()
}

/// Delete the records that are no longer of use, and `worktrees` with the last one. Of two
/// records for one worktree the first by name stays; the main worktree needs none. `gone`
/// hears the name of each record after it is deleted.
pub(crate) fn prune(
    repo: &Repository,
    how: &Prune,
    gone: &dyn Fn(&str) -> CliResult<()>,
) -> CliResult<()> {
    let root = repo.common_dir().join("worktrees");
    let mut names: Vec<OsString> = match std::fs::read_dir(&root) {
        Ok(records) => records
            .map(|record| record.map(|r| r.file_name()))
            .collect::<Result<_, _>>()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    names.sort();
    let mut seen = vec![plain(&repo.common_dir().canonicalize()?)];
    let mut double = Vec::new();
    for name in &names {
        let dir = root.join(name);
        // TOCTOU-007 (M20 Cx-3): `worktree add` has begun this record and not finished it.
        let unlocked = !dir.join("locked").is_file();
        if unlocked && dir.join(".incomplete").is_file() && dir.join("gitdir").is_file() {
            if how.skip_unfinished {
                continue;
            }
            return Err(CliError::Msg(format!(
                "worktree prune refused: incomplete admin '{}' (TOCTOU-007 — worktree add/prune race; wait for add to finish)",
                dir.display()
            )));
        }
        match judge(&dir, how.expire) {
            Err(why) => remove(&dir, name, &why, how, gone)?,
            Ok(None) => {}
            Ok(Some(git_file)) => {
                let git_file = plain(&git_file);
                match seen.contains(&git_file) {
                    true => double.push((dir, name)),
                    false => seen.push(git_file),
                }
            }
        }
    }
    for (dir, name) in double {
        remove(&dir, name, "duplicate entry", how, gone)?;
    }
    if !how.dry_run {
        // Not empty: it stays.
        let _ = std::fs::remove_dir(&root);
    }
    Ok(())
}

/// How `gc` prunes before it packs, so that the pack leaves out what only a missing worktree
/// used. Another process may be adding a worktree.
pub(crate) fn how_in_gc(repo: &Repository) -> CliResult<Prune> {
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    Ok(Prune {
        expire: gc_expiry(&config)?,
        dry_run: false,
        verbose: false,
        skip_unfinished: true,
    })
}

fn remove(
    dir: &Path,
    name: &OsString,
    why: &str,
    how: &Prune,
    gone: &dyn Fn(&str) -> CliResult<()>,
) -> CliResult<()> {
    let id = name.to_string_lossy();
    if how.verbose || how.dry_run {
        eprintln!("Removing worktrees/{id}: {why}");
    }
    if how.dry_run {
        return Ok(());
    }
    // A link goes itself, never what it leads to.
    let done = match dir.symlink_metadata()?.is_dir() {
        true => std::fs::remove_dir_all(dir),
        false => std::fs::remove_file(dir),
    };
    if let Err(e) = done {
        eprintln!("error: failed to delete '{}': {}", shown(dir), reason(&e));
        return Ok(());
    }
    gone(&id)
}

/// `path` with slashes, and on Windows without `\\?\`, so that two of them can be compared.
fn plain(path: &Path) -> String {
    let text = path.display().to_string();
    let text = text.replace(std::path::MAIN_SEPARATOR, "/");
    text.strip_prefix("//?/").unwrap_or(&text).to_string()
}

/// `path` for a message: from the current directory on when it is below it.
fn shown(path: &Path) -> String {
    let path = plain(path);
    let here = std::env::current_dir().and_then(std::fs::canonicalize);
    let below = here.ok().and_then(|here| {
        let rest = path.strip_prefix(&plain(&here))?.strip_prefix('/')?;
        Some(rest.to_string())
    });
    below.unwrap_or(path)
}

/// The words of the system without Rust's `(os error N)`.
fn reason(e: &io::Error) -> String {
    let text = e.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

#[cfg(unix)]
fn path_of(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn path_of(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}
