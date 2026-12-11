//! `git reflog expire`, `git reflog delete` and `git reflog exists`.
//!
//! An entry is pruned when it is older than the `--expire` cutoff, or older
//! than the `--expire-unreachable` cutoff and not reachable from the current
//! tip of its ref (for `HEAD`: from any ref). The log is rewritten under its
//! `logs/<ref>.lock`; a lock that is already held refuses the run (MISC-014).
//!
//! Cite: <https://git-scm.com/docs/git-reflog>, `gc.reflogExpire` and
//! `gc.reflogExpireUnreachable` in <https://git-scm.com/docs/git-config>.

use crate::error::{CliError, CliResult};
use crate::reflog::{log_path_for_ref, reflog_lock_path, refuse_if_reflog_locked};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::io::Write;

/// The fields of one reflog line that pruning looks at.
struct Entry<'a> {
    raw: &'a str,
    old: &'a str,
    new: &'a str,
    time: i64,
    message: &'a str,
}

fn parse_entry(raw: &str) -> Option<Entry<'_>> {
    let (head, message) = raw.split_once('\t').unwrap_or((raw, ""));
    let mut it = head.splitn(3, ' ');
    let old = it.next()?;
    let new = it.next()?;
    let ident = it.next()?;
    let time = ident[ident.rfind('>')? + 1..]
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(Entry {
        raw,
        old,
        new,
        time,
        message,
    })
}

/// What one run does besides choosing entries.
#[derive(Default, Clone, Copy)]
struct Flags {
    dry_run: bool,
    verbose: bool,
    rewrite: bool,
    updateref: bool,
}

/// Cutoffs in Unix seconds: `0` never expires, `i64::MAX` expires everything.
#[derive(Clone, Copy)]
struct Cutoffs {
    total: i64,
    unreachable: i64,
}

/// Commits reachable from the tips that keep the entries of `refname`
/// alive: the ref itself, or every ref for `HEAD`. `None` when a ref other
/// than `HEAD` has no commit tip (every entry older than the unreachable
/// cutoff then goes).
fn reachable_from_tips(repo: &Repository, refname: &str) -> Option<HashSet<Oid>> {
    let mut tips: Vec<Oid> = Vec::new();
    if refname == "HEAD" {
        // The tips of every ref; a detached `HEAD` itself is not one of them.
        if let Ok(refs) = repo.refs().list_refs("refs/") {
            tips.extend(refs.into_iter().map(|(_, oid)| oid));
        }
    } else {
        tips.extend(repo.refs().resolve(refname).ok());
    }
    let mut set = HashSet::new();
    let mut any = false;
    for tip in tips {
        let Ok(commit) = crate::cmd::shared::peel_tags(repo, &tip) else {
            continue;
        };
        if !is_commit(repo, &commit) || set.contains(&commit) {
            any |= set.contains(&commit);
            continue;
        }
        if let Ok(reach) = crate::cmd::shared::is_ancestor_set(repo, commit) {
            set.extend(reach);
            any = true;
        }
    }
    (any || refname == "HEAD").then_some(set)
}

fn is_commit(repo: &Repository, oid: &Oid) -> bool {
    repo.get_object(oid)
        .is_ok_and(|o| o.kind == arks_object::ObjectKind::Commit)
}

/// Git keeps an entry whose side is the null id or not a commit.
fn unreachable(repo: &Repository, reach: &HashSet<Oid>, hex: &str) -> bool {
    if hex.bytes().all(|b| b == b'0') {
        return false;
    }
    let Ok(oid) = Oid::from_hex(hex) else {
        return false;
    };
    is_commit(repo, &oid) && !reach.contains(&oid)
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
    let text = fs::read_to_string(&path)?;
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = String::with_capacity(text.len());
    let mut last_new: Option<&str> = None;
    let mut out = String::new();
    for (i, raw) in lines.iter().enumerate() {
        let Some(entry) = parse_entry(raw) else {
            // A line that does not parse is not ours to drop.
            kept.push_str(raw);
            kept.push('\n');
            continue;
        };
        // `--rewrite`: the old value of an entry is the new value of the
        // kept entry before it (null for the first), and that is the value
        // the reachability test sees.
        let zero = "0".repeat(entry.old.len());
        let old = if flags.rewrite {
            last_new.unwrap_or(&zero)
        } else {
            entry.old
        };
        let seen = Entry {
            raw: entry.raw,
            old,
            new: entry.new,
            time: entry.time,
            message: entry.message,
        };
        let gone = prune(i, lines.len(), &seen);
        if flags.verbose {
            let verb = if gone { "prune" } else { "keep" };
            out.push_str(&format!("{verb} {}\n", entry.message));
        }
        if gone {
            continue;
        }
        kept.push_str(old);
        kept.push_str(&entry.raw[entry.old.len()..]);
        kept.push('\n');
        last_new = Some(entry.new);
    }
    print!("{out}");
    if !flags.dry_run && kept != text {
        let lock = reflog_lock_path(repo, refname);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)?;
        let written = f.write_all(kept.as_bytes()).and_then(|()| f.sync_all());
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
    .find(|c| log_path_for_ref(repo, c).is_file())
}

fn expire_one(
    repo: &Repository,
    refname: &str,
    cut: Cutoffs,
    flags: Flags,
) -> CliResult<Option<Oid>> {
    // Reachability is only worked out when an entry falls between the cutoffs.
    let mut reach: Option<Option<HashSet<Oid>>> = None;
    rewrite_log(repo, refname, flags, |_, _, e| {
        if e.time < cut.total {
            return true;
        }
        if e.time >= cut.unreachable {
            return false;
        }
        match reach.get_or_insert_with(|| reachable_from_tips(repo, refname)) {
            None => true,
            Some(set) => unreachable(repo, set, e.old) || unreachable(repo, set, e.new),
        }
    })
}

/// The cutoffs of `gc.reflogExpire` (90 days) and
/// `gc.reflogExpireUnreachable` (30 days).
fn configured_cutoffs(repo: &Repository) -> Cutoffs {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let get = |key: &str, default: &str| {
        cfg.get(key)
            .and_then(|v| crate::cmd::config::expiry_date(&v))
            .or_else(|| crate::cmd::config::expiry_date(default))
            .unwrap_or(0)
    };
    Cutoffs {
        total: get("gc.reflogexpire", "90.days.ago"),
        unreachable: get("gc.reflogexpireunreachable", "30.days.ago"),
    }
}

/// `refs/stash` never expires unless a cutoff was given on the command line.
fn cutoffs_for(refname: &str, base: Cutoffs, explicit: (bool, bool)) -> Cutoffs {
    if refname != "refs/stash" {
        return base;
    }
    Cutoffs {
        total: if explicit.0 { base.total } else { 0 },
        unreachable: if explicit.1 { base.unreachable } else { 0 },
    }
}

/// The reflog step of `gc`: `reflog expire --all` with the configured cutoffs.
pub(crate) fn expire_for_gc(repo: &Repository) -> CliResult<()> {
    let base = configured_cutoffs(repo);
    for refname in refs_with_logs(repo) {
        let cut = cutoffs_for(&refname, base, (false, false));
        expire_one(repo, &refname, cut, Flags::default())?;
    }
    Ok(())
}

const EXPIRE_USAGE: &str = "usage: git reflog expire [--expire=<time>] [--expire-unreachable=<time>]\n                         [--rewrite] [--updateref] [--stale-fix]\n                         [--dry-run | -n] [--verbose] [--all [--single-worktree] | <refs>...]";

fn parse_cutoff(option: &str, value: &str) -> CliResult<i64> {
    crate::cmd::config::expiry_date(value).ok_or_else(|| {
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
    let mut cut = configured_cutoffs(&repo);
    let mut explicit = (false, false);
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
            cut.unreachable = parse_cutoff("expire-unreachable", &v?)?;
            explicit.1 = true;
        } else if let Some(v) = value_of("expire") {
            cut.total = parse_cutoff("expire", &v?)?;
            explicit.0 = true;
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
    for name in names {
        match dwim_log(&repo, name) {
            Some(r) => targets.push(r),
            None => {
                eprintln!("error: reflog could not be found: '{name}'");
                failed = true;
            }
        }
    }
    for refname in targets {
        let tip = expire_one(&repo, &refname, cutoffs_for(&refname, cut, explicit), flags)?;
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
    for spec in specs {
        let Some((name, index)) = spec.strip_suffix('}').and_then(|s| s.split_once("@{")) else {
            return Err(fail(format!("not a reflog: {spec}")));
        };
        let name = if name.is_empty() { "HEAD" } else { name };
        let Some(refname) = dwim_log(&repo, name) else {
            return Err(fail(format!("no reflog for '{spec}'")));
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
