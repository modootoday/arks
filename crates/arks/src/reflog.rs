//! Simple reflog append/show helpers (Wave Pc).
//!
//! Format matches stock Git log lines enough for interchange:
//! `oldhex newhex Name <email> timestamp tz\tmessage\n`
//! Cite: git-update-ref(1) / gitrepository-layout `logs/`.

use crate::cmd::shared::committer_signature;
use crate::error::{CliError, CliResult};
use arks_object::Signature;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) mod kept;

fn zero_oid_hex(len: usize) -> String {
    "0".repeat(len)
}

/// `$GIT_DIR/logs/<refname>` per gitrepository-layout: `logs/HEAD` is
/// per-worktree, `logs/refs/...` lives in the common directory.
pub(crate) fn log_path_for_ref(repo: &Repository, refname: &str) -> PathBuf {
    if refname.starts_with("refs/") {
        repo.common_dir().join("logs").join(refname)
    } else {
        repo.git_dir().join("logs").join(refname)
    }
}

/// Lock sibling for a reflog path (`logs/HEAD` → `logs/HEAD.lock`).
pub fn reflog_lock_path(repo: &Repository, refname: &str) -> PathBuf {
    let mut s = log_path_for_ref(repo, refname).into_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// REF-009 (M20 Cx-4): refuse when a reflog lock is held (lease ≠ skip), after the time
/// that a ref waits for its lock.
pub fn refuse_if_reflog_locked(repo: &Repository, refname: &str) -> CliResult<()> {
    let lock = reflog_lock_path(repo, refname);
    if !wait_for_lock(repo, || !lock.is_file()) {
        return Err(CliError::Msg(format!(
            "Unable to create '{}' (REF-009 — concurrent reflog append / logs lock held; lease ≠ skip)",
            lock.display()
        )));
    }
    Ok(())
}

/// Try `free` until it holds, for `core.filesRefLockTimeout` milliseconds: 100 by default,
/// 0 for a single try, without an end when negative.
/// Cite: <https://git-scm.com/docs/git-config>.
fn wait_for_lock(repo: &Repository, mut free: impl FnMut() -> bool) -> bool {
    if free() {
        return true;
    }
    let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let wait = config.get("core.filesreflocktimeout");
    let wait: i64 = wait.and_then(|ms| ms.trim().parse().ok()).unwrap_or(100);
    let began = Instant::now();
    while wait < 0 || began.elapsed().as_millis() < u128::from(wait.unsigned_abs()) {
        std::thread::sleep(Duration::from_millis(2));
        if free() {
            return true;
        }
    }
    false
}

/// A lock file of this process, removed with the value.
pub(crate) struct HeldLock(PathBuf);

impl HeldLock {
    /// Create `path`, waiting as a ref does when it exists already.
    pub(crate) fn wait(repo: &Repository, path: PathBuf) -> std::io::Result<Self> {
        let mut created = Ok(());
        wait_for_lock(repo, || {
            created = Self::create(&path);
            // No other error goes away by waiting.
            !matches!(&created, Err(e) if e.kind() == ErrorKind::AlreadyExists)
        });
        created.map(|()| Self(path))
    }

    /// Create `path` or fail at once.
    pub(crate) fn now(path: PathBuf) -> std::io::Result<Self> {
        Self::create(&path).map(|()| Self(path))
    }

    fn create(path: &Path) -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).open(path).map(drop)
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Append `line` to the log of `refname`.
///
/// `reflog expire` replaces the log under its lock. A line that arrives between its reading
/// and its writing would go with the old file, so the end of the log is looked at
/// afterwards, and the line is appended again when it is not there.
pub(crate) fn append_line(repo: &Repository, refname: &str, line: &str) -> CliResult<()> {
    // REF-009: honor exclusive logs/*.lock (api-lockfile / update-ref LOGGING).
    refuse_if_reflog_locked(repo, refname)?;
    let path = log_path_for_ref(repo, refname);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = reflog_lock_path(repo, refname);
    // Not without an end: a log can be a link to a file that keeps nothing.
    for _ in 0..5 {
        let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
        f.write_all(line.as_bytes())?;
        drop(f);
        if !wait_for_lock(repo, || !lock.is_file()) || ends_with_line(&path, line)? {
            break;
        }
    }
    Ok(())
}

/// Whether `line` is among the last lines of `path`; others may have come after it.
fn ends_with_line(path: &Path, line: &str) -> std::io::Result<bool> {
    let mut f = fs::File::open(path)?;
    let len = f.metadata()?.len();
    let near = line.len() as u64 + (64 << 10);
    f.seek(SeekFrom::Start(len.saturating_sub(near)))?;
    let mut end = Vec::new();
    f.read_to_end(&mut end)?;
    Ok(end
        .windows(line.len())
        .rev()
        .any(|part| part == line.as_bytes()))
}

/// One line of a reflog. Without `old` the ref is new; without a message there is no tab.
pub(crate) fn log_line(old: Option<&Oid>, new: &Oid, sig: &Signature, message: &str) -> String {
    let new = new.to_hex();
    let old = old.map_or_else(|| zero_oid_hex(new.len()), Oid::to_hex);
    let (name, email, time, zone) = (&sig.name, &sig.email, &sig.timestamp, &sig.timezone);
    let tab = if message.is_empty() { "" } else { "\t" };
    format!("{old} {new} {name} <{email}> {time} {zone}{tab}{message}\n")
}

/// Append one reflog line for `refname` using the supplied signature.
pub fn append_reflog_with_sig(
    repo: &Repository,
    refname: &str,
    old: Option<&Oid>,
    new: &Oid,
    sig: &Signature,
    message: &str,
) -> CliResult<()> {
    let line = log_line(old, new, sig, message);
    append_line(repo, refname, &line)
}

/// Append one reflog line for `refname` (e.g. `HEAD` or `refs/heads/main`).
pub fn append_reflog(
    repo: &Repository,
    refname: &str,
    old: Option<&Oid>,
    new: &Oid,
    message: &str,
) -> CliResult<()> {
    let sig = committer_signature()?;
    append_reflog_with_sig(repo, refname, old, new, &sig, message)
}

/// `HEAD`'s name for `checkout: moving from <x> to <y>` reflog messages:
/// the branch short name, else the full commit hex.
pub fn head_label(repo: &Repository) -> String {
    match repo.head_target() {
        Ok(arks_refs::RefTarget::Symbolic(s)) => s
            .strip_prefix("refs/heads/")
            .unwrap_or(s.as_str())
            .to_string(),
        Ok(arks_refs::RefTarget::Direct(o)) => o.to_hex(),
        Err(_) => "HEAD".to_string(),
    }
}

/// The text of a reflog, empty without one. Bytes that are not UTF-8 are replaced: the ids
/// count whatever the encoding of a message is.
fn read_log(repo: &Repository, refname: &str) -> String {
    let bytes = fs::read(log_path_for_ref(repo, refname)).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Entries of `refname`'s reflog, oldest first: (old, new) OIDs.
pub fn read_entries(repo: &Repository, refname: &str) -> Vec<(Option<Oid>, Oid, String)> {
    let text = read_log(repo, refname);
    text.lines()
        .filter_map(|l| {
            let (head, msg) = l.split_once('\t').unwrap_or((l, ""));
            let mut it = head.split(' ');
            let old = Oid::from_hex(it.next()?)
                .ok()
                .filter(|o| o.to_hex() != zero_oid_hex(o.to_hex().len()));
            let new = Oid::from_hex(it.next()?).ok()?;
            Some((old, new, msg.to_string()))
        })
        .collect()
}

/// One reflog entry with the time it was recorded.
pub struct TimedEntry {
    /// Previous value (`None` for the all-zero id of a creation).
    pub old: Option<Oid>,
    pub new: Oid,
    /// Unix seconds and `+hhmm` zone of the identity on the line.
    pub time: i64,
    pub tz: String,
}

/// Entries of `refname`'s reflog with their timestamps, oldest first. Lines
/// whose identity carries no parsable timestamp are skipped.
pub fn read_timed_entries(repo: &Repository, refname: &str) -> Vec<TimedEntry> {
    let text = read_log(repo, refname);
    text.lines()
        .filter_map(|l| {
            let head = l.split_once('\t').map_or(l, |(head, _)| head);
            let mut it = head.splitn(3, ' ');
            let old = Oid::from_hex(it.next()?)
                .ok()
                .filter(|o| o.to_hex() != zero_oid_hex(o.to_hex().len()));
            let new = Oid::from_hex(it.next()?).ok()?;
            let ident = it.next()?;
            let mut stamp = ident[ident.rfind('>')? + 1..].split_whitespace();
            let time = stamp.next()?.parse().ok()?;
            let tz = stamp.next().unwrap_or("+0000").to_string();
            Some(TimedEntry { old, new, time, tz })
        })
        .collect()
}

/// After a branch tip update that also moves HEAD, append both logs.
pub fn append_head_and_branch(
    repo: &Repository,
    branch_ref: &str,
    old: Option<&Oid>,
    new: &Oid,
    message: &str,
) -> CliResult<()> {
    append_reflog(repo, branch_ref, old, new, message)?;
    append_reflog(repo, "HEAD", old, new, message)?;
    Ok(())
}

pub fn show_reflog(repo: &Repository, refname: &str) -> CliResult<()> {
    let path = log_path_for_ref(repo, refname);
    if !path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&path)?;
    print!("{text}");
    Ok(())
}

pub fn resolve_reflog_name(args: &[String]) -> CliResult<String> {
    // reflog [show] [<ref>]
    let mut positional = Vec::new();
    for a in args {
        if a.starts_with('-') {
            return Err(CliError::NotImplemented(format!(
                "unsupported reflog option: {a}"
            )));
        }
        positional.push(a.as_str());
    }
    let mut i = 0;
    if positional.first() == Some(&"show") {
        i = 1;
    }
    let name = positional.get(i).copied().unwrap_or("HEAD");
    if name == "HEAD" {
        return Ok("HEAD".into());
    }
    if name.starts_with("refs/") {
        return Ok(name.to_owned());
    }
    Ok(format!("refs/heads/{name}"))
}
