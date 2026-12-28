//! `log -g` / `reflog show`: the entries of one or more reflogs, newest first.
//!
//! Several logs are merged by the time of their entries. An entry is named by its place
//! in its log (`main@{2}`) or by its time: after an explicit `--date`, and for a log that
//! was asked for as `<ref>@{<date>}`. `<ref>@{<n>}` always counts.
//!
//! Cite: <https://git-scm.com/docs/git-log> (`--walk-reflogs`, `%gd`),
//! <https://git-scm.com/docs/git-reflog>, <https://git-scm.com/docs/gitrevisions>
//! (`<refname>@{<n>}`, `<refname>@{<date>}`).

use crate::cmd::date_spec::DateStyle;
use crate::cmd::log_format::read_commit;
use crate::cmd::revwalk::{RevOpts, Walked, compile, message_filter, select_refs, touches_specs};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::path::PathBuf;

/// What `log -g` shows of a reflog entry besides its commit.
#[derive(Clone, Debug)]
pub struct ReflogLine {
    /// `refs/heads/main@{0}`, with the ref as it was asked for (`%gD`).
    pub selector: String,
    /// `main@{0}` (`%gd`).
    pub short_selector: String,
    pub message: String,
    pub who: Signature,
}

/// An option that needs the whole history cannot go with `-g`.
pub fn refuse_history_limits() -> CliError {
    CliError::fatal("cannot combine --walk-reflogs with history-limiting options")
}

struct Entry {
    new: Oid,
    /// There was no value before it.
    is_creation: bool,
    who: Signature,
    message: String,
}

/// One reflog that is walked.
struct Source {
    /// The ref as it is shown.
    name: String,
    short: String,
    /// Newest first.
    entries: Vec<Entry>,
    /// The next entry.
    at: usize,
    by_date: bool,
}

impl Source {
    fn time(&self) -> Option<i64> {
        self.entries.get(self.at).map(|entry| entry.who.timestamp)
    }

    /// The next entry with the names it has at its place.
    fn take(&mut self, date: &DateStyle) -> (Oid, ReflogLine) {
        let entry = &self.entries[self.at];
        let place = if self.by_date {
            date.format(&entry.who)
        } else {
            self.at.to_string()
        };
        self.at += 1;
        let line = ReflogLine {
            selector: format!("{}@{{{place}}}", self.name),
            short_selector: format!("{}@{{{place}}}", self.short),
            message: entry.message.clone(),
            who: entry.who.clone(),
        };
        (entry.new, line)
    }
}

/// The entries that `o` selects, newest first. `date` is the format of the times in the
/// names, and `named_by_date` says that `--date` was given.
pub fn walk(
    repo: &Repository,
    o: &RevOpts,
    date: &DateStyle,
    named_by_date: bool,
) -> CliResult<Vec<Walked>> {
    if o.reverse {
        return Err(CliError::fatal(
            "options '--reverse' and '--walk-reflogs' cannot be used together",
        ));
    }
    if o.order.is_some()
        || o.cherry_pick
        || o.cherry_mark
        || o.simplify_merges
        || o.ancestry_path.is_some()
    {
        return Err(refuse_history_limits());
    }
    let mut sources = Vec::new();
    for rev in &o.revs {
        add_sources(repo, rev, named_by_date, &mut sources)?;
    }
    if o.revs.is_empty() {
        if repo.head_oid().is_err() {
            crate::cmd::unreadable_refs::refuse_history(repo)?;
            return Err(CliError::fatal(format!(
                "your current branch '{}' does not have any commits yet",
                crate::reflog::head_label(repo)
            )));
        }
        sources.push(source(repo, "HEAD", "HEAD", named_by_date));
    }
    let wanted_commit = message_filter(o);
    let wanted_message: Vec<_> = o.grep_reflog.iter().map(|p| compile(p, o)).collect();
    let mut skip = o.skip;
    let limit = o.max_count.unwrap_or(usize::MAX);
    let mut commits: HashMap<Oid, Commit> = HashMap::new();
    let mut out = Vec::new();
    while out.len() < limit {
        // The newest of the next entries; of equal ones that of the log named first.
        let newest = sources.iter().filter_map(Source::time).max();
        let Some(source) = newest.and_then(|t| sources.iter_mut().find(|s| s.time() == Some(t)))
        else {
            break;
        };
        let (oid, line) = source.take(date);
        let time = line.who.timestamp;
        if o.since.is_some_and(|since| time < since) || o.until.is_some_and(|until| time > until) {
            continue;
        }
        let message = line.message.as_bytes();
        if !wanted_message.is_empty() && !wanted_message.iter().any(|re| re.is_match(message)) {
            continue;
        }
        // Logs name the same commits again and again.
        let commit = match commits.get(&oid) {
            Some(commit) => Commit::clone(commit),
            None => match read_commit(repo, &oid) {
                Ok(commit) => commits.entry(oid).or_insert(commit).clone(),
                Err(_) => continue,
            },
        };
        let parents = commit.parents.len();
        if o.min_parents.is_some_and(|min| parents < min)
            || o.max_parents.is_some_and(|max| parents > max)
            || !wanted_commit(&commit)
            || !touches_specs(repo, o, &commit)?
        {
            continue;
        }
        if skip > 0 {
            skip -= 1;
            continue;
        }
        out.push(Walked {
            oid,
            parents: commit.parents.clone(),
            commit,
            side: o.left_right.then_some('>'),
            boundary: false,
            same: false,
            lanes: Vec::new(),
            reflog: Some(line),
        });
    }
    Ok(out)
}

/// The logs that a revision argument names. A revision that is no ref has none.
fn add_sources(
    repo: &Repository,
    rev: &str,
    named_by_date: bool,
    out: &mut Vec<Source>,
) -> CliResult<()> {
    if let Some(code) = rev.strip_prefix('\0') {
        // `--branches`, `--tags` and `--remotes` show the names below their directory.
        let directory = code
            .strip_prefix("prefix\u{1}")
            .and_then(|rest| rest.split_once('\u{1}'))
            .map_or("", |(directory, _)| directory);
        for full in select_refs(repo, code)? {
            let name = full.strip_prefix(directory).unwrap_or(&full);
            out.push(source(repo, &full, name, named_by_date));
        }
        return Ok(());
    }
    if rev.starts_with('^') || rev.contains("..") {
        let name = rev.trim_start_matches('^');
        let name = name.split("..").next().unwrap_or(name);
        return Err(CliError::fatal(format!("cannot walk reflogs for {name}")));
    }
    let selector = rev
        .split_once("@{")
        .and_then(|(base, rest)| Some((base, rest.split_once('}')?.0)));
    let Some((base, place)) = selector else {
        let name = if rev == "@" { "HEAD" } else { rev };
        match full_name(repo, name) {
            Some(full) => out.push(source(repo, &full, name, named_by_date)),
            None => {
                crate::cmd::shared::resolve_rev(repo, rev)?;
            }
        }
        return Ok(());
    };
    if base.is_empty()
        && let Some(n) = place.strip_prefix('-').and_then(|n| n.parse().ok())
        && let Some(branch) = earlier_branch(repo, n)
    {
        let full = full_name(repo, &branch).unwrap_or_else(|| branch.clone());
        out.push(source(repo, &full, &branch, named_by_date));
        return Ok(());
    }
    // `@{<place>}` is the log of the current branch.
    let name = match (base, repo.head_target()) {
        ("", Ok(arks_refs::RefTarget::Symbolic(branch))) => branch,
        ("" | "@", _) => "HEAD".to_string(),
        _ => base.to_string(),
    };
    let nth = place.parse::<usize>().ok().filter(|n| *n < 100_000_000);
    let time = match nth {
        Some(_) => None,
        None => place
            .parse()
            .ok()
            .or_else(|| crate::cmd::revwalk::reflog_selector_time(place)),
    };
    let Some(full) = full_name(repo, &name).filter(|_| nth.is_some() || time.is_some()) else {
        crate::cmd::shared::resolve_rev(repo, rev)?;
        return Ok(());
    };
    if !base.is_empty() && log_file(repo, &full).is_none() {
        return Err(CliError::Msg(format!("unknown revision: {rev}")));
    }
    let mut log = source(repo, &full, &name, nth.is_none());
    let shown = name.strip_prefix("refs/heads/").unwrap_or(&name);
    if let Some(entry) = nth.and_then(|n| log.entries.get(n))
        && repo.get_object(&entry.new).is_err()
    {
        return Err(CliError::fatal(format!("bad object {rev}")));
    }
    // An empty log of `HEAD` itself has no other value, whatever its branch has.
    let own = crate::reflog::log_path_for_ref(repo, &full);
    let own_is_empty = std::fs::metadata(own).is_ok_and(|file| file.len() == 0);
    let oldest = log.entries.last();
    let Some(oldest) = oldest.filter(|_| nth != Some(0) && !own_is_empty) else {
        return match nth {
            Some(0) => {
                out.push(log);
                Ok(())
            }
            _ => Err(CliError::fatal(format!("log for {full} is empty"))),
        };
    };
    if let Some(n) = nth {
        // The value before the oldest entry has a number, but no entry.
        let len = log.entries.len();
        if n >= len + usize::from(!oldest.is_creation) {
            return Err(CliError::fatal(format!(
                "log for '{shown}' only has {len} entries"
            )));
        }
        log.at = n;
    } else if let Some(time) = time {
        if time == 0 {
            let len = log.entries.len();
            return Err(CliError::fatal(format!(
                "log for '{shown}' only has {len} entries"
            )));
        }
        let older = log.entries.iter().position(|e| e.who.timestamp <= time);
        if older.is_none() {
            let first = crate::cmd::log_format::DateMode::Rfc2822.format(&oldest.who);
            eprintln!("warning: log for '{shown}' only goes back to {first}");
        }
        log.at = older.unwrap_or(log.entries.len());
    }
    out.push(log);
    Ok(())
}

fn source(repo: &Repository, full: &str, name: &str, by_date: bool) -> Source {
    // A tag or a remote branch that is named without its directory has its full name.
    let named_below = ["refs/tags/", "refs/remotes/"]
        .iter()
        .filter_map(|directory| full.strip_prefix(directory))
        .any(|rest| rest == name);
    let name = if named_below { full } else { name };
    Source {
        name: name.to_string(),
        short: short_name(repo, name),
        entries: read_entries(repo, full),
        at: 0,
        by_date,
    }
}

/// The log of a ref. A `HEAD` without entries of its own has the log of its branch.
fn log_file(repo: &Repository, full: &str) -> Option<PathBuf> {
    let path = crate::reflog::log_path_for_ref(repo, full);
    if full == "HEAD"
        && std::fs::metadata(&path).map_or(0, |file| file.len()) == 0
        && let Ok(arks_refs::RefTarget::Symbolic(branch)) = repo.head_target()
    {
        let path = crate::reflog::log_path_for_ref(repo, &branch);
        return Some(path).filter(|path| path.is_file());
    }
    Some(path).filter(|path| path.is_file())
}

/// The readable entries of a reflog, newest first.
fn read_entries(repo: &Repository, full: &str) -> Vec<Entry> {
    let path = log_file(repo, full);
    let bytes = path.and_then(|path| std::fs::read(path).ok());
    let bytes = bytes.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    let entry = |line: &str| {
        let (head, message) = line.split_once('\t').unwrap_or((line, ""));
        let mut fields = head.splitn(3, ' ');
        let old = fields.next()?;
        Some(Entry {
            is_creation: old.bytes().all(|b| b == b'0'),
            new: Oid::from_hex(fields.next()?).ok()?,
            who: Signature::parse_line(fields.next()?).ok()?,
            message: message.to_string(),
        })
    };
    text.lines().rev().filter_map(entry).collect()
}

/// The branch that was checked out `n` switches ago.
fn earlier_branch(repo: &Repository, n: usize) -> Option<String> {
    read_entries(repo, "HEAD")
        .iter()
        .filter_map(|entry| entry.message.strip_prefix("checkout: moving from "))
        .nth(n.checked_sub(1)?)
        .and_then(|names| names.split_once(" to "))
        .map(|(from, _)| from.to_string())
}

/// The ref that `name` means: the first in the order of gitrevisions that has a log, else
/// the first there is.
fn full_name(repo: &Repository, name: &str) -> Option<String> {
    if name == "HEAD" {
        return repo.head_oid().is_ok().then(|| name.to_string());
    }
    let mut refs = meanings(repo, name);
    let logged = refs.iter().position(|full| log_file(repo, full).is_some());
    (!refs.is_empty()).then(|| refs.swap_remove(logged.unwrap_or(0)))
}

/// Every ref that `name` can mean.
fn meanings(repo: &Repository, name: &str) -> Vec<String> {
    let plain = name.starts_with("refs/").then(|| name.to_string());
    let below = ["refs/", "refs/tags/", "refs/heads/", "refs/remotes/"];
    plain
        .into_iter()
        .chain(below.iter().map(|prefix| format!("{prefix}{name}")))
        .chain([format!("refs/remotes/{name}/HEAD")])
        .filter(|full| repo.refs().resolve(full).is_ok())
        .collect()
}

/// `name` without the directory of its kind, as long as that still means the same ref.
fn short_name(repo: &Repository, name: &str) -> String {
    ["refs/heads/", "refs/tags/", "refs/remotes/", "refs/"]
        .iter()
        .filter_map(|prefix| name.strip_prefix(prefix))
        .find(|short| {
            meanings(repo, short)
                .first()
                .is_none_or(|full| full == name)
        })
        .unwrap_or(name)
        .to_string()
}
