//! `git reflog expire`, `git reflog delete` and `git reflog exists`.
//!
//! An entry is pruned when it is older than the `--expire` cutoff, or older
//! than the `--expire-unreachable` cutoff and not reachable from the current
//! tip of its ref (for `HEAD`: from any ref). When it cannot be read what a ref
//! reaches, its log stays as it is.
//!
//! The new log is made without a lock. Then the ref is locked, the log is locked and
//! read again, and only what is still the same is replaced; lines that came
//! meanwhile stay. An entry can be there before its ref moves. So when entries go for
//! being unreachable, the refs are looked at once more under the lock, and nothing goes
//! that they reach by then. A lock that is held already leaves the log alone (MISC-014).
//!
//! Cite: <https://git-scm.com/docs/git-reflog>, `gc.reflogExpire`,
//! `gc.reflogExpireUnreachable` and both keys of `gc.<pattern>` in
//! <https://git-scm.com/docs/git-config>.

use super::reflog_reach::{self, Tip};
use crate::error::{CliError, CliResult};
use crate::reflog::{HeldLock, log_path_for_ref, reflog_lock_path};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

struct Entry<'a> {
    old: &'a str,
    new: &'a str,
    /// Name and mail address.
    ident: &'a str,
    time: i64,
    zone: &'a str,
    message: &'a str,
}

/// The parts of a reflog line, or `None` for a line that git 2.43.0 does not read: one
/// without a mail address, with a time that is no number or 0, or without a time zone of
/// a sign and four digits. A message without a tab before it is read all the same.
fn parse_entry(raw: &str) -> Option<Entry<'_>> {
    let mut parts = raw.splitn(3, ' ');
    let (old, new, rest) = (parts.next()?, parts.next()?, parts.next()?);
    let is_id = |id: &str| id.len() >= 40 && id.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_id(old) || !is_id(new) {
        return None;
    }
    let (ident, stamp) = rest.split_at(rest.find('>')? + 1);
    let (time, stamp) = stamp.trim_start().split_once(' ')?;
    let time = time.parse().ok().filter(|&time| time != 0)?;
    let (zone, message) = stamp.split_at_checked(5)?;
    let digits = zone.strip_prefix(['+', '-'])?;
    digits.bytes().all(|b| b.is_ascii_digit()).then_some(Entry {
        old,
        new,
        ident,
        time,
        zone,
        message: message.strip_prefix('\t').unwrap_or(message),
    })
}

/// What one run does besides choosing entries.
#[derive(Default, Clone, Copy)]
struct Flags {
    dry_run: bool,
    verbose: bool,
    rewrite: bool,
    updateref: bool,
    /// Say "would prune": git does so in a dry run of `--all` and of `delete` only.
    would: bool,
}

/// Cutoffs in Unix seconds: `0` never expires, `i64::MAX` expires everything.
#[derive(Clone, Copy)]
struct Cutoffs {
    total: i64,
    unreachable: i64,
}

impl Cutoffs {
    const NEVER: Self = Self {
        total: 0,
        unreachable: 0,
    };
}

fn is_commit(repo: &Repository, oid: &Oid) -> bool {
    repo.get_object(oid)
        .is_ok_and(|o| o.kind == arks_object::ObjectKind::Commit)
}

/// How many new commits are looked at while the ref is locked.
const MOST_UNDER_LOCK: usize = 1000;

/// Chooses the entries of one log that go.
trait Choice {
    /// Look at the repository, before each turn and after the log was read, so that the refs
    /// are not older than the entries.
    fn look(&mut self) -> Result<(), Kept>;
    /// Whether the entry with the number `i`, of `count`, goes.
    fn goes(&mut self, i: usize, count: usize, entry: &Entry<'_>) -> bool;
    /// Whether the choice is still right, asked under the lock of the ref.
    fn still_right(&mut self) -> bool;
}

/// `reflog delete`: the entry with the number `nth`, counted from the newest, goes.
struct Nth<'a> {
    repo: &'a Repository,
    refname: &'a str,
    nth: usize,
    /// What the ref named at the last look.
    tip: Tip,
}

impl Choice for Nth<'_> {
    fn look(&mut self) -> Result<(), Kept> {
        self.tip = reflog_reach::tip_of(self.repo, self.refname);
        Ok(())
    }

    fn goes(&mut self, i: usize, count: usize, _: &Entry<'_>) -> bool {
        i + self.nth + 1 == count
    }

    fn still_right(&mut self) -> bool {
        true
    }
}

/// `reflog expire`: old entries go, and those that are not so old when nothing reaches them.
struct Expiry<'a> {
    repo: &'a Repository,
    refname: &'a str,
    cut: Cutoffs,
    /// What the ref named at the last look.
    tip: Tip,
    /// The tips of all looks, and what they reach.
    tips: HashSet<Oid>,
    reach: HashSet<Oid>,
    /// The commits for which entries go, as nothing reaches them.
    lost: HashSet<Oid>,
}

impl<'a> Expiry<'a> {
    fn new(repo: &'a Repository, refname: &'a str, cut: Cutoffs) -> Self {
        Self {
            repo,
            refname,
            cut,
            tip: Tip::Gone,
            tips: HashSet::new(),
            reach: HashSet::new(),
            lost: HashSet::new(),
        }
    }

    /// Entries older than the limit for all go anyway.
    fn asks_for_reach(&self) -> bool {
        self.cut.unreachable > self.cut.total
    }

    /// The ref is gone, so that nothing is reachable from it.
    fn is_gone(&self) -> bool {
        self.refname != "HEAD" && self.reach.is_empty()
    }

    /// Add what the refs reach by now, unless there are more than `most` new commits. Whether
    /// something is among it for which an entry goes.
    fn add_reach(&mut self, most: usize) -> Result<bool, String> {
        let was_gone = self.is_gone();
        let mut tips = reflog_reach::tips_of(self.repo, self.refname)?;
        tips.retain(|tip| !self.tips.contains(tip));
        let new = reflog_reach::beyond(self.repo, self.refname, &tips, &self.reach, most)?;
        let found = !new.is_disjoint(&self.lost) || was_gone && !new.is_empty();
        self.tips.extend(tips);
        self.reach.extend(new);
        Ok(found)
    }

    /// Whether the id `hex` names a commit, or a tag of one, that nothing reaches. An id of
    /// zeros, a missing object and any other kind of object do not count as unreachable.
    fn is_lost(&mut self, hex: &str) -> bool {
        let Ok(oid) = Oid::from_hex(hex) else {
            return false;
        };
        if self.reach.contains(&oid) {
            return false;
        }
        let commit = crate::cmd::shared::peel_tags(self.repo, &oid)
            .ok()
            .filter(|oid| is_commit(self.repo, oid) && !self.reach.contains(oid));
        self.lost.extend(commit);
        commit.is_some()
    }
}

impl Choice for Expiry<'_> {
    fn look(&mut self) -> Result<(), Kept> {
        self.tip = reflog_reach::tip_of(self.repo, self.refname);
        if self.tip == Tip::Unreadable {
            let log = log_path_for_ref(self.repo, self.refname);
            let log = reflog_reach::shown(self.repo, &log);
            return Err(Kept::Unknown(format!("bad ref for {log}")));
        }
        self.lost.clear();
        if self.asks_for_reach() {
            self.add_reach(usize::MAX).map_err(|why| {
                let refname = self.refname;
                Kept::Unknown(format!("{why}; the log of {refname} stays as it is"))
            })?;
        }
        Ok(())
    }

    fn goes(&mut self, _: usize, _: usize, entry: &Entry<'_>) -> bool {
        entry.time < self.cut.total
            || entry.time < self.cut.unreachable
                && (self.is_gone() || self.is_lost(entry.old) || self.is_lost(entry.new))
    }

    fn still_right(&mut self) -> bool {
        // What cannot be read now is for the next look to report.
        !self.asks_for_reach() || self.add_reach(MOST_UNDER_LOCK) == Ok(false)
    }
}

/// How the change of a log ended.
struct Changed {
    /// The object name that the newest kept entry points at.
    last: Option<Oid>,
    /// Lines came while the new log was made, so the ref has moved.
    grew: bool,
}

/// Why a log stays as it is.
enum Kept {
    /// The ref, or what it reaches, cannot be read. Git does not count that as a failure.
    Unknown(String),
    Failed(String),
    /// Others change it, or the refs, faster than it can be done.
    Busy(String),
}

impl Kept {
    /// Say why on the standard error; whether the command goes on without a failure.
    fn report(&self) -> bool {
        match self {
            Self::Unknown(why) | Self::Failed(why) => eprintln!("error: {why}"),
            Self::Busy(why) => eprintln!("warning: {why}"),
        }
        !matches!(self, Self::Failed(_))
    }
}

/// A file that is removed with the value, unless it was moved away.
struct Draft(PathBuf);

impl Draft {
    /// A file with `text`, outside of `logs/`, where every file is the log of a ref.
    fn new(repo: &Repository, refname: &str, text: &[u8]) -> std::io::Result<Self> {
        let dir = match refname.starts_with("refs/") {
            true => repo.common_dir(),
            false => repo.git_dir(),
        };
        let draft = Self(dir.join(format!("reflog-{}.tmp", std::process::id())));
        let mut f = fs::File::create(&draft.0)?;
        f.write_all(text)?;
        f.sync_all()?;
        Ok(draft)
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Git's words for a lock file that could not be made.
fn not_locked(path: &std::path::Path, e: &std::io::Error) -> String {
    let path = path.display();
    if e.kind() != ErrorKind::AlreadyExists {
        let why = reflog_reach::reason(e);
        return format!("Unable to create '{path}': {why}");
    }
    format!(
        "Unable to create '{path}': File exists.\n\n\
         Another git process seems to be running in this repository, e.g.\n\
         an editor opened by 'git commit'. Please make sure all processes\n\
         are terminated then try again. If it still fails, a git process\n\
         may have crashed in this repository earlier:\n\
         remove the file manually to continue."
    )
}

/// The lock of the ref itself, under which git appends to its log. Refs in tables have one
/// lock for all.
fn lock_ref(repo: &Repository, refname: &str) -> Result<HeldLock, Kept> {
    let place = match repo.refs().reftable_stack_for(refname) {
        Some(stack) => stack.tables_list_path(),
        None => reflog_reach::ref_path(repo, refname),
    };
    let path = arks_refs::ref_lock_path(&place);
    if let Some(dir) = path.parent() {
        // Of a ref that is gone the directory can be gone as well. When it cannot be made,
        // the lock says why.
        let _ = fs::create_dir_all(dir);
    }
    HeldLock::wait(repo, path.clone()).map_err(|e| {
        Kept::Failed(format!(
            "cannot lock ref '{refname}': {}",
            not_locked(&path, &e)
        ))
    })
}

/// Change the log of `refname`, dropping the entries that `choice` says.
fn rewrite_log(
    repo: &Repository,
    refname: &str,
    flags: Flags,
    choice: &mut impl Choice,
) -> CliResult<Result<Changed, Kept>> {
    let path = log_path_for_ref(repo, refname);
    let read = || {
        fs::read(&path).map_err(|e| {
            let path = reflog_reach::shown(repo, &path);
            Kept::Failed(format!("cannot read {path}: {}", reflog_reach::reason(&e)))
        })
    };
    // One more turn is for a log that was changed otherwise than at its end, and for a choice
    // that is no longer right.
    for _ in 0..5 {
        let before = match read().and_then(|before| choice.look().map(|()| before)) {
            Ok(before) => before,
            Err(kept) => return Ok(Err(kept)),
        };
        let new = thin_out(&before, flags, |i, count, entry| {
            choice.goes(i, count, entry)
        });
        let draft = match flags.dry_run || new.text == before {
            true => None,
            false => Some(Draft::new(repo, refname, &new.text)?),
        };
        let draft = draft.as_ref();
        let came = match replace_log(repo, refname, flags, &before, draft, choice, &read) {
            Ok(came) => came,
            Err(kept) => return Ok(Err(kept)),
        };
        if let Some(grew) = came {
            std::io::stdout().write_all(&new.report)?;
            let last = new.last;
            return Ok(Ok(Changed { last, grew }));
        }
    }
    let path = reflog_reach::shown(repo, &path);
    Ok(Err(Kept::Busy(format!(
        "{path} stays as it is; it or its refs change all the time"
    ))))
}

/// Under the locks, put `draft` in the place of the log, which was read as `before`, and
/// keep the lines that came since. Says whether there are any, or `None` when the log is
/// not the one that was read or `choice` is no longer right.
fn replace_log(
    repo: &Repository,
    refname: &str,
    flags: Flags,
    before: &[u8],
    draft: Option<&Draft>,
    choice: &mut impl Choice,
    read: &impl Fn() -> Result<Vec<u8>, Kept>,
) -> Result<Option<bool>, Kept> {
    let _ref_lock = lock_ref(repo, refname)?;
    if flags.dry_run {
        return Ok(Some(false));
    }
    if draft.is_some() && !choice.still_right() {
        return Ok(None);
    }
    let lock = reflog_lock_path(repo, refname);
    let _log_lock = HeldLock::now(lock.clone()).map_err(|e| {
        let why = not_locked(&lock, &e);
        Kept::Failed(format!(
            "{why}\n(MISC-014 — reflog expire under logs lock refuse)"
        ))
    })?;
    let now = read()?;
    let ended = before.is_empty() || before.ends_with(b"\n");
    let came = match now.strip_prefix(before) {
        Some(came) if ended || came.is_empty() => came,
        _ => return Ok(None),
    };
    if let Some(draft) = draft {
        let path = log_path_for_ref(repo, refname);
        let append = || {
            let mut f = fs::OpenOptions::new().append(true).open(&draft.0)?;
            f.write_all(came)
        };
        let appended = if came.is_empty() { Ok(()) } else { append() };
        let written = appended.and_then(|()| fs::rename(&draft.0, &path));
        written.map_err(|e| {
            let path = reflog_reach::shown(repo, &path);
            Kept::Failed(format!("cannot write {path}: {}", reflog_reach::reason(&e)))
        })?;
    }
    Ok(Some(!came.is_empty()))
}

/// A log without the entries that go.
struct Thinned {
    text: Vec<u8>,
    /// The object name of the newest kept entry.
    last: Option<Oid>,
    /// What `--verbose` says.
    report: Vec<u8>,
}

fn thin_out(
    log: &[u8],
    flags: Flags,
    mut prune: impl FnMut(usize, usize, &Entry<'_>) -> bool,
) -> Thinned {
    // A message may be in any encoding: one `char` stands for one byte, there and back.
    let text: String = log.iter().copied().map(char::from).collect();
    let bytes = |text: &str| text.chars().map(|c| c as u8).collect::<Vec<u8>>();
    // Git counts and writes only the lines it can read, and does not count one that has no
    // newline at its end. It drops that one; here its age decides, as for the others.
    let (ended, cut_off) = text.split_at(text.rfind('\n').map_or(0, |end| end + 1));
    let mut entries: Vec<Entry<'_>> = ended.split('\n').filter_map(parse_entry).collect();
    let count = entries.len();
    entries.extend(parse_entry(cut_off));
    let zeros = "0".repeat(64);
    let mut kept = String::with_capacity(text.len());
    let mut last_new: Option<&str> = None;
    let mut out = String::new();
    for (i, mut entry) in entries.into_iter().enumerate() {
        // `--rewrite`: the old value of an entry is the new value of the
        // kept entry before it (null for the first), and that is the value
        // the reachability test sees.
        if flags.rewrite {
            entry.old = last_new.unwrap_or(&zeros[..entry.old.len()]);
        }
        let gone = prune(i, count, &entry);
        if flags.verbose {
            let verb = match gone {
                false => "keep",
                true if flags.would => "would prune",
                true => "prune",
            };
            out.push_str(&format!("{verb} {}\n", entry.message));
        }
        if gone {
            continue;
        }
        let Entry {
            old,
            new,
            ident,
            time,
            zone,
            message,
        } = &entry;
        kept.push_str(&format!("{old} {new} {ident} {time} {zone}\t{message}\n"));
        last_new = Some(entry.new);
    }
    Thinned {
        text: bytes(&kept),
        last: last_new.and_then(|hex| Oid::from_hex(hex).ok()),
        report: bytes(&out),
    }
}

/// `--updateref`: point a non-symbolic ref at the newest kept entry, unless it has moved
/// from `tip` meanwhile.
fn update_ref_to(refname: &str, tip: Tip, changed: &Changed) -> CliResult<()> {
    // A ref that is gone comes back.
    let old = match tip {
        Tip::At(tip) => Some(tip),
        Tip::Gone => None,
        Tip::Unreadable => return Ok(()),
    };
    let Some(last) = changed.last.filter(|last| Some(*last) != old) else {
        return Ok(());
    };
    if refname.starts_with("refs/") && !changed.grew {
        open_repo()?
            .refs_mut()
            .update(refname, &last, old.as_ref())?;
    }
    Ok(())
}

/// Every ref that has a log: `HEAD` and the files under `logs/refs/`.
fn refs_with_logs(repo: &Repository) -> Vec<String> {
    fn walk(dir: &std::path::Path, name: &str, out: &mut Vec<String>) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            let child = format!("{name}/{file}");
            // Git passes over links here.
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                walk(&e.path(), &child, out);
            } else if kind.is_file() && !file.ends_with(".lock") {
                out.push(child);
            }
        }
    }
    let mut out = Vec::new();
    if fs::symlink_metadata(log_path_for_ref(repo, "HEAD")).is_ok_and(|m| m.is_file()) {
        out.push("HEAD".to_string());
    }
    walk(
        &repo.common_dir().join("logs").join("refs"),
        "refs",
        &mut out,
    );
    out.sort();
    out
}

/// The ref whose log `name` means: the name itself, then the usual
/// `refs/`, `refs/tags/`, `refs/heads/`, `refs/remotes/` prefixes. A symbolic ref without a
/// log means the log of the ref that it names.
fn dwim_log(repo: &Repository, name: &str) -> Option<String> {
    if name.is_empty() || name.starts_with(['-', '/']) || name.contains("..") {
        return None;
    }
    [
        name.to_string(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
    ]
    .into_iter()
    .filter(|name| repo.refs().resolve(name).is_ok())
    .find_map(|name| {
        let has_log = |name: &String| {
            fs::symlink_metadata(log_path_for_ref(repo, name)).is_ok_and(|log| log.is_file())
        };
        let target = || reflog_reach::followed(repo, &name);
        Some(name.clone())
            .filter(has_log)
            .or_else(|| Some(target()).filter(has_log))
    })
}

/// Drop the entries of `refname` that are older than `cut` allows. A ref that is gone keeps
/// only what the limit for unreachable entries keeps.
fn expire_one(
    repo: &Repository,
    refname: &str,
    cut: Cutoffs,
    flags: Flags,
) -> CliResult<Result<Changed, Kept>> {
    let mut expiry = Expiry::new(repo, refname, cut);
    let changed = rewrite_log(repo, refname, flags, &mut expiry)?;
    if let Ok(changed) = &changed
        && flags.updateref
        && !flags.dry_run
    {
        update_ref_to(refname, expiry.tip, changed)?;
    }
    Ok(changed)
}

/// [`expire_one`], which says why a log stays as it is; whether nothing failed.
fn expire_or_say(repo: &Repository, refname: &str, cut: Cutoffs, flags: Flags) -> CliResult<bool> {
    let changed = expire_one(repo, refname, cut, flags)?;
    Ok(changed.map_or_else(|kept| kept.report(), |_| true))
}

/// The limits of `gc.reflogExpire` and `gc.reflogExpireUnreachable`, and those of each
/// `gc.<pattern>` in the order in which the patterns first appear.
struct Limits {
    plain: Cutoffs,
    patterns: Vec<(String, Cutoffs)>,
}

impl Limits {
    /// The limits in the configuration. Every value is read, whether it is used or not,
    /// and one that is no time is an error, as in git.
    fn configured(repo: &Repository) -> CliResult<Self> {
        let default = |days: &str| expiry_time(days).unwrap_or(0);
        let mut limits = Self {
            plain: Cutoffs {
                total: default("90.days.ago"),
                unreachable: default("30.days.ago"),
            },
            patterns: Vec::new(),
        };
        let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
        for entry in config.entries() {
            let Some((name, key)) = entry.key.rsplit_once('.') else {
                continue;
            };
            let section = name.split_once('.').map_or(name, |(section, _)| section);
            let is_total = key.eq_ignore_ascii_case("reflogexpire");
            if !section.eq_ignore_ascii_case("gc")
                || !is_total && !key.eq_ignore_ascii_case("reflogexpireunreachable")
            {
                continue;
            }
            let time = config_time(entry)?;
            let cutoffs = match name.split_once('.') {
                None => &mut limits.plain,
                Some((_, pattern)) => limits.of_pattern(pattern),
            };
            if is_total {
                cutoffs.total = time;
            } else {
                cutoffs.unreachable = time;
            }
        }
        Ok(limits)
    }

    fn of_pattern(&mut self, pattern: &str) -> &mut Cutoffs {
        let known = self.patterns.iter().position(|(name, _)| name == pattern);
        let at = known.unwrap_or_else(|| {
            // The key that a pattern does not have means "never", not the default.
            self.patterns.push((pattern.to_string(), Cutoffs::NEVER));
            self.patterns.len() - 1
        });
        &mut self.patterns[at].1
    }

    /// The limits for `refname`: those of the first pattern that matches, "never" for the
    /// stash, else the plain ones.
    fn of_ref(&self, refname: &str) -> Cutoffs {
        let matching = self.patterns.iter().find(|(pattern, _)| {
            crate::cmd::ls_remote::glob_match(pattern.as_bytes(), refname.as_bytes())
        });
        match matching {
            Some((_, cutoffs)) => *cutoffs,
            None if refname == "refs/stash" => Cutoffs::NEVER,
            None => self.plain,
        }
    }
}

fn config_time(entry: &arks_config::ConfigEntry) -> CliResult<i64> {
    let key = &entry.key;
    let why = match &entry.value {
        None => format!("missing value for '{key}'"),
        Some(value) => match expiry_time(value) {
            Some(time) => return Ok(time),
            None => format!("'{value}' for '{key}' is not a valid timestamp"),
        },
    };
    let place = match &entry.origin {
        Some(file) => {
            // Resolved, since Windows may have given a short name (`RUNNER~1`).
            let here = std::env::current_dir().and_then(std::fs::canonicalize).ok();
            let file = reflog_reach::shown_below(here.as_deref(), file);
            format!("bad config variable '{key}' in file '{file}'")
        }
        None => format!("unable to parse '{key}' from command-line config"),
    };
    Err(CliError::Exit(128, format!("error: {why}\nfatal: {place}")))
}

/// The time that `value` stands for: 0 for "never", the largest number for "now". An age
/// counts with and without "ago" (`45.days`).
fn expiry_time(value: &str) -> Option<i64> {
    crate::cmd::config::expiry_date(value)
        .or_else(|| crate::cmd::revwalk::reflog_selector_time(value))
        .or_else(|| crate::cmd::config::expiry_date(&format!("{value}.ago")))
}

/// `gc`: expire every reflog, unless both plain limits are "never"; git does not look at
/// the patterns then either.
pub(crate) fn expire_for_gc(repo: &Repository) -> CliResult<()> {
    let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let is_never = |key: &str| -> CliResult<bool> {
        let entry = config.entries().iter().rev().find(|entry| entry.key == key);
        let Some(value) = entry.and_then(|entry| entry.value.as_deref()) else {
            return Ok(false);
        };
        expiry_time(value)
            .map(|time| time == 0)
            .ok_or_else(|| CliError::fatal(format!("failed to parse '{key}' value '{value}'")))
    };
    if is_never("gc.reflogexpire")? && is_never("gc.reflogexpireunreachable")? {
        return Ok(());
    }
    let limits = Limits::configured(repo).map_err(|e| match e {
        CliError::Exit(code, text) => {
            CliError::Exit(code, format!("{text}\nfatal: failed to run reflog"))
        }
        e => e,
    })?;
    reflog_reach::check_refs(repo)?;
    let mut fine = true;
    for refname in refs_with_logs(repo) {
        fine &= expire_or_say(repo, &refname, limits.of_ref(&refname), Flags::default())?;
    }
    match fine {
        true => Ok(()),
        false => Err(CliError::fatal("failed to run reflog")),
    }
}

const EXPIRE_USAGE: &str =
    "usage: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]
                         [--rewrite] [--updateref] [--stale-fix]
                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]
";

const DELETE_USAGE: &str = "usage: git reflog delete [--rewrite] [--updateref]
                         [--dry-run | -n] [--verbose] <ref>@{<specifier>}...
";

const OPTIONS: &str = "
    --[no-]dry-run        do not actually prune any entries
    --[no-]rewrite        rewrite the old SHA1 with the new SHA1 of the entry that now precedes it
    --[no-]updateref      update the reference to the value of the top reflog entry
    --[no-]verbose        print extra information on screen
";

const EXPIRE_OPTIONS: &str = "    --expire <timestamp>  prune entries older than the specified time
    --expire-unreachable <timestamp>
                          prune entries older than <time> that are not reachable from the current tip of the branch
    --[no-]stale-fix      prune any reflog entries that point to broken commits
    --[no-]all            process the reflogs of all references
    --[no-]single-worktree
                          limits processing to reflogs from the current worktree only
";

/// The error for an option that is not known, status 129. Git's usage names `-n`, which it
/// does not take.
fn unknown_option(arg: &str, usage: &str, more: &str) -> CliError {
    let what = match arg.strip_prefix("--") {
        Some(option) => format!("unknown option `{option}'"),
        None => {
            let switch = arg.chars().nth(1).unwrap_or('-');
            format!("unknown switch `{switch}'")
        }
    };
    CliError::Exit(129, format!("error: {what}\n{usage}{OPTIONS}{more}"))
}

fn parse_cutoff(option: &str, value: &str) -> CliResult<i64> {
    expiry_time(value).ok_or_else(|| {
        CliError::fatal(format!("invalid timestamp '{value}' given to '--{option}'"))
    })
}

fn flag(flags: &mut Flags, arg: &str) -> bool {
    match arg {
        "--dry-run" => flags.dry_run = true,
        "--verbose" => flags.verbose = true,
        "--rewrite" => flags.rewrite = true,
        "--updateref" => flags.updateref = true,
        _ => return false,
    }
    true
}

pub(crate) fn cmd_expire(args: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let limits = Limits::configured(&repo)?;
    let mut total = None;
    let mut unreachable = None;
    let mut flags = Flags::default();
    let mut all = false;
    let mut names: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        let mut value_of = |option: &str| -> Option<CliResult<String>> {
            if let Some(v) = a
                .strip_prefix("--")
                .and_then(|r| r.strip_prefix(option))
                .and_then(|r| r.strip_prefix('='))
            {
                return Some(Ok(v.to_string()));
            }
            if a.strip_prefix("--") != Some(option) {
                return None;
            }
            let v = args.get(i).cloned();
            i += 1;
            Some(v.ok_or_else(|| {
                CliError::Exit(129, format!("error: option `{option}' requires a value"))
            }))
        };
        if let Some(v) = value_of("expire-unreachable") {
            unreachable = Some(parse_cutoff("expire-unreachable", &v?)?);
        } else if let Some(v) = value_of("expire") {
            total = Some(parse_cutoff("expire", &v?)?);
        } else if a == "--all" {
            all = true;
        } else if a == "--single-worktree" || a == "--stale-fix" || flag(&mut flags, a) {
            // `--stale-fix` only matters for logs written before Git 1.5.
        } else if a.starts_with('-') && a != "-" {
            return Err(unknown_option(a, EXPIRE_USAGE, EXPIRE_OPTIONS));
        } else {
            names.push(a);
        }
    }
    reflog_reach::check_refs(&repo)?;
    let mut failed = false;
    let mut targets: Vec<String> = Vec::new();
    if all {
        targets = refs_with_logs(&repo);
    }
    let from_all = targets.len();
    for name in names {
        match dwim_log(&repo, name) {
            Some(r) => targets.push(r),
            None => {
                eprintln!("error: {name} points nowhere!");
                failed = true;
            }
        }
    }
    for (i, refname) in targets.into_iter().enumerate() {
        flags.would = flags.dry_run && i < from_all;
        let configured = limits.of_ref(&refname);
        let cut = Cutoffs {
            total: total.unwrap_or(configured.total),
            unreachable: unreachable.unwrap_or(configured.unreachable),
        };
        failed |= !expire_or_say(&repo, &refname, cut, flags)?;
    }
    if failed {
        return Err(CliError::Exit(255, String::new()));
    }
    Ok(())
}

pub(crate) fn cmd_delete(args: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let mut flags = Flags::default();
    let mut specs: Vec<&str> = Vec::new();
    for a in args {
        if a.starts_with('-') && a != "-" && !flag(&mut flags, a) {
            return Err(unknown_option(a, DELETE_USAGE, ""));
        } else if !a.starts_with('-') || a == "-" {
            specs.push(a.as_str());
        }
    }
    let fail = |msg: String| CliError::Exit(255, format!("error: {msg}"));
    if specs.is_empty() {
        return Err(fail("no reflog specified to delete".into()));
    }
    reflog_reach::check_refs(&repo)?;
    flags.would = flags.dry_run;
    let mut failed = false;
    for spec in specs {
        let Some((name, index)) = spec.strip_suffix('}').and_then(|s| s.split_once("@{")) else {
            return Err(fail(format!("not a reflog: {spec}")));
        };
        let Some(refname) = dwim_log(&repo, name) else {
            eprintln!("error: no reflog for '{spec}'");
            failed = true;
            continue;
        };
        let Ok(nth) = index.parse::<usize>() else {
            return Err(fail(format!(
                "reflog delete takes <ref>@{{<n>}}, not a date: {spec}"
            )));
        };
        // `@{0}` is the newest entry, the last whole line of the log.
        let mut nth = Nth {
            repo: &repo,
            refname: &refname,
            nth,
            tip: Tip::Gone,
        };
        let changed = rewrite_log(&repo, &refname, flags, &mut nth)?;
        match changed {
            Ok(changed) if flags.updateref && !flags.dry_run => {
                update_ref_to(&refname, nth.tip, &changed)?;
            }
            Ok(_) => {}
            Err(kept) => failed |= !kept.report() || matches!(kept, Kept::Busy(_)),
        }
    }
    if failed {
        return Err(CliError::Exit(255, String::new()));
    }
    Ok(())
}

pub(crate) fn cmd_exists(args: &[String]) -> CliResult<()> {
    let [name] = args else {
        return Err(CliError::Exit(129, "usage: git reflog exists <ref>".into()));
    };
    if name.starts_with(['-', '/']) || name.contains("..") {
        return Err(CliError::fatal(format!("invalid ref format: {name}")));
    }
    let repo = open_repo()?;
    if log_path_for_ref(&repo, name).is_file() {
        Ok(())
    } else {
        Err(CliError::Exit(1, String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::RawObject;
    use arks_store::ObjectStore as _;

    const NAME: &str = "refs/heads/x";

    /// An expiry beside a program that moves the ref, after each of the first looks, to a
    /// commit for which an entry goes.
    struct Beside<'a> {
        expiry: Expiry<'a>,
        moves: std::slice::Iter<'a, String>,
        looks: usize,
    }

    impl Choice for Beside<'_> {
        fn look(&mut self) -> Result<(), Kept> {
            self.looks += 1;
            self.expiry.look()
        }

        fn goes(&mut self, i: usize, count: usize, entry: &Entry<'_>) -> bool {
            self.expiry.goes(i, count, entry)
        }

        fn still_right(&mut self) -> bool {
            if let Some(id) = self.moves.next() {
                let file = self.expiry.repo.git_dir().join(NAME);
                fs::write(file, format!("{id}\n")).unwrap();
            }
            self.expiry.still_right()
        }
    }

    /// How often such an expiry looks, how many of eight entries it leaves, and how it ends.
    fn expire_beside(moves: usize) -> (usize, usize, Result<(), bool>) {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["objects", "refs/heads", "logs/refs/heads"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        fs::write(dir.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(dir.path()).unwrap();
        let format = repo.object_format();
        let mut put = |kind, text: String| {
            let object = RawObject::new(kind, text.into_bytes());
            repo.store_mut().put(format, &object).unwrap().to_hex()
        };
        let tree = put(arks_object::ObjectKind::Tree, String::new());
        let who = "a <a@example.com> 1600000000 +0000";
        let ids: Vec<String> = (0..8)
            .map(|n| {
                let text = format!("tree {tree}\nauthor {who}\ncommitter {who}\n\n{n}\n");
                put(arks_object::ObjectKind::Commit, text)
            })
            .collect();
        fs::write(dir.path().join(NAME), format!("{}\n", ids[0])).unwrap();
        let line = |id: &String| format!("{id} {id} {who}\tx\n");
        let log = dir.path().join("logs").join(NAME);
        fs::write(&log, ids.iter().map(line).collect::<String>()).unwrap();
        let cut = Cutoffs {
            total: 0,
            unreachable: i64::MAX,
        };
        let mut beside = Beside {
            expiry: Expiry::new(&repo, NAME, cut),
            moves: ids[1..=moves].iter(),
            looks: 0,
        };
        let end = rewrite_log(&repo, NAME, Flags::default(), &mut beside).unwrap();
        let left = fs::read_to_string(&log).unwrap().lines().count();
        let end = end.map(drop).map_err(|kept| kept.report());
        (beside.looks, left, end)
    }

    #[test]
    fn a_log_that_cannot_be_expired_in_peace_stays_whole_without_a_failure() {
        assert_eq!(expire_beside(0), (1, 1, Ok(())));
        // What was reachable at any time stays.
        assert_eq!(expire_beside(1), (2, 2, Ok(())));
        assert_eq!(expire_beside(4), (5, 5, Ok(())));
        assert_eq!(expire_beside(5), (5, 8, Err(true)));
    }
}
