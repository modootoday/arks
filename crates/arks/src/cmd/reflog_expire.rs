//! `git reflog expire`, `git reflog delete` and `git reflog exists`.
//!
//! An entry is pruned when it is older than the `--expire` cutoff, or older
//! than the `--expire-unreachable` cutoff and not reachable from the current
//! tip of its ref (for `HEAD`: from any ref). The log is rewritten under its
//! `logs/<ref>.lock`; a lock that is already held refuses the run (MISC-014).
//!
//! Cite: <https://git-scm.com/docs/git-reflog>, `gc.reflogExpire`,
//! `gc.reflogExpireUnreachable` and both keys of `gc.<pattern>` in
//! <https://git-scm.com/docs/git-config>.

use crate::error::{CliError, CliResult};
use crate::reflog::{log_path_for_ref, reflog_lock_path, refuse_if_reflog_locked};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::io::Write;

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

/// The commits that entries of `refname` may name without being unreachable: the history
/// of its tip, or for `HEAD` that of every ref (git does not count a detached `HEAD`).
/// Empty for a ref that does not name a commit; then only the tip object itself is left.
fn reachable_from_tips(repo: &Repository, refname: &str) -> HashSet<Oid> {
    let mut reach = HashSet::new();
    if refname == "HEAD" {
        for (_, oid) in repo.refs().list_refs("refs/").unwrap_or_default() {
            if let Ok(commit) = crate::cmd::shared::peel_tags(repo, &oid) {
                add_history(repo, commit, &mut reach);
            }
        }
    } else if let Ok(tip) = repo.refs().resolve(refname) {
        if is_commit(repo, &tip) {
            add_history(repo, tip, &mut reach);
        } else {
            eprintln!("error: Object {tip} not a commit");
            reach.insert(tip);
        }
    }
    reach
}

/// Add `tip` and its history to `reach`, as far as the commits can be read.
fn add_history(repo: &Repository, tip: Oid, reach: &mut HashSet<Oid>) {
    if reach.contains(&tip) || !is_commit(repo, &tip) {
        return;
    }
    if let Ok(history) = crate::cmd::shared::is_ancestor_set(repo, tip) {
        reach.extend(history);
        return;
    }
    let mut todo = vec![tip];
    while let Some(oid) = todo.pop() {
        if let Some(parents) = parents_of(repo, &oid)
            && reach.insert(oid)
        {
            todo.extend(parents);
        }
    }
}

fn parents_of(repo: &Repository, oid: &Oid) -> Option<Vec<Oid>> {
    let object = repo.get_object(oid).ok()?;
    let commit = (object.kind == arks_object::ObjectKind::Commit)
        .then(|| arks_object::Commit::decode(&object.payload).ok())??;
    Some(commit.parents)
}

fn is_commit(repo: &Repository, oid: &Oid) -> bool {
    repo.get_object(oid)
        .is_ok_and(|o| o.kind == arks_object::ObjectKind::Commit)
}

/// Whether the id `hex` names a commit, or a tag of one, outside of `reach`. An id of
/// zeros, a missing object and any other kind of object do not count as unreachable.
fn unreachable(repo: &Repository, reach: &HashSet<Oid>, hex: &str) -> bool {
    let Ok(oid) = Oid::from_hex(hex) else {
        return false;
    };
    if reach.contains(&oid) {
        return false;
    }
    crate::cmd::shared::peel_tags(repo, &oid)
        .is_ok_and(|oid| is_commit(repo, &oid) && !reach.contains(&oid))
}

/// Rewrite the log of `refname`, dropping the entries `prune` selects.
/// Returns the object name the newest kept entry points at.
fn rewrite_log(
    repo: &Repository,
    refname: &str,
    flags: Flags,
    mut prune: impl FnMut(usize, usize, &Entry<'_>) -> bool,
) -> CliResult<Option<Oid>> {
    if let Err(CliError::Msg(m)) = refuse_if_reflog_locked(repo, refname) {
        return Err(CliError::Msg(format!(
            "{m}; MISC-014 — reflog expire under logs lock refuse (no concurrent expire dialect)"
        )));
    }
    let path = log_path_for_ref(repo, refname);
    // A message may be in any encoding: one `char` stands for one byte, there and back.
    let text: String = fs::read(&path)?.into_iter().map(char::from).collect();
    let bytes = |text: &str| text.chars().map(|c| c as u8).collect::<Vec<u8>>();
    // Git counts and writes only the lines it can read.
    let entries: Vec<Entry<'_>> = text.split('\n').filter_map(parse_entry).collect();
    let count = entries.len();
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
    std::io::stdout().write_all(&bytes(&out))?;
    if !flags.dry_run && kept != text {
        let lock = reflog_lock_path(repo, refname);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        let written = f.write_all(&bytes(&kept)).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written.and_then(|()| fs::rename(&lock, &path)) {
            let _ = fs::remove_file(&lock);
            return Err(e.into());
        }
    }
    Ok(last_new.and_then(|hex| Oid::from_hex(hex).ok()))
}

/// `--updateref`: point a non-symbolic ref at the newest kept entry.
fn update_ref_to(refname: &str, tip: Option<Oid>) -> CliResult<()> {
    let Some(tip) = tip else {
        return Ok(());
    };
    if !refname.starts_with("refs/") {
        return Ok(());
    }
    let mut repo = open_repo()?;
    if repo.refs().resolve(refname).ok() != Some(tip) {
        repo.refs_mut().update(refname, &tip, None)?;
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
            let path = e.path();
            if path.is_dir() {
                walk(&path, &child, out);
            } else if !file.ends_with(".lock") {
                out.push(child);
            }
        }
    }
    let mut out = Vec::new();
    if log_path_for_ref(repo, "HEAD").is_file() {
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
/// `refs/`, `refs/tags/`, `refs/heads/`, `refs/remotes/` prefixes.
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
    .find(|c| log_path_for_ref(repo, c).is_file() && repo.refs().resolve(c).is_ok())
}

/// Drop the entries of `refname` that are older than `cut` allows, and name the id of the
/// last one left. A ref that is gone keeps only what the limit for unreachable entries
/// keeps.
fn expire_one(
    repo: &Repository,
    refname: &str,
    cut: Cutoffs,
    flags: Flags,
) -> CliResult<Option<Oid>> {
    let gone = refname != "HEAD" && repo.refs().resolve(refname).is_err();
    // Entries older than the other limit go anyway.
    let reach = if cut.unreachable > cut.total && !gone {
        reachable_from_tips(repo, refname)
    } else {
        HashSet::new()
    };
    rewrite_log(repo, refname, flags, |_, _, entry| {
        entry.time < cut.total
            || entry.time < cut.unreachable
                && (gone
                    || unreachable(repo, &reach, entry.old)
                    || unreachable(repo, &reach, entry.new))
    })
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
            let here = std::env::current_dir().unwrap_or_default();
            let file = file.strip_prefix(&here).unwrap_or(file);
            let file = file.display().to_string();
            let file = file.replace(std::path::MAIN_SEPARATOR, "/");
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
    for refname in refs_with_logs(repo) {
        expire_one(repo, &refname, limits.of_ref(&refname), Flags::default())?;
    }
    Ok(())
}

const EXPIRE_USAGE: &str = "usage: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]\n                         [--rewrite] [--updateref] [--stale-fix]\n                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]";

fn parse_cutoff(option: &str, value: &str) -> CliResult<i64> {
    expiry_time(value).ok_or_else(|| {
        CliError::fatal(format!("invalid timestamp '{value}' given to '--{option}'"))
    })
}

fn flag(flags: &mut Flags, arg: &str) -> bool {
    match arg {
        "-n" | "--dry-run" => flags.dry_run = true,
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
            return Err(CliError::Exit(
                129,
                format!(
                    "error: unknown option `{}'\n{EXPIRE_USAGE}",
                    a.trim_start_matches('-')
                ),
            ));
        } else {
            names.push(a);
        }
    }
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
        let tip = expire_one(&repo, &refname, cut, flags)?;
        if flags.updateref && !flags.dry_run {
            update_ref_to(&refname, tip)?;
        }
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
        if !flag(&mut flags, a) {
            specs.push(a.as_str());
        }
    }
    let fail = |msg: String| CliError::Exit(255, format!("error: {msg}"));
    if specs.is_empty() {
        return Err(fail("no reflog specified to delete".into()));
    }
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
        // `@{0}` is the newest entry, the last line of the log.
        let tip = rewrite_log(&repo, &refname, flags, |i, len, _| len - 1 - i == nth)?;
        if flags.updateref && !flags.dry_run {
            update_ref_to(&refname, tip)?;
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
