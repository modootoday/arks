//! Which of the possible edit scripts: the shortest one that Myers' algorithm in linear space
//! finds, and the place of a change that fits in more than one place.
//!
//! Cite: E. W. Myers, "An O(ND) Difference Algorithm and Its Variations", Algorithmica 1 (1986),
//! section 4b. The rules for the place come from patches of git 2.43.0 with
//! `--no-indent-heuristic`.

use super::xdiff::Op;

/// No path of this length ends on the diagonal.
const NOWHERE: isize = isize::MIN / 2;

/// How many changes a search makes from each end before it is cut. The number is measured: of
/// 1,412 random pairs of files, git 2.43.0 gives the shortest script for all with at most 512
/// changes, and a longer one for some from 530 on. Where the search is cut is a choice of arks.
pub(super) const CUT: usize = 256;

/// Up to how many changes a script of [`myers`] is the shortest one in any case.
pub(super) fn shortest_up_to(cut: usize) -> usize {
    cut.saturating_mul(2)
}

/// Marks what a short edit script deletes from `a` and inserts in `b`. It is the shortest one
/// with as many changes as [`shortest_up_to`] says; the time grows with the lines times `cut`.
/// `outside` are lines that both sides have next to the compared ones.
pub(super) fn myers(a: &[u32], b: &[u32], outside: &[u32], cut: usize) -> Vec<Op> {
    let lines = a.iter().chain(b).max().map_or(0, |line| *line as usize + 1);
    let (mut in_a, mut in_b) = (vec![false; lines], vec![false; lines]);
    let both = || outside.iter();
    (a.iter().chain(both())).for_each(|line| in_a[*line as usize] = true);
    (b.iter().chain(both())).for_each(|line| in_b[*line as usize] = true);
    // A line that the other side does not have is changed in any case.
    let shared = |side: &[u32], other: &[bool]| -> Vec<(usize, u32)> {
        (side.iter().copied().enumerate())
            .filter(|(_, line)| other[*line as usize])
            .collect()
    };
    let (a_shared, b_shared) = (shared(a, &in_b), shared(b, &in_a));
    let middle = (a_shared.len() + b_shared.len()) / 2 + 2;
    let mut search = Search {
        ahead: vec![0; 2 * middle + 1],
        back: vec![0; 2 * middle + 1],
        middle: middle as isize,
        cut: cut.min(middle) as isize,
    };
    let (mut a_changed, mut b_changed) = (vec![true; a.len()], vec![true; b.len()]);
    let mut todo = vec![(&a_shared[..], &b_shared[..])];
    while let Some((mut old, mut new)) = todo.pop() {
        while let ([(i, x), a_rest @ ..], [(j, y), b_rest @ ..]) = (old, new)
            && x == y
        {
            (a_changed[*i], b_changed[*j]) = (false, false);
            (old, new) = (a_rest, b_rest);
        }
        while let ([a_rest @ .., (i, x)], [b_rest @ .., (j, y)]) = (old, new)
            && x == y
        {
            (a_changed[*i], b_changed[*j]) = (false, false);
            (old, new) = (a_rest, b_rest);
        }
        if !old.is_empty() && !new.is_empty() {
            let (x, y) = search.split(old, new);
            todo.push((&old[x..], &new[y..]));
            todo.push((&old[..x], &new[..y]));
        }
    }
    script(&a_changed, &b_changed)
}

/// The ends of the furthest paths, by diagonal, from the start and from the end.
struct Search {
    ahead: Vec<isize>,
    back: Vec<isize>,
    /// Where diagonal 0 stands in both.
    middle: isize,
    /// After so many changes the search ends without a meeting.
    cut: isize,
}

impl Search {
    /// A point on a shortest path, about half the way, or the furthest one that a path came to
    /// before the cut. Both sides have lines, and neither their first nor their last are equal.
    fn split(&mut self, a: &[(usize, u32)], b: &[(usize, u32)]) -> (usize, usize) {
        let (n, m) = (a.len() as isize, b.len() as isize);
        let delta = n - m;
        let middle = self.middle;
        let at = |diagonal: isize| (middle + diagonal) as usize;
        (self.ahead[at(1)], self.back[at(1)]) = (0, 0);
        for d in 0..=self.cut {
            for k in (-d..=d).rev().step_by(2) {
                let x = furthest(&self.ahead, middle, d, k, (n, m), |x, y| a[x].1 == b[y].1);
                self.ahead[at(k)] = x;
                let other = delta - k;
                if delta % 2 != 0 && other.abs() < d && x + self.back[at(other)] >= n {
                    return (x as usize, (x - k) as usize);
                }
            }
            for k in (-d..=d).step_by(2) {
                let same = |x: usize, y: usize| a[a.len() - 1 - x].1 == b[b.len() - 1 - y].1;
                let x = furthest(&self.back, middle, d, k, (n, m), same);
                self.back[at(k)] = x;
                let other = delta - k;
                if delta % 2 == 0 && other.abs() <= d && x + self.ahead[at(other)] >= n {
                    return ((n - x) as usize, (m - (x - k)) as usize);
                }
            }
        }
        let diagonals = || (-self.cut..=self.cut).rev();
        let (from_start, x, k) = diagonals()
            .map(|k| (true, self.ahead[at(k)], k))
            .chain(diagonals().map(|k| (false, self.back[at(k)], k)))
            .filter(|(_, x, _)| *x != NOWHERE)
            .max_by_key(|(_, x, k)| 2 * x - k)
            .expect("a path is somewhere until the two meet");
        if from_start {
            (x as usize, (x - k) as usize)
        } else {
            ((n - x) as usize, (m - (x - k)) as usize)
        }
    }
}

/// Where a path of `d` changes on diagonal `k` ends at most, given those of `d - 1`.
fn furthest(
    ends: &[isize],
    middle: isize,
    d: isize,
    k: isize,
    (n, m): (isize, isize),
    same: impl Fn(usize, usize) -> bool,
) -> isize {
    let end = |k: isize| ends[(middle + k) as usize];
    let mut x = if k == -d || (k != d && end(k - 1) < end(k + 1)) {
        end(k + 1)
    } else {
        end(k - 1) + 1
    };
    if x < 0 || x > n || x - k > m {
        return NOWHERE;
    }
    while x < n && x - k < m && same(x as usize, (x - k) as usize) {
        x += 1;
    }
    x
}

/// The script with these changes; where both sides change, the deletions come first.
fn script(a_changed: &[bool], b_changed: &[bool]) -> Vec<Op> {
    let mut ops = Vec::with_capacity(a_changed.len() + b_changed.len());
    let mut new = b_changed.iter();
    let mut insert = |ops: &mut Vec<Op>| {
        let run = new.by_ref().take_while(|changed| **changed);
        ops.extend(run.map(|_| Op::Ins));
    };
    for deleted in a_changed {
        if *deleted {
            ops.push(Op::Del);
        } else {
            insert(&mut ops);
            ops.push(Op::Eq);
        }
    }
    insert(&mut ops);
    ops
}

/// Lines of one side that the other does not have.
#[derive(Clone, Copy)]
struct Change {
    start: usize,
    len: usize,
    /// How many unchanged lines stand before it; both sides count the same.
    before: usize,
}

/// The changes of one side, `own`, in a script.
fn changes(ops: &[Op], own: Op) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let (mut line, mut before) = (0, 0);
    for op in ops {
        if *op == own {
            match changes.last_mut() {
                Some(change) if change.before == before => change.len += 1,
                _ => changes.push(Change {
                    start: line,
                    len: 1,
                    before,
                }),
            }
        }
        line += usize::from(*op == own || *op == Op::Eq);
        before += usize::from(*op == Op::Eq);
    }
    changes
}

/// Moves the changes that fit in more than one place. `a_same` and `b_same` compare two lines
/// of one side.
///
/// - Lines `s..e` fit one line lower when line `s` is equal to line `e`, and one line higher
///   when line `s - 1` is equal to line `e - 1`.
/// - Changes of a side that can touch are one change.
/// - Of the places where the other side has a change too, the lowest is taken; without any,
///   the lowest of all. The places in `b` are chosen with those in `a` known.
pub(super) fn settle(
    ops: &[Op],
    a_same: impl Fn(usize, usize) -> bool,
    b_same: impl Fn(usize, usize) -> bool,
) -> Vec<Op> {
    let (a, b) = (changes(ops, Op::Del), changes(ops, Op::Ins));
    let unchanged = ops.iter().filter(|op| **op == Op::Eq).count();
    let a = place(&a, &b, unchanged, a_same);
    let b = place(&b, &a, unchanged, b_same);
    let mut settled = Vec::with_capacity(ops.len());
    let (mut a, mut b, mut done) = (a.iter().peekable(), b.iter().peekable(), 0);
    loop {
        let deleted = a.next_if(|change| change.before == done);
        let inserted = b.next_if(|change| change.before == done);
        settled.extend(std::iter::repeat_n(
            Op::Del,
            deleted.map_or(0, |change| change.len),
        ));
        settled.extend(std::iter::repeat_n(
            Op::Ins,
            inserted.map_or(0, |change| change.len),
        ));
        let next = [a.peek(), b.peek()]
            .into_iter()
            .flatten()
            .map(|change| change.before)
            .min();
        settled.extend(std::iter::repeat_n(
            Op::Eq,
            next.unwrap_or(unchanged) - done,
        ));
        match next {
            Some(next) => done = next,
            None => return settled,
        }
    }
}

/// A place for each change; `other` are the changes of the other side.
fn place(
    changes: &[Change],
    other: &[Change],
    unchanged: usize,
    same: impl Fn(usize, usize) -> bool,
) -> Vec<Change> {
    let mut placed: Vec<Change> = Vec::with_capacity(changes.len());
    let mut waiting = changes.iter().copied().peekable();
    while let Some(mut change) = waiting.next() {
        let (up, down) = loop {
            let Change { start, len, before } = change;
            let above = placed.last().map_or(0, |last| last.before);
            let up = (1..=before - above)
                .take_while(|n| same(start - n, start + len - n))
                .count();
            if let Some(last) = placed.pop_if(|last| last.before == before - up) {
                change = Change {
                    len: last.len + len,
                    ..last
                };
                continue;
            }
            let below = waiting.peek().map_or(unchanged, |next| next.before);
            let down = (0..below - before)
                .take_while(|n| same(start + n, start + len + n))
                .count();
            if let Some(next) = waiting.next_if(|next| next.before == before + down) {
                change = Change {
                    start: start + down,
                    len: len + next.len,
                    before: next.before,
                };
                continue;
            }
            break (up, down);
        };
        let lowest = change.before + down;
        let level = other[..other.partition_point(|other| other.before <= lowest)].last();
        let level = level
            .map(|other| other.before)
            .filter(|at| *at + up >= change.before);
        let before = level.unwrap_or(lowest);
        placed.push(Change {
            start: change.start + before - change.before,
            before,
            ..change
        });
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many lines stay, after a check that the script turns `a` into `b`.
    fn kept(a: &[u32], b: &[u32], cut: usize) -> usize {
        let all: Vec<u32> = a.iter().chain(b).copied().collect();
        let ops = myers(a, b, &all, cut);
        let (mut old, mut new) = (a.iter(), b.iter());
        for op in &ops {
            match op {
                Op::Eq => assert_eq!(old.next(), new.next()),
                Op::Del => assert!(old.next().is_some()),
                Op::Ins => assert!(new.next().is_some()),
            }
        }
        assert!(old.next().is_none() && new.next().is_none());
        ops.iter().filter(|op| **op == Op::Eq).count()
    }

    #[test]
    fn a_cut_search_goes_on_without_a_common_line() {
        let (a, b): (Vec<u32>, Vec<u32>) = ((0..2000).collect(), (5000..5900).collect());
        for cut in [1, 2, CUT] {
            assert_eq!(kept(&a, &b, cut), 0);
            assert_eq!(kept(&b, &a, cut), 0);
        }
    }

    #[test]
    fn a_cut_search_goes_on_with_one_common_line_far_from_the_middle() {
        let (a, mut b): (Vec<u32>, Vec<u32>) = ((0..2000).collect(), (5000..7000).collect());
        for (old, new) in [(3, 1990), (1990, 3), (1000, 1000), (0, 1999)] {
            let other = std::mem::replace(&mut b[new], a[old]);
            assert_eq!(kept(&a, &b, usize::MAX), 1);
            for cut in [1, 2, CUT] {
                assert!(kept(&a, &b, cut) <= 1);
            }
            b[new] = other;
        }
    }

    /// With few lines on one side most paths would leave the files before the cut.
    #[test]
    fn the_cut_is_never_outside_of_the_files() {
        let mut state = 5u32;
        let mut below = |limit: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) % limit
        };
        for (long, short) in [(3000, 1), (3000, 3), (3000, 40), (2000, 400), (1500, 1400)] {
            for kinds in [2, 30, 1000] {
                let a: Vec<u32> = (0..long).map(|_| below(kinds)).collect();
                let b: Vec<u32> = (0..short).map(|_| below(kinds)).collect();
                for cut in [1, 7, CUT] {
                    assert!(kept(&a, &b, cut) <= short);
                    assert!(kept(&b, &a, cut) <= short);
                }
            }
        }
    }

    #[test]
    fn a_script_of_twice_the_cut_is_the_shortest() {
        // Every second line of 512 is another one: 256 deletions and 256 insertions.
        let a: Vec<u32> = (0..512).collect();
        let b: Vec<u32> = a.iter().map(|n| n + (n % 2) * 1000).collect();
        assert_eq!(kept(&a, &b, CUT), 256);
    }
}
