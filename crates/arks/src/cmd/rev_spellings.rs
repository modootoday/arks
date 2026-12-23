//! gitrevisions spellings beyond plain names and ancestry suffixes (#973):
//! `:/<text>`, `<rev>^{/<text>}`, `<refname>@{<date>}` and the `<refname>`
//! lookup order. Called from the shared resolver in `cmd::shared`.
//!
//! Spec: `.spec/sot/cli-surface.sot.md` (Revision spellings).
//! Primary: <https://git-scm.com/docs/gitrevisions#_specifying_revisions>.
//!
//! Where the manual page is silent (regex dialect, order among commits of the
//! same date) the behaviour follows what the stock-Git oracle shows: the text
//! is an extended regular expression matched against the whole message as one
//! buffer, and commits of equal date are visited in the order Git's
//! date-sorted list yields them (`HEAD` first, then refs from the last name
//! to the first, a child before its parents).

use crate::cmd::bre::Bre;
use crate::cmd::shared::{ObjKind, peel_to_kind};
use crate::error::CliResult;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Prefixes tried, in order, after the name itself for a short `<refname>`.
/// `refs/remotes/<refname>/HEAD` follows them.
const REF_PREFIXES: [&str; 4] = ["refs/", "refs/tags/", "refs/heads/", "refs/remotes/"];

/// Full name and value of the first ref `name` reaches below `refs/` in the
/// gitrevisions order: `refs/<name>`, `refs/tags/<name>`, `refs/heads/<name>`,
/// `refs/remotes/<name>`, `refs/remotes/<name>/HEAD`.
pub(crate) fn lookup_ref(repo: &Repository, name: &str) -> Option<(String, Oid)> {
    REF_PREFIXES
        .iter()
        .map(|prefix| format!("{prefix}{name}"))
        .chain(std::iter::once(format!("refs/remotes/{name}/HEAD")))
        .find_map(|full| repo.refs().resolve(&full).ok().map(|oid| (full, oid)))
}

/// `checkout`, `switch` and `restore --source` take a name that is a branch and a tag for
/// the branch; `<name>~0` and all other forms follow gitrevisions.
/// Cite: <https://git-scm.com/docs/git-checkout> (`<commit>`: "a name that, when prepended
/// with "refs/heads/", is a valid ref").
pub(crate) fn branch_or_rev(repo: &Repository, name: &str) -> CliResult<Oid> {
    match repo.refs().resolve(&format!("refs/heads/{name}")) {
        Ok(oid) => Ok(oid),
        Err(_) => crate::cmd::shared::resolve_rev(repo, name),
    }
}

/// A compiled `:/<text>` / `^{/<text>}` search text.
struct Search {
    re: Bre,
    /// `!-<text>`: select commits that do not match.
    negative: bool,
}

impl Search {
    /// `None` for the reserved `!<char>` forms other than `!-` and `!!`.
    fn parse(text: &str) -> Option<Self> {
        let (pattern, negative) = match text.strip_prefix('!') {
            None => (text, false),
            Some(rest) => match rest.strip_prefix('-') {
                Some(negated) => (negated, true),
                None if rest.starts_with('!') => (rest, false),
                None => return None,
            },
        };
        Some(Self {
            re: Bre::with_mode(pattern, false, true).whole_buffer(),
            negative,
        })
    }

    fn selects(&self, message: &[u8]) -> bool {
        self.re.is_match(message) != self.negative
    }
}

/// The parts of a commit object the search needs.
struct CommitLite {
    parents: Vec<Oid>,
    /// Committer timestamp (0 when absent or unparsable).
    date: i64,
    /// Offset of the message in the payload (`None` without a blank line).
    message_at: Option<usize>,
}

fn parse_commit(payload: &[u8]) -> CommitLite {
    let mut commit = CommitLite {
        parents: Vec::new(),
        date: 0,
        message_at: None,
    };
    let mut at = 0;
    while at < payload.len() {
        let end = payload[at..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(payload.len(), |n| at + n);
        let line = &payload[at..end];
        if line.is_empty() {
            commit.message_at = Some((end + 1).min(payload.len()));
            break;
        }
        if let Some(hex) = line.strip_prefix(b"parent ") {
            if let Some(oid) = std::str::from_utf8(hex)
                .ok()
                .and_then(|h| Oid::from_hex(h.trim()).ok())
            {
                commit.parents.push(oid);
            }
        } else if let Some(ident) = line.strip_prefix(b"committer ") {
            commit.date = ident
                .iter()
                .rposition(|&b| b == b'>')
                .and_then(|gt| std::str::from_utf8(&ident[gt + 1..]).ok())
                .and_then(|stamp| stamp.split_whitespace().next()?.parse().ok())
                .unwrap_or(0);
        }
        at = end + 1;
    }
    commit
}

/// A commit waiting in the date-ordered search list.
struct Queued {
    oid: Oid,
    commit: CommitLite,
    object: Arc<RawObject>,
}

/// Read `oid` as a commit; `None` when it is missing or another kind.
fn read_commit(repo: &Repository, oid: &Oid) -> Option<Queued> {
    let object = repo.store().get_shared(oid).ok()?;
    (object.kind == ObjectKind::Commit).then(|| Queued {
        oid: *oid,
        commit: parse_commit(&object.payload),
        object,
    })
}

/// Youngest commit selected by `search` among the ancestors of `starts`
/// (inclusive). `starts` is in list order: among starting commits of equal
/// date the earlier one is visited first; a parent queues behind every
/// commit of its own date already waiting.
fn youngest_match(repo: &Repository, starts: &[Oid], search: &Search) -> Option<Oid> {
    let mut seen: HashSet<Oid> = HashSet::new();
    let mut initial: Vec<Queued> = starts
        .iter()
        .filter(|oid| seen.insert(**oid))
        .filter_map(|oid| read_commit(repo, oid))
        .collect();
    initial.sort_by_key(|q| std::cmp::Reverse(q.commit.date));
    let mut queue: VecDeque<Queued> = initial.into();
    while let Some(current) = queue.pop_front() {
        for parent in &current.commit.parents {
            if seen.insert(*parent)
                && let Some(p) = read_commit(repo, parent)
            {
                let at = queue.partition_point(|q| q.commit.date >= p.commit.date);
                queue.insert(at, p);
            }
        }
        let selected = match current.commit.message_at {
            Some(at) => search.selects(&current.object.payload[at..]),
            None => search.negative,
        };
        if selected {
            return Some(current.oid);
        }
    }
    None
}

/// `:/<text>`: youngest matching commit reachable from any ref or `HEAD`.
pub(crate) fn search_all_refs(repo: &Repository, text: &str) -> CliResult<Option<Oid>> {
    let Some(search) = Search::parse(text) else {
        return Ok(None);
    };
    let mut tips: Vec<Oid> = Vec::new();
    if let Ok(head) = repo.head_oid() {
        tips.push(head);
    }
    let mut refs = repo.refs().list_refs("refs/")?;
    refs.sort_by(|a, b| b.0.cmp(&a.0));
    tips.extend(refs.into_iter().map(|(_, oid)| oid));
    let starts: Vec<Oid> = tips
        .iter()
        .filter_map(|tip| peel_to_kind(repo, tip, ObjKind::Commit, text).ok())
        .collect();
    Ok(youngest_match(repo, &starts, &search))
}

/// `<rev>^{/<text>}` with non-empty text: youngest matching commit reachable
/// from `start` (a commit).
pub(crate) fn search_from(repo: &Repository, start: Oid, text: &str) -> Option<Oid> {
    youngest_match(repo, &[start], &Search::parse(text)?)
}

/// Index of the `}` closing the `^{/<text>` that opens `ops`: the first one
/// after which only further suffixes follow, so `^{/a}b}` keeps `a}b` as its
/// text while `^{/a}^{tree}` stops at the first brace.
pub(crate) fn search_close(ops: &str) -> Option<usize> {
    ops.match_indices('}')
        .map(|(i, _)| i)
        .find(|&i| is_suffix_chain(&ops[i + 1..]))
}

/// `s` is empty or a chain of `~<n>`, `^<n>` and `^{...}` suffixes.
fn is_suffix_chain(mut s: &str) -> bool {
    loop {
        let Some(rest) = s.strip_prefix(['~', '^']) else {
            return s.is_empty();
        };
        if s.starts_with("^{") {
            let close = if s.starts_with("^{/") {
                search_close(s)
            } else {
                s.find('}')
            };
            return close.is_some_and(|c| is_suffix_chain(&s[c + 1..]));
        }
        s = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    }
}

/// The time a `@{<selector>}` names, when it is a date and not an entry
/// index or an upstream / push mark. A number of at least 100000000 is a
/// Unix timestamp.
pub(crate) fn selector_time(selector: &str) -> Option<i64> {
    const MARKS: [&str; 3] = ["u", "upstream", "push"];
    if MARKS.iter().any(|m| selector.eq_ignore_ascii_case(m)) || selector.starts_with('-') {
        return None;
    }
    if !selector.is_empty() && selector.bytes().all(|b| b.is_ascii_digit()) {
        return selector.parse().ok().filter(|t| *t >= 100_000_000);
    }
    crate::cmd::revwalk::reflog_selector_time(selector)
}

/// `<refname>@{<date>}`: the value `refname` had at `time` per its reflog,
/// the newest entry not later than `time`. When the log starts later, the
/// oldest recorded value with Git's warning (`shown` is the name as the user
/// spelled it). `None` when there is no reflog.
pub(crate) fn reflog_value_at(
    repo: &Repository,
    refname: &str,
    shown: &str,
    time: i64,
) -> Option<Oid> {
    let entries = crate::reflog::read_timed_entries(repo, refname);
    if let Some(entry) = entries.iter().rev().find(|e| e.time <= time) {
        return Some(entry.new);
    }
    let oldest = entries.first()?;
    warn_once(format!(
        "warning: log for '{shown}' only goes back to {}",
        rfc2822(oldest.time, &oldest.tz)
    ));
    Some(oldest.old.unwrap_or(oldest.new))
}

/// `Fri, 11 Dec 2026 01:02:22 +0000`, the shape Git's warning uses.
fn rfc2822(time: i64, tz: &str) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let c = crate::cmd::date_spec::civil(time, tz);
    format!(
        "{}, {} {} {} {:02}:{:02}:{:02} {tz}",
        DAYS[c.wd as usize % 7],
        c.d,
        MONTHS[(c.mo as usize + 11) % 12],
        c.y,
        c.h,
        c.mi,
        c.s
    )
}

/// Set by `rev-parse --verify --quiet`, which resolves without diagnostics.
static QUIET: AtomicBool = AtomicBool::new(false);

/// Suppress the reflog-date warning for the rest of the process.
pub(crate) fn silence_warnings() {
    QUIET.store(true, Ordering::Relaxed);
}

/// Print a diagnostic once per process: one command may resolve the same
/// revision argument several times.
fn warn_once(line: String) {
    if QUIET.load(Ordering::Relaxed) {
        return;
    }
    static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    if !shown.contains(&line) {
        eprintln!("{line}");
        shown.push(line);
    }
}

#[cfg(test)]
mod tests {
    use super::{Search, is_suffix_chain, parse_commit, rfc2822, search_close, selector_time};

    #[test]
    fn search_text_forms() {
        let msg = b"fix: two\n\nbody with nasty bug\n";
        let hit = |text: &str| Search::parse(text).map(|s| s.selects(msg));
        assert_eq!(hit("fix"), Some(true));
        assert_eq!(hit("^fix"), Some(true));
        assert_eq!(hit("^body"), Some(false));
        assert_eq!(hit("two$"), Some(false));
        assert_eq!(hit("two..body"), Some(true));
        assert_eq!(hit("fi+x|zzz"), Some(true));
        assert_eq!(hit("FIX"), Some(false));
        assert_eq!(hit("!-fix"), Some(false));
        assert_eq!(hit("!-zzz"), Some(true));
        assert_eq!(hit("!!fix"), Some(false));
        assert_eq!(hit("!fix"), None);
        assert_eq!(
            Search::parse("!!wow").map(|s| s.selects(b"so !wow\n")),
            Some(true)
        );
    }

    #[test]
    fn search_text_ends_where_only_suffixes_follow() {
        assert_eq!(search_close("^{/fix}"), Some(6));
        assert_eq!(search_close("^{/fix}~1"), Some(6));
        assert_eq!(search_close("^{/a}^{tree}"), Some(4));
        assert_eq!(search_close("^{/a}^{/b}"), Some(4));
        assert_eq!(search_close("^{/a}b}"), Some(6));
        assert_eq!(search_close("^{/a{1,2}}"), Some(9));
        assert_eq!(search_close("^{/open"), None);
        assert!(is_suffix_chain("~2^^3^{commit}"));
        assert!(!is_suffix_chain("x"));
    }

    #[test]
    fn commit_fields() {
        let c = parse_commit(
            b"tree 00\nparent 1111111111111111111111111111111111111111\n\
              author A <a@x> 5 +0000\ncommitter C <c@x> 1700000000 +0900\n\nsubject\n",
        );
        assert_eq!(c.parents.len(), 1);
        assert_eq!(c.date, 1_700_000_000);
        assert!(c.message_at.is_some());
        assert_eq!(parse_commit(b"tree 00").message_at, None);
    }

    #[test]
    fn selector_kinds() {
        assert_eq!(selector_time("1"), None);
        assert_eq!(selector_time("99999999"), None);
        assert_eq!(selector_time("100000000"), Some(100_000_000));
        assert_eq!(selector_time("u"), None);
        assert_eq!(selector_time("UPSTREAM"), None);
        assert_eq!(selector_time("push"), None);
        assert_eq!(selector_time("-1"), None);
        assert_eq!(selector_time("garbage-zzz"), None);
        assert!(selector_time("now").is_some());
        assert!(selector_time("2 days ago").is_some());
        assert_eq!(
            selector_time("2020-01-01 00:00:00 +0000"),
            Some(1_577_836_800)
        );
    }

    #[test]
    fn warning_date_shape() {
        assert_eq!(
            rfc2822(1_767_225_600, "+0000"),
            "Thu, 1 Jan 2026 00:00:00 +0000"
        );
        assert_eq!(
            rfc2822(1_767_225_600, "+0900"),
            "Thu, 1 Jan 2026 09:00:00 +0900"
        );
    }
}
