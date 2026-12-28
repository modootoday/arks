//! What the arguments name, in their order, and what an excluded commit takes along when
//! nothing is walked.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions>.

use super::parents::with_parents;
use super::{Tips, merge_bases, peel_commit, select_refs};
use crate::cmd::log_format::read_commit;
use crate::cmd::other_heads::heads_for;
use crate::cmd::rev_path;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;

/// The mark of a range after `--not`. No argument has a NUL in it.
pub(super) const NOT_RANGE: &str = "^\0range\u{1}";

/// One object that an argument names.
pub struct Named {
    /// The argument, without what makes it a range or excludes it.
    pub name: String,
    pub oid: Oid,
    /// The commit that `oid` is or that its tags lead to.
    pub commit: Option<Oid>,
    pub excluded: bool,
}

impl Tips {
    /// One more object that an argument names.
    pub fn add(
        &mut self,
        repo: &Repository,
        oid: Oid,
        name: &str,
        excluded: bool,
    ) -> CliResult<()> {
        let commit = peel_commit(repo, &oid)?;
        if let Some(commit) = commit.filter(|_| excluded) {
            self.exclude.push(commit);
        } else if let Some(commit) = commit {
            self.include.push(commit);
            self.names.entry(commit).or_insert_with(|| name.to_string());
        }
        self.named.push(Named {
            name: name.to_string(),
            oid,
            commit,
            excluded,
        });
        Ok(())
    }

    /// Add what `text` names. The left side of a `...` range is returned.
    pub(super) fn add_text(&mut self, repo: &Repository, text: &str) -> CliResult<Option<Oid>> {
        if let Some(range) = text.strip_prefix(NOT_RANGE) {
            return self.add_range(repo, range, true);
        }
        let (body, excluded) = match text.strip_prefix('^') {
            Some(body) => (body, true),
            None => (text, false),
        };
        if let Some(code) = body.strip_prefix('\0') {
            for name in select_refs(repo, code)? {
                let oid = repo.refs().resolve(&name).ok();
                let head = || (name == "HEAD").then(|| repo.head_oid().ok()).flatten();
                if let Some(oid) = oid.or_else(head) {
                    self.add(repo, oid, &name, excluded)?;
                }
            }
            for (name, oid) in heads_for(repo, code)? {
                if !repo.store().exists(&oid).unwrap_or(false) {
                    return Err(CliError::fatal(format!("bad object {name}")));
                }
                self.add(repo, oid, &name, excluded)?;
            }
        } else if body.contains("..") {
            if !excluded {
                return self.add_range(repo, body, false);
            }
            // The dots of a search or of a path are no range.
            let bad = || CliError::fatal(format!("bad revision '{text}'"));
            if rev_path::range(repo, body).is_some() {
                return Err(bad());
            }
            let oid = resolve_rev(repo, body).map_err(|_| bad())?;
            self.add(repo, oid, body, true)?;
        } else if let Some((base, commits, parents)) = with_parents(repo, body)? {
            for oid in parents {
                self.add(repo, oid, base, !excluded)?;
            }
            for oid in commits {
                self.add(repo, oid, base, excluded)?;
            }
        } else {
            let name = if body.is_empty() { "HEAD" } else { body };
            self.add(repo, resolve_rev(repo, name)?, name, excluded)?;
        }
        Ok(None)
    }

    fn add_range(&mut self, repo: &Repository, text: &str, not: bool) -> CliResult<Option<Oid>> {
        let Some(range) = rev_path::range(repo, text) else {
            let oid = resolve_rev(repo, text).map_err(|e| rev_path::unresolved(text, e))?;
            self.add(repo, oid, text, not)?;
            return Ok(None);
        };
        let ((left, right), (mut a, mut b)) = (range.names, range.oids);
        if range.symmetric {
            let commits = range.commits(repo)?;
            [a, b] = commits.ok_or_else(|| rev_path::not_symmetric(text))?;
            for base in merge_bases(repo, &a, &b)? {
                self.add(repo, base, "", !not)?;
                self.bases.extend((a != b).then_some(base));
            }
            self.symmetric = true;
        }
        self.add(repo, a, left, range.symmetric == not)?;
        self.add(repo, b, right, not)?;
        Ok((range.symmetric && !not).then_some(a))
    }
}

/// The commits that are left out when nothing is walked.
///
/// An excluded commit takes its parents along, and theirs as long as the arguments have led
/// past them, or the search for the base of `<a>...<b>` has: `^t5 t5~2` leaves nothing,
/// `^t5 t3` shows `t3`. Measured with git 2.43.0 and 2.56.1.
pub struct LeftOut<'r> {
    repo: &'r Repository,
    commits: HashSet<Oid>,
    passed: HashSet<Oid>,
}

impl<'r> LeftOut<'r> {
    pub fn new(repo: &'r Repository, commits: HashSet<Oid>, tips: &Tips) -> CliResult<Self> {
        let mut passed = HashSet::new();
        if !commits.is_empty() {
            for one in &tips.named {
                passed.extend(one.commit);
                steps(repo, &one.name, &mut passed)?;
            }
            for base in &tips.bases {
                passed.extend(read_commit(repo, base)?.parents);
            }
        }
        Ok(Self {
            repo,
            commits,
            passed,
        })
    }

    pub fn has(&self, commit: &Oid) -> bool {
        self.commits.contains(commit)
    }

    /// `commit` was shown: what is left out later does not go on behind it.
    pub fn shown(&mut self, commit: &Oid) {
        self.passed.remove(commit);
    }

    /// Leave out what `commit` takes along.
    pub fn take_along(&mut self, commit: Oid) -> CliResult<()> {
        let mut open = vec![commit];
        while let Some(commit) = open.pop() {
            for parent in read_commit(self.repo, &commit)?.parents {
                if self.commits.insert(parent) && self.passed.contains(&parent) {
                    open.push(parent);
                }
            }
        }
        Ok(())
    }
}

/// The commits that the steps `~<n>` and `^<n>` of `text` lead past.
fn steps(repo: &Repository, text: &str, passed: &mut HashSet<Oid>) -> CliResult<()> {
    let Some(at) = text.rfind(['~', '^']) else {
        return Ok(());
    };
    let (base, step) = text.split_at(at);
    steps(repo, base, passed)?;
    let base = if base.is_empty() { "HEAD" } else { base };
    let Ok(oid) = resolve_rev(repo, base) else {
        return Ok(());
    };
    let mut commit = peel_commit(repo, &oid)?;
    let count = match step.strip_prefix('~') {
        Some(count) => count.parse().unwrap_or(1),
        None => 1,
    };
    for _ in 0..count {
        let Some(oid) = commit else { break };
        passed.insert(oid);
        commit = read_commit(repo, &oid)?.parents.first().copied();
    }
    Ok(())
}
