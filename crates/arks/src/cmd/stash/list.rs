//! The list of the stash: `refs/stash` names the newest entry, its reflog names all of them.
//!
//! As in git, the reflog is written with the lock of the ref held and before the ref moves: no
//! other writer is between the two, and what stops the reflog stops the ref. (A reftable
//! repository has no such lock around the two.) When only the ref then fails, the reflog stays
//! as written, in git too. Taking an entry out also needs the lock of the reflog; adding one
//! does not.
//!
//! Cite: git-stash(1), DISCUSSION, <https://git-scm.com/docs/git-stash>; the locks and words
//! are those of git 2.56.1.

use super::Entry;
use crate::cmd::shared::committer_signature;
use crate::reflog::{log_line, log_path_for_ref, reflog_lock_path};
use crate::util::open_repo;
use arks_object::Signature;
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError, ref_lock_path};
use arks_repo::Repository;
use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::{Error, ErrorKind, Write};
use std::path::Path;

const STASH: &str = "refs/stash";

/// The entries that the reflog names, newest first: commit and message. Nothing without the ref,
/// as in git, and without a reflog that can be read.
fn listed(repo: &Repository) -> Option<Vec<(Oid, String)>> {
    repo.refs().resolve(STASH).ok()?;
    let log = fs::read(log_path_for_ref(repo, STASH)).ok()?;
    let entries = entries_in(&log).into_iter().rev();
    Some(entries.map(|entry| (entry.commit, entry.shown())).collect())
}

/// What `stash list` shows.
pub(super) fn logged(repo: &Repository) -> Vec<(Oid, String)> {
    listed(repo).unwrap_or_default()
}

/// The entries that can be named. A reflog that names none leaves the commit of the ref.
pub(super) fn entries(repo: &Repository) -> Vec<(Oid, String)> {
    let mut entries = listed(repo);
    if let Some(entries) = &mut entries
        && entries.is_empty()
        && let Ok(top) = repo.refs().resolve(STASH)
    {
        entries.push((top, String::new()));
    }
    entries.unwrap_or_default()
}

/// Make `commit` the newest entry. An error says why, in git's words.
pub(super) fn add(repo: &Repository, commit: &Oid, message: &str) -> Result<(), String> {
    let who = committer_signature().map_err(|e| e.to_string())?;
    add_as(repo, commit, message, &who)
}

/// The same, with `who` in the reflog.
pub(super) fn add_as(
    repo: &Repository,
    commit: &Oid,
    message: &str,
    who: &Signature,
) -> Result<(), String> {
    let mut writer = open_repo().map_err(|e| e.to_string())?;
    let mut why = None;
    let refs = writer.refs_mut();
    let path = log_path_for_ref(repo, STASH);
    let locked = Cell::new(false);
    let log = |before: Option<&RefTarget>| {
        locked.set(true);
        let old = match before {
            Some(RefTarget::Direct(old)) => Some(old),
            _ => None,
        };
        if old == Some(commit) {
            // Storing the current entry again changes nothing (no reflog line).
            return Ok(());
        }
        let line = log_line(old, commit, who, message);
        append(repo, &path, &line).map_err(|text| keep(&mut why, text))
    };
    let moved = refs.update_with(STASH, commit, None, log);
    moved.map_err(|e| match (why, locked.get()) {
        (Some(why), _) => format!("cannot update the ref 'refs/stash': {why}"),
        (None, true) => "couldn't set 'refs/stash'".into(),
        (None, false) => not_begun(repo, &e),
    })
}

const CHANGED: &str = "the stash has changed meanwhile";

/// Take the entry `named` out. An error says why, in git's words.
pub(super) fn take_out(repo: &Repository, named: &Entry, place: usize) -> Result<(), String> {
    let path = log_path_for_ref(repo, STASH);
    let before = read(repo, &path)?;
    let mut left = entries_in(&before);
    match left.len().checked_sub(place + 1) {
        // Only the ref names it.
        None if place == 0 => {}
        Some(at) if left[at].commit == named.commit => drop(left.remove(at)),
        _ => return Err(CHANGED.into()),
    }
    let newest = left.last().map(|entry| entry.commit);
    let after = chained(&left);
    let mut why = None;
    // With the lock of the ref held: the log is still the one that was read.
    let locked = Cell::new(false);
    let mut log = || {
        locked.set(true);
        let done = read(repo, &path).and_then(|now| match now == before {
            // Without an entry the file goes, also an empty one.
            true if !path.exists() => Ok(()),
            true => replace(repo, &path, &after),
            false => Err(CHANGED.into()),
        });
        done.map_err(|text| keep(&mut why, text))
    };
    let mut writer = open_repo().map_err(|e| e.to_string())?;
    let refs = writer.refs_mut();
    let done = match newest {
        Some(newest) => refs.update_with(STASH, &newest, None, |_| log()),
        None => refs.delete_with(STASH, None, log),
    };
    done.map_err(|e| match (why, locked.get()) {
        (Some(why), _) => why,
        (None, true) => "couldn't set refs/stash".into(),
        (None, false) => not_begun(repo, &e),
    })
}

/// Take all entries out.
pub(super) fn clear(repo: &Repository) -> Result<(), String> {
    let path = log_path_for_ref(repo, STASH);
    let mut writer = open_repo().map_err(|e| e.to_string())?;
    let locked = Cell::new(false);
    let log = || {
        locked.set(true);
        match fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                let (path, why) = (shown(repo, &path), text(&e));
                eprintln!("warning: unable to unlink '{path}': {why}");
            }
            _ => {}
        }
        Ok(())
    };
    let done = writer.refs_mut().delete_with(STASH, None, log);
    done.map_err(|e| match (e, locked.get()) {
        (RefsError::Io(why), true) => {
            let place = shown(repo, &repo.common_dir().join(STASH));
            format!("unable to unlink '{place}': {}", without_number(&why))
        }
        (e, _) => not_begun(repo, &e),
    })
}

/// The reflog; empty only when there is none.
fn read(repo: &Repository, path: &Path) -> Result<Vec<u8>, String> {
    match fs::read(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        read => read.map_err(|e| format!("unable to read '{}': {}", shown(repo, path), text(&e))),
    }
}

/// An entry: a line of the reflog that git reads.
struct Logged<'a> {
    commit: Oid,
    /// Who and when.
    by: &'a [u8],
    message: &'a [u8],
}

/// The one reader of the list: every entry of the reflog, oldest first.
fn entries_in(log: &[u8]) -> Vec<Logged<'_>> {
    let lines = log.split_inclusive(|b| *b == b'\n');
    lines.filter_map(Logged::parse).collect()
}

impl<'a> Logged<'a> {
    /// `<old> <new> <name> <<mail>> <time> <zone>`, a tab and the message. git 2.43.0 and 2.56.1
    /// pass over a line without its end, one without a time or with the time 0, and one whose
    /// zone has less than four digits.
    fn parse(line: &'a [u8]) -> Option<Self> {
        let line = line.strip_suffix(b"\n")?;
        let mut parts = line.splitn(3, |b| *b == b' ');
        let mut id = || Oid::from_hex(std::str::from_utf8(parts.next()?).ok()?).ok();
        let (_, commit) = (id()?, id()?);
        let rest = parts.next()?;
        let mail = rest.iter().position(|b| *b == b'>')?;
        let digits = |at: usize| rest[at..].iter().take_while(|b| b.is_ascii_digit()).count();
        let blanks = rest[mail + 1..].iter().take_while(|b| **b == b' ').count();
        let time = mail + 1 + blanks;
        let zone = time + digits(time);
        let past = rest[time..zone].iter().any(|b| *b != b'0');
        let signed = matches!(rest.get(zone..zone + 2), Some([b' ', b'+' | b'-']));
        if blanks == 0 || !past || !signed || digits(zone + 2) < 4 {
            return None;
        }
        let (by, message) = rest.split_at(zone + 6);
        let message = message.strip_prefix(b"\t").unwrap_or(message);
        Some(Self {
            commit,
            by,
            message,
        })
    }

    fn shown(&self) -> String {
        let message = self.message.strip_suffix(b"\r").unwrap_or(self.message);
        String::from_utf8_lossy(message).into_owned()
    }
}

/// The text of a reflog with these entries. As in git each gets the commit of the one before it
/// as its old id, and a line that is no entry is not written again.
fn chained(entries: &[Logged]) -> Vec<u8> {
    let mut before: Option<Oid> = None;
    let mut text = Vec::new();
    for entry in entries {
        let commit = entry.commit.to_hex();
        let old = before.map_or_else(|| "0".repeat(commit.len()), |old| old.to_hex());
        text.extend(format!("{old} {commit} ").as_bytes());
        text.extend([entry.by, b"\t", entry.message, b"\n"].concat());
        before = Some(entry.commit);
    }
    text
}

/// Carry `text` past the refs, which know nothing of the log.
fn keep(why: &mut Option<String>, text: String) -> RefsError {
    *why = Some(text.clone());
    RefsError::Io(text)
}

/// Add `line` to the reflog, whole or not at all.
fn append(repo: &Repository, path: &Path, line: &str) -> Result<(), String> {
    // An empty directory is in nobody's way.
    if path.is_dir() && fs::remove_dir(path).is_err() {
        let path = shown(repo, path);
        return Err(format!("there are still logs under '{path}'"));
    }
    let write = || {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut log = OpenOptions::new().create(true).append(true).open(path)?;
        let len = log.metadata()?.len();
        log.write_all(line.as_bytes()).inspect_err(|_| {
            let _ = log.set_len(len);
        })
    };
    write().map_err(|e: Error| {
        let (path, why) = (shown(repo, path), text(&e));
        format!("unable to append to '{path}': {why}")
    })
}

/// Give the reflog this text, or remove it when there is none.
fn replace(repo: &Repository, path: &Path, text: &[u8]) -> Result<(), String> {
    let lock = reflog_lock_path(repo, STASH);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|e| not_locked(&lock, &e))?;
    let written = file.write_all(text);
    drop(file);
    let done = written.and_then(|()| match text.is_empty() {
        true => fs::remove_file(path),
        false => fs::rename(&lock, path),
    });
    if text.is_empty() || done.is_err() {
        let _ = fs::remove_file(&lock);
    }
    done.map_err(|e| format!("cannot write {}: {}", shown(repo, path), self::text(&e)))
}

/// Why the lock of the ref was not to be had.
fn not_begun(repo: &Repository, e: &RefsError) -> String {
    let path = ref_lock_path(&repo.common_dir().join(STASH));
    let why = match e {
        RefsError::LockFailed(_) => not_locked(&path, &ErrorKind::AlreadyExists.into()),
        RefsError::Io(why) => {
            let why = without_number(why);
            format!("Unable to create '{}': {why}", slashed(&path))
        }
        other => return other.to_string(),
    };
    format!("cannot lock ref 'refs/stash': {why}")
}

fn not_locked(path: &Path, e: &Error) -> String {
    let path = slashed(path);
    if e.kind() != ErrorKind::AlreadyExists {
        return format!("Unable to create '{path}': {}", text(e));
    }
    format!(
        "Unable to create '{path}': File exists.\n\nAnother git process seems to be running in \
         this repository, or the lock file may be stale"
    )
}

/// What the system says, without its number.
fn text(e: &Error) -> String {
    without_number(&e.to_string()).to_string()
}

fn without_number(text: &str) -> &str {
    text.split(" (os error").next().unwrap_or(text)
}

/// A path in the repository as git shows it from the top of the work tree.
fn shown(repo: &Repository, path: &Path) -> String {
    let common = repo.common_dir();
    let below = path.strip_prefix(common).ok();
    let below = below.filter(|_| common.ends_with(".git") && repo.git_dir() == common);
    let path = below.map_or_else(|| path.to_path_buf(), |below| Path::new(".git").join(below));
    slashed(&path)
}

/// A path as git writes it, on Windows too.
fn slashed(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        return path.replace('\\', "/");
    }
    path
}
