//! The commits a bisection still has to look at, and the one to test next.
//!
//! Cite: <https://git-scm.com/docs/git-bisect-lk2009> ("Bisection algorithm"),
//! <https://git-scm.com/docs/git-rev-list> (`--bisect`). Which one of several
//! equally good commits is taken was measured with git 2.43.0.

use crate::cmd::revwalk::{RevOpts, Walked, resolve_tips, walk};
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

/// A commit of the range. `reach` counts the commits of the range that it
/// contains, itself included; with paths, only those that touch them.
pub(crate) struct Candidate {
    pub(crate) oid: Oid,
    pub(crate) reach: usize,
    /// How many commits either answer rules out at least.
    pub(crate) distance: usize,
    /// With paths: whether the commit touches them.
    pub(crate) counts: bool,
    parents_in_range: usize,
    listed_before_parent: usize,
}

/// The commits in `bad` and in none of `goods`, newest first. With `paths`,
/// only those that touch them count.
pub(crate) fn commits_to_test(
    repo: &Repository,
    bad: &Oid,
    goods: &[Oid],
    first_parent: bool,
    paths: &[String],
) -> CliResult<Vec<Candidate>> {
    let mut opts = RevOpts::default();
    opts.first_parent = first_parent;
    opts.push_rev(&bad.to_hex());
    for good in goods {
        opts.push_rev(&format!("^{}", good.to_hex()));
    }
    let tips = resolve_tips(repo, &opts, None)?;
    opts.specs = paths.to_vec();
    let mut touching = None;
    if !paths.is_empty() {
        let walked = walk(repo, &opts, &tips)?;
        touching = Some(walked.iter().map(|w| w.oid).collect());
        // The commits between them, as far as the simplified history goes.
        opts.sparse = true;
        opts.rewrite = true;
    }
    let range = walk(repo, &opts, &tips)?;
    Ok(weigh(&range, first_parent, touching.as_ref()))
}

/// The commits of a walk, in its order. All of them count, or those in `touching`.
pub(crate) fn weigh(
    range: &[Walked],
    first_parent: bool,
    touching: Option<&HashSet<Oid>>,
) -> Vec<Candidate> {
    let counts: Vec<bool> = range
        .iter()
        .map(|w| touching.is_none_or(|t| t.contains(&w.oid)))
        .collect();
    let place: HashMap<Oid, usize> = range.iter().enumerate().map(|(i, w)| (w.oid, i)).collect();
    let used = if first_parent { 1 } else { usize::MAX };
    let parents: Vec<Vec<usize>> = range
        .iter()
        .map(|w| {
            let all = w.parents.iter().take(used);
            all.filter_map(|p| place.get(p).copied()).collect()
        })
        .collect();
    let mut found: Vec<Option<(usize, usize)>> = vec![None; range.len()];
    let mut seen = vec![usize::MAX; range.len()];
    for start in 0..range.len() {
        // Down a line of single parents to a commit whose count is known.
        let mut line = Vec::new();
        let mut at = start;
        while found[at].is_none() {
            line.push(at);
            match parents[at][..] {
                [only] => at = only,
                _ => break,
            }
        }
        while let Some(c) = line.pop() {
            found[c] = Some(match parents[c][..] {
                [] => (usize::from(counts[c]), 0),
                [only] => {
                    let (reach, before) = found[only].unwrap_or((0, 0));
                    (
                        reach + usize::from(counts[c]),
                        before + usize::from(only < c && parents[only].len() == 1),
                    )
                }
                _ => (count_reachable(c, &parents, &counts, &mut seen), 0),
            });
        }
    }
    let total = counts.iter().filter(|c| **c).count();
    let known = found.into_iter().map(|f| f.unwrap_or((0, 0)));
    range
        .iter()
        .zip(known)
        .zip(&parents)
        .zip(&counts)
        .map(
            |(((w, (reach, listed_before_parent)), parents), counts)| Candidate {
                oid: w.oid,
                reach,
                distance: reach.min(total - reach),
                counts: *counts,
                parents_in_range: parents.len(),
                listed_before_parent,
            },
        )
        .collect()
}

fn count_reachable(
    from: usize,
    parents: &[Vec<usize>],
    counts: &[bool],
    seen: &mut [usize],
) -> usize {
    let mut todo = vec![from];
    let mut count = 0;
    while let Some(c) = todo.pop() {
        if std::mem::replace(&mut seen[c], from) != from {
            count += usize::from(counts[c]);
            todo.extend(&parents[c]);
        }
    }
    count
}

/// The commit whose answer halves the range.
///
/// A commit close enough to the middle wins: merges first, then the oldest.
/// Without one it is the commit with the greatest distance, again the oldest.
pub(crate) fn midpoint(range: &[Candidate]) -> Option<&Candidate> {
    let total = count(range);
    let near = |c: &Candidate| {
        let off = (2 * c.reach).abs_diff(total);
        // A long range allows more: git takes 2499 of 5000 and 9991 of 20000
        // commits in a line, but 1500 of 3000.
        off <= 1 || off < total / 1024
    };
    let oldest_first = || range.iter().rev().enumerate();
    oldest_first()
        .filter(|(_, c)| c.counts && c.parents_in_range > 0 && near(c))
        .min_by_key(|(age, c)| (c.parents_in_range == 1, c.listed_before_parent, *age))
        .or_else(|| {
            oldest_first()
                .filter(|(_, c)| c.counts)
                .min_by_key(|(age, c)| (Reverse(c.distance), *age))
        })
        .map(|(_, c)| c)
}

/// How many commits of the range count.
pub(crate) fn count(range: &[Candidate]) -> usize {
    range.iter().filter(|c| c.counts).count()
}

/// Roughly how many more tests a range of `total` commits needs.
pub(crate) fn estimate_steps(total: usize) -> usize {
    if total < 3 {
        return 0;
    }
    let n = total.ilog2() as usize;
    let power = 1usize << n;
    if power < 3 * (total - power) {
        n
    } else {
        n - 1
    }
}
