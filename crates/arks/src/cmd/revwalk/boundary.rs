//! `--boundary`: the parents of the commits shown that are not shown themselves.
//!
//! Primary: <https://git-scm.com/docs/git-rev-list> (`--boundary`, `--left-right`, `--count`).
//! The page says "excluded boundary commits". Those that `-n`, `--skip`, a path or a filter
//! leaves out belong to them, too, as measured with git 2.43.0 and 2.56.1; so are their order
//! and the side on which `--count` has them.

use super::{Order, RevOpts, Tips, Walked};
use crate::cmd::log_format::{ChildFirst, child_first_order, read_commit};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};

/// The sides of the boundary commits of a symmetric range.
pub(super) struct Sides<'a> {
    tips: &'a Tips,
    hidden: &'a HashSet<Oid>,
    behind_left: HashSet<Oid>,
}

impl<'a> Sides<'a> {
    /// `walked` are the commits of the range, before `-n` and `--skip`.
    pub(super) fn new(tips: &'a Tips, hidden: &'a HashSet<Oid>, walked: &[Walked]) -> Self {
        let left = walked.iter().filter(|w| w.side == Some('<'));
        Self {
            tips,
            hidden,
            behind_left: left.flat_map(|w| w.parents.iter().copied()).collect(),
        }
    }

    /// An excluded commit is on the left when it is the left end itself or the parent of a
    /// commit on the left.
    fn of(&self, oid: &Oid) -> Option<char> {
        let left = self.tips.left.as_ref()?;
        let is_left = if self.hidden.contains(oid) {
            self.tips.left_ends.contains(oid) || self.behind_left.contains(oid)
        } else {
            left.contains(oid)
        };
        Some(if is_left { '<' } else { '>' })
    }
}

/// The boundary commits of `shown`, in the order in which they follow it.
pub(super) fn commits(
    repo: &Repository,
    o: &RevOpts,
    sides: &Sides<'_>,
    shown: &[Walked],
) -> CliResult<Vec<Walked>> {
    let mut seen: HashSet<Oid> = shown.iter().map(|w| w.oid).collect();
    // With paths, `--parents` and the graph show parents that skip what the paths leave out.
    let rewritten = o.rewrite && !o.specs.is_empty();
    let parents = shown.iter().flat_map(|w| match rewritten {
        true => w.parents.iter().copied(),
        false => w.commit.parents.iter().copied(),
    });
    let mut order: Vec<Oid> = parents.filter(|p| seen.insert(*p)).collect();
    order.reverse();
    let mut found = HashMap::new();
    for oid in &order {
        let commit = read_commit(repo, oid)?;
        // The graph goes on to a parent that is not excluded, but not with `--first-parent`.
        let mut lanes = commit.parents.clone();
        lanes.retain(|p| !o.first_parent && !sides.hidden.contains(p));
        let walked = Walked {
            oid: *oid,
            parents: commit.parents.clone(),
            commit,
            side: sides.of(oid),
            boundary: true,
            same: false,
            lanes,
            reflog: None,
        };
        found.insert(*oid, walked);
    }
    if let Some(by) = o.order {
        let date = |oid: &Oid| match by {
            Order::AuthorDate => found[oid].commit.author.timestamp,
            _ => found[oid].commit.committer.timestamp,
        };
        let mode = if by == Order::Topo {
            ChildFirst::Topo
        } else {
            ChildFirst::Date
        };
        order = child_first_order(&order, |oid| found[oid].parents.clone(), date, mode);
    }
    Ok(order.iter().filter_map(|oid| found.remove(oid)).collect())
}
