//! Which commits `show-branch` puts side by side, and under which names.

use super::options::{MOST_TIPS, Options, ReflogRange};
use super::subject;
use crate::cmd::ignore::wildmatch;
use crate::cmd::shared::{ObjKind, peel_to_kind, resolve_rev};
use crate::cmd::{date_spec, date_text};
use crate::error::{CliError, CliResult};
use crate::reflog::log_path_for_ref;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// One column of the output.
pub(super) struct Tip {
    pub name: String,
    pub commit: Oid,
    /// The branch that is checked out, or `HEAD` when none is.
    pub current: bool,
    /// Age and message of the reflog entry, which stand in place of the subject.
    entry: Option<String>,
}

impl Tip {
    /// What stands after the name.
    pub fn title(&self, repo: &Repository) -> CliResult<String> {
        self.entry
            .clone()
            .map_or_else(|| subject(repo, &self.commit), Ok)
    }
}

pub(super) fn select(repo: &Repository, opts: &Options) -> CliResult<Vec<Tip>> {
    if let Some(range) = &opts.reflog {
        return reflog_tips(repo, range, &opts.revs);
    }
    let mut tips = Tips {
        repo,
        head: checked_out(repo),
        found: Vec::new(),
    };
    for rev in &opts.revs {
        tips.add_argument(rev)?;
    }
    // One branch has no topics of its own, so `--topics` with it means those of the others.
    let few = opts.revs.is_empty() || (opts.topics && opts.revs.len() == 1);
    if opts.heads || (few && !opts.remotes) {
        tips.add_refs("refs/heads/")?;
    }
    if opts.remotes {
        tips.add_refs("refs/remotes/")?;
    }
    if opts.current && !tips.found.iter().any(|t| t.current) {
        let head = tips.head.clone();
        if let Ok(id) = resolve_rev(repo, "HEAD") {
            tips.add(&head, &id);
        }
    }
    Ok(tips.found)
}

/// The short name of the branch that is checked out, otherwise `HEAD`.
fn checked_out(repo: &Repository) -> String {
    match repo.head_target() {
        Ok(RefTarget::Symbolic(name)) => name
            .strip_prefix("refs/heads/")
            .unwrap_or(&name)
            .to_string(),
        _ => "HEAD".to_string(),
    }
}

struct Tips<'a> {
    repo: &'a Repository,
    head: String,
    found: Vec<Tip>,
}

impl Tips<'_> {
    /// A name is taken once, and what is not a commit is passed over.
    fn add(&mut self, name: &str, id: &Oid) {
        if self.found.iter().any(|t| t.name == name) {
            return;
        }
        let Ok(commit) = peel_to_kind(self.repo, id, ObjKind::Commit, name) else {
            return;
        };
        if self.found.len() == MOST_TIPS {
            eprintln!("warning: ignoring {name}; cannot handle more than {MOST_TIPS} refs");
            return;
        }
        let short = name
            .strip_prefix("refs/heads/")
            .or_else(|| name.strip_prefix("heads/"))
            .unwrap_or(name);
        self.found.push(Tip {
            name: name.to_string(),
            commit,
            current: short == self.head,
            entry: None,
        });
    }

    fn add_refs(&mut self, prefix: &str) -> CliResult<()> {
        for (name, id) in self.repo.refs().list_refs(prefix)? {
            self.add(name.strip_prefix(prefix).unwrap_or(&name), &id);
        }
        Ok(())
    }

    /// A revision, or a pattern for the end of a ref name.
    fn add_argument(&mut self, rev: &str) -> CliResult<()> {
        if let Ok(id) = resolve_rev(self.repo, rev) {
            self.add(rev, &id);
            return Ok(());
        }
        if !rev.contains(['*', '?', '[']) {
            return Err(CliError::fatal(format!("bad sha1 reference {rev}")));
        }
        let mut matched = Vec::new();
        for (name, id) in self.repo.refs().list_refs("refs/")? {
            if !matches_end(rev, &name) {
                continue;
            }
            let shown = name
                .strip_prefix("refs/heads/")
                .or_else(|| {
                    name.strip_prefix("refs/")
                        .filter(|n| n.starts_with("tags/"))
                })
                .unwrap_or(&name);
            matched.push((shown.to_string(), id));
        }
        if matched.is_empty() {
            eprintln!("error: no matching refs with {rev}");
        }
        matched.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, id) in &matched {
            self.add(name, id);
        }
        Ok(())
    }
}

/// Whether `pattern` matches as many of the last parts of `name` as it has itself.
fn matches_end(pattern: &str, name: &str) -> bool {
    let parts = pattern.split('/').count();
    let start = match name.rmatch_indices('/').nth(parts - 1) {
        Some((at, _)) => at + 1,
        None if name.matches('/').count() + 1 == parts => 0,
        None => return false,
    };
    wildmatch(pattern.as_bytes(), &name.as_bytes()[start..])
}

/// The entries of one reflog as tips, the newest first.
fn reflog_tips(repo: &Repository, range: &ReflogRange, revs: &[String]) -> CliResult<Vec<Tip>> {
    let (name, full) = match revs {
        [] => match repo.head_target() {
            Ok(RefTarget::Symbolic(name)) if repo.refs().resolve(&name).is_ok() => {
                (name.clone(), name)
            }
            Ok(RefTarget::Direct(_)) => ("HEAD".to_string(), "HEAD".to_string()),
            _ => {
                return Err(CliError::fatal("no branches given, and HEAD is not valid"));
            }
        },
        [rev] => (rev.clone(), String::new()),
        _ => return Err(CliError::fatal("--reflog option needs one branch name")),
    };
    if range.count > MOST_TIPS {
        return Err(CliError::fatal(format!(
            "only {MOST_TIPS} entries can be shown at one time."
        )));
    }
    let full = if full.is_empty() {
        full_name(repo, &name).ok_or_else(|| CliError::fatal(format!("no such ref {name}")))?
    } else {
        full
    };
    // For `HEAD` on a branch the values are those of `HEAD`, but the number of entries, their
    // words and their dates are those of the branch.
    let values = Log::read(repo, &full);
    let words = match repo.refs().read(&full) {
        Ok(RefTarget::Symbolic(branch)) => &Log::read(repo, &branch),
        _ => &values,
    };
    if words.lines.is_empty() {
        return Err(CliError::fatal(format!("log for {full} is empty")));
    }
    let Some(base) = words.base(&range.base) else {
        return Ok(Vec::new());
    };
    let now = date_text::read("now");
    let mut tips = Vec::new();
    for at in base..base.saturating_add(range.count) {
        if words.value(at).is_none() {
            break;
        }
        let Some(id) = values.value(at) else { break };
        let Ok(commit) = peel_to_kind(repo, &id, ObjKind::Commit, &name) else {
            break;
        };
        // The words belong to the change that ended this value, for the newest to the one
        // that made it.
        let line = &words.lines[at.saturating_sub(1)];
        let age = date_spec::relative(line.time, now);
        tips.push(Tip {
            name: format!("{name}@{{{at}}}"),
            commit,
            current: false,
            entry: Some(format!("({age}) {}", line.message)),
        });
    }
    Ok(tips)
}

struct Line {
    /// The value before; `None` where the ref was made.
    old: Option<Oid>,
    new: Oid,
    time: i64,
    message: String,
}

impl Line {
    /// `<old> <new> <name> <<mail>> <seconds> <zone>`, a tab and the message.
    fn read(text: &str) -> Option<Self> {
        let (head, message) = text.split_once('\t').unwrap_or((text, ""));
        let mut ids = head.splitn(3, ' ');
        let (old, new, who) = (ids.next()?, ids.next()?, ids.next()?);
        let (_, stamp) = who.rsplit_once('>')?;
        Some(Self {
            old: if old.bytes().all(|b| b == b'0') {
                None
            } else {
                Oid::from_hex(old).ok()
            },
            new: Oid::from_hex(new).ok()?,
            time: stamp.split_whitespace().next()?.parse().ok()?,
            message: message.to_string(),
        })
    }
}

/// A reflog, the newest line first.
struct Log {
    lines: Vec<Line>,
}

impl Log {
    fn read(repo: &Repository, full: &str) -> Self {
        let text = std::fs::read(log_path_for_ref(repo, full)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let lines = text.lines().rev().filter_map(Line::read).collect();
        Self { lines }
    }

    /// The value `at` steps back. Behind the oldest line stands the one it replaced.
    fn value(&self, at: usize) -> Option<Oid> {
        match self.lines.get(at) {
            Some(line) => Some(line.new),
            None if at == self.lines.len() => self.lines.last()?.old,
            None => None,
        }
    }

    /// Where the list starts: a number of steps, or the value at a date.
    fn base(&self, text: &str) -> Option<usize> {
        if text.is_empty() {
            Some(0)
        } else if text.bytes().all(|b| b.is_ascii_digit()) {
            text.parse().ok()
        } else {
            let at = date_text::read(text);
            self.lines.iter().position(|line| line.time <= at)
        }
    }
}

/// The ref that `name` stands for by the rules of gitrevisions(7), links followed.
pub(crate) fn full_name(repo: &Repository, name: &str) -> Option<String> {
    let name = if name == "@" { "HEAD" } else { name };
    let mut full = [
        name.to_string(),
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
        format!("refs/remotes/{name}/HEAD"),
    ]
    .into_iter()
    .find(|full| repo.refs().resolve(full).is_ok())?;
    while full != "HEAD"
        && let Ok(RefTarget::Symbolic(target)) = repo.refs().read(&full)
    {
        full = target;
    }
    Some(full)
}

#[cfg(test)]
mod tests {
    use super::matches_end;

    #[test]
    fn a_pattern_covers_as_many_parts_as_it_has() {
        for (pattern, name, fits) in [
            ("main*", "refs/heads/main", true),
            ("*", "refs/heads/topic/a", true),
            ("topic/*", "refs/heads/topic/a", true),
            ("heads/*", "refs/heads/topic/a", false),
            ("refs/heads/*", "refs/heads/main", true),
            ("refs/*", "refs/heads/main", false),
            ("a/refs/heads/*", "refs/heads/main", false),
        ] {
            assert_eq!(matches_end(pattern, name), fits, "{pattern} {name}");
        }
    }
}
