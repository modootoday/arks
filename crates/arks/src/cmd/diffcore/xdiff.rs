//! Line diff engine for the diff core: edit scripts with git's diff
//! algorithm and whitespace options, and hunk grouping. The shortest script and the place
//! of a change are in `shortest`.
//!
//! Algorithms (git-diff `--diff-algorithm`): `myers` and `minimal` (the
//! greedy O((N+M)·D) shortest edit script; both are minimal here),
//! `patience` (unique common lines as anchors, recursing between them and
//! falling back to Myers), `histogram` (lowest-occurrence common regions,
//! falling back to Myers) and `--anchored=<text>` (patience whose anchors
//! must include the unique lines that start with `<text>`).
//!
//! Whitespace options compare normalised lines: `-w` drops all
//! whitespace, `-b` collapses runs and drops trailing whitespace,
//! `--ignore-space-at-eol` drops trailing whitespace and
//! `--ignore-cr-at-eol` drops one CR before the newline.
//!
//! Primary: <https://git-scm.com/docs/git-diff> (§Diff algorithm options),
//! <https://git-scm.com/docs/diff-options>.
//!
//! Partial: the indent heuristic (`--indent-heuristic`, git's default) is
//! not applied: a change that fits in more than one place stands where
//! `--no-indent-heuristic` puts it.

use super::shortest::{CUT, myers, settle, shortest_up_to};
use crate::cmd::bre::Bre;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// Above this many lines on both sides combined, fall back to one replace.
pub const MAX_LINES: usize = 400_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    Eq,
    Del,
    Ins,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Algo {
    #[default]
    Myers,
    Minimal,
    Patience,
    Histogram,
}

impl Algo {
    pub fn parse(v: &str) -> Option<Self> {
        Some(match v {
            "myers" | "default" => Algo::Myers,
            "minimal" => Algo::Minimal,
            "patience" => Algo::Patience,
            "histogram" => Algo::Histogram,
            _ => return None,
        })
    }
}

/// Line comparison and algorithm options.
#[derive(Clone, Debug, Default)]
pub struct LineOpts {
    pub algo: Algo,
    pub anchors: Vec<String>,
    pub ignore_all_space: bool,
    pub ignore_space_change: bool,
    pub ignore_space_at_eol: bool,
    pub ignore_cr_at_eol: bool,
    pub ignore_blank_lines: bool,
    pub ignore_regex: Vec<Bre>,
}

impl LineOpts {
    /// Returns true when line comparison uses raw byte identity (no whitespace normalization).
    #[inline]
    fn is_raw_identity(&self) -> bool {
        !self.ignore_all_space
            && !self.ignore_space_change
            && !self.ignore_space_at_eol
            && !self.ignore_cr_at_eol
    }

    /// Returns true when neither whitespace normalization nor blank-line/regex filtering is active,
    /// and a common beginning and end may be left out before the lines are counted.
    #[inline]
    pub(crate) fn is_plain_raw(&self) -> bool {
        self.is_raw_identity()
            && !self.ignore_blank_lines
            && self.ignore_regex.is_empty()
            && self.anchors.is_empty()
            && matches!(self.algo, Algo::Myers | Algo::Minimal)
    }

    /// Whether lines that differ may count as the same (`-w` and the like, `-I`).
    pub(crate) fn compares_lines_loosely(&self) -> bool {
        !self.is_raw_identity() || !self.ignore_regex.is_empty()
    }

    /// A line for `--ignore-blank-lines`: spaces are blank only where another option ignores them.
    pub(crate) fn is_blank(&self, line: &[u8]) -> bool {
        if self.is_raw_identity() {
            // A last line of one character without an end is blank too, as measured with git.
            return line.len() <= 1;
        }
        line.iter().all(is_space)
    }

    /// A line for `-I`. As measured with git, `^$` is found in every line that has an end.
    pub(crate) fn is_ignored_text(&self, line: &[u8]) -> bool {
        let (body, ended) = match line.strip_suffix(b"\n") {
            Some(body) => (body, true),
            None => (line, false),
        };
        let found = |r: &Bre| r.is_match(body) || ended && r.is_match(b"");
        self.ignore_regex.iter().any(found)
    }

    /// After how many changes a search is cut: never with `--minimal`.
    fn cut(&self) -> usize {
        match self.algo {
            Algo::Minimal => usize::MAX,
            _ => CUT,
        }
    }

    /// Comparison key of one line. Where space at the end is ignored, so is a missing newline.
    /// Zero-allocation fast path when no whitespace/CR normalization flags are active.
    fn key<'a>(&self, line: &'a [u8]) -> Cow<'a, [u8]> {
        if self.is_raw_identity() {
            return Cow::Borrowed(line);
        }
        let mut body = line.strip_suffix(b"\n").unwrap_or(line);
        // A carriage return is at the end of a line only where the line has an end.
        let ended = body.len() < line.len();
        if self.ignore_cr_at_eol && ended {
            body = body.strip_suffix(b"\r").unwrap_or(body);
        }
        let k: Vec<u8> = if self.ignore_all_space {
            body.iter().copied().filter(|c| !is_space(c)).collect()
        } else if self.ignore_space_change {
            let trimmed = trim_end_ws(body);
            let mut v = Vec::with_capacity(trimmed.len());
            let mut in_ws = false;
            for &c in trimmed {
                if is_space(&c) {
                    if !in_ws {
                        v.push(b' ');
                    }
                    in_ws = true;
                } else {
                    v.push(c);
                    in_ws = false;
                }
            }
            v
        } else if self.ignore_space_at_eol {
            let trimmed = trim_end_ws(body);
            let mut v = Vec::with_capacity(trimmed.len());
            v.extend_from_slice(trimmed);
            v
        } else {
            let mut v = Vec::with_capacity(body.len());
            v.extend_from_slice(body);
            v
        };
        Cow::Owned(k)
    }
}

/// What `-w` and the like, `--ignore-blank-lines` and `--word-diff` take as space. A form feed
/// and a vertical tab are text there.
pub(crate) fn is_space(c: &u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_end_ws(b: &[u8]) -> &[u8] {
    let mut e = b.len();
    while e > 0 && is_space(&b[e - 1]) {
        e -= 1;
    }
    &b[..e]
}

/// Lines including their trailing `\n` (last line may lack it).
pub fn split_lines(b: &[u8]) -> Vec<&[u8]> {
    if b.is_empty() {
        return Vec::new();
    }
    b.split_inclusive(|c| *c == b'\n').collect()
}

/// git's binary heuristic: a NUL byte in the first 8000 bytes.
pub fn is_binary(b: &[u8]) -> bool {
    b[..b.len().min(8000)].contains(&0)
}

/// Edit script turning `a` into `b` (one op per consumed line), with git's
/// order of deletions before insertions inside a change run.
pub fn diff_lines<'l>(a: &[&'l [u8]], b: &[&'l [u8]], o: &LineOpts) -> Vec<Op> {
    if a.len() + b.len() > MAX_LINES {
        let mut s = vec![Op::Del; a.len()];
        s.extend(std::iter::repeat_n(Op::Ins, b.len()));
        return s;
    }
    let mut ids: HashMap<Cow<'_, [u8]>, u32> = HashMap::default();
    let mut number = |lines: &[&'l [u8]]| -> Vec<u32> {
        let mut numbers = Vec::with_capacity(lines.len());
        for line in lines {
            let next = ids.len() as u32;
            numbers.push(*ids.entry(o.key(line)).or_insert(next));
        }
        numbers
    };
    let same = |x: &[u8], y: &[u8]| x == y || !o.is_raw_identity() && o.key(x) == o.key(y);
    // Myers' algorithm needs few numbers for the lines that are equal at both ends.
    let shortest = o.anchors.is_empty() && matches!(o.algo, Algo::Myers | Algo::Minimal);
    let (start, end) = if shortest && o.is_raw_identity() {
        common_ends(a, b, same)
    } else {
        (0, 0)
    };
    let ai = number(&a[start..a.len() - end]);
    let bi = number(&b[start..b.len() - end]);
    let ops = match o.algo {
        _ if shortest => {
            let mut ops = vec![Op::Eq; start];
            let ends = a[..start].iter().chain(&a[a.len() - end..]);
            let outside = found_in(ends, &ai, &bi, &ids);
            ops.extend(myers(&ai, &bi, &outside, o.cut()));
            ops.extend(std::iter::repeat_n(Op::Eq, end));
            ops
        }
        Algo::Histogram if o.anchors.is_empty() => histogram(&ai, &bi),
        _ => {
            let anchored = |l: &&[u8]| o.anchors.iter().any(|t| l.starts_with(t.as_bytes()));
            let anchored: Vec<bool> = a.iter().map(anchored).collect();
            let mut ops = Vec::with_capacity(a.len() + b.len());
            patience(&ai, &bi, &anchored, &mut ops);
            ops
        }
    };
    settle(&ops, |i, j| same(a[i], a[j]), |i, j| same(b[i], b[j]))
}

/// How many lines are equal at the start of `a` and `b`, and how many of the others at the end.
fn common_ends(a: &[&[u8]], b: &[&[u8]], same: impl Fn(&[u8], &[u8]) -> bool) -> (usize, usize) {
    let start = a.iter().zip(b).take_while(|(x, y)| same(x, y)).count();
    let rest = a[start..].iter().rev().zip(b[start..].iter().rev());
    (start, rest.take_while(|(x, y)| same(x, y)).count())
}

/// The numbers of the lines in `ends` that `a` or `b` have as well; none if `a` and `b` have no
/// line in common, for then all of their lines are changed.
fn found_in<'a>(
    ends: impl Iterator<Item = &'a &'a [u8]>,
    a: &[u32],
    b: &[u32],
    ids: &HashMap<Cow<'_, [u8]>, u32>,
) -> Vec<u32> {
    let old: HashSet<u32> = a.iter().copied().collect();
    if !b.iter().any(|line| old.contains(line)) {
        return Vec::new();
    }
    // Most lines are told apart by their length and two bytes.
    let look = |line: &[u8]| {
        let byte = |at: usize| usize::from(line.get(at).copied().unwrap_or(0));
        (line.len() * 961 + byte(line.len() / 2) * 31 + byte(line.len().wrapping_sub(2))) % 4096
    };
    let mut looks = [false; 4096];
    ids.keys().for_each(|line| looks[look(line)] = true);
    ends.filter(|line| looks[look(line)])
        .filter_map(|line| ids.get(*line).copied())
        .collect()
}

/// Patience diff: splits at the lines that are there once on both sides, as many as keep
/// their order, and goes on between them; a stretch without such lines is left to Myers.
/// Equal lines next to such a line belong to it, and those at the start to the start. Where
/// some of these lines are `anchored`, only those count, and an earlier one is kept first.
fn patience(a: &[u32], b: &[u32], anchored: &[bool], out: &mut Vec<Op>) {
    let mut places: HashMap<u32, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (at, line) in a.iter().enumerate() {
        places.entry(*line).or_default().0.push(at);
    }
    for (at, line) in b.iter().enumerate() {
        places.entry(*line).or_default().1.push(at);
    }
    let once = |(old, new): &(Vec<usize>, Vec<usize>)| match (&old[..], &new[..]) {
        ([old], [new]) => Some((*old, *new)),
        _ => None,
    };
    let mut pairs: Vec<(usize, usize)> = places.values().filter_map(once).collect();
    pairs.sort_unstable();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for pair in pairs.iter().filter(|(old, _)| anchored[*old]) {
        if kept.last().is_none_or(|last| last.1 < pair.1) {
            kept.push(*pair);
        }
    }
    if kept.is_empty() {
        kept = lis(&pairs);
    }
    if pairs.is_empty() {
        out.extend(myers(a, b, &[], CUT));
        return;
    }
    let same = |(x, y): &(&u32, &u32)| x == y;
    let start = a.iter().zip(b).take_while(same).count();
    out.extend(std::iter::repeat_n(Op::Eq, start));
    let (mut old, mut new) = (start, start);
    for (i, j) in kept {
        if i < old {
            continue;
        }
        let before = (a[old..i].iter().rev()).zip(b[new..j].iter().rev());
        let (from, after) = (before.take_while(same).count(), a[i..].iter().zip(&b[j..]));
        let run = from + after.take_while(same).count();
        let (i, j) = (i - from, j - from);
        patience(&a[old..i], &b[new..j], &anchored[old..i], out);
        out.extend(std::iter::repeat_n(Op::Eq, run));
        (old, new) = (i + run, j + run);
    }
    patience(&a[old..], &b[new..], &anchored[old..], out);
}

/// Longest run of pairs increasing in both coordinates (pairs sorted by a).
pub(crate) fn lis(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; pairs.len()];
    for (k, &(_, j)) in pairs.iter().enumerate() {
        let pos = tails.partition_point(|&t| pairs[t].1 < j);
        if pos > 0 {
            prev[k] = Some(tails[pos - 1]);
        }
        if pos == tails.len() {
            tails.push(k);
        } else {
            tails[pos] = k;
        }
    }
    let mut out = Vec::new();
    let mut cur = tails.last().copied();
    while let Some(k) = cur {
        out.push(pairs[k]);
        cur = prev[k];
    }
    out.reverse();
    out
}

/// A line that stands more often than this in the old side is no place to split at.
const MOST_COPIES: usize = 64;

/// The places of every line in one stretch of the old side.
struct Places {
    /// By line: how often it is there, and its first place.
    lines: Vec<(usize, usize)>,
    /// By place: the next place of the same line.
    next: Vec<usize>,
}

impl Places {
    fn read(&mut self, a: &[u32], old: &Range<usize>) {
        for at in old.clone().rev() {
            let (copies, first) = &mut self.lines[a[at] as usize];
            self.next[at] = *first;
            (*copies, *first) = (*copies + 1, at);
        }
    }

    fn forget(&mut self, a: &[u32], old: &Range<usize>) {
        for at in old.clone() {
            self.lines[a[at] as usize] = (0, 0);
        }
    }

    fn copies(&self, line: u32) -> usize {
        self.lines[line as usize].0
    }

    /// The run of common lines to split at, as its place in the old and in the new side; its
    /// rarest line decides, then its length. `Err` tells whether any line is common.
    fn split(
        &self,
        (a, old): (&[u32], &Range<usize>),
        (b, new): (&[u32], &Range<usize>),
    ) -> Result<(Range<usize>, Range<usize>), bool> {
        let mut best = None;
        let (mut length, mut rarest) = (0, MOST_COPIES);
        let mut common = false;
        let mut from = new.start;
        while from < new.end {
            let (copies, mut place) = self.lines[b[from] as usize];
            let mut after = from + 1;
            common |= copies > 0;
            // The places inside of a run that was looked at give the same run or a part of it.
            let mut seen = old.start;
            for _ in 0..if copies > rarest { 0 } else { copies } {
                let at = place;
                place = self.next[at];
                if at < seen {
                    continue;
                }
                let same = |(x, y): &(&u32, &u32)| x == y;
                let left = (a[old.start..at].iter().rev())
                    .zip(b[new.start..from].iter().rev())
                    .take_while(same);
                let right = (a[at..old.end].iter())
                    .zip(&b[from..new.end])
                    .take_while(same);
                let run = at - left.count()..at + right.count();
                let start = from - (at - run.start);
                seen = run.end;
                after = after.max(start + run.len());
                let copies = run.clone().map(|at| self.copies(a[at])).min().unwrap_or(0);
                if run.len() > length || copies < rarest {
                    (length, rarest) = (run.len(), copies);
                    best = Some((run, start..start + length));
                }
            }
            from = after;
        }
        best.ok_or(common)
    }
}

/// Histogram diff: splits both sides at a run of common lines that are rare in the old side,
/// and goes on before and after it. Where all common lines have too many copies, Myers.
///
/// Cite: <https://archive.eclipse.org/jgit/docs/jgit-2.0.0.201206130900-r/apidocs/org/eclipse/jgit/diff/HistogramDiff.html>.
/// Of two runs the later one in the new side is taken if it is longer or has a rarer line,
/// which gives the line counts of git 2.43.0.
fn histogram(a: &[u32], b: &[u32]) -> Vec<Op> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let lines = a.iter().chain(b).max().map_or(0, |line| *line as usize + 1);
    let mut places = Places {
        lines: vec![(0, 0); lines],
        next: vec![0; a.len()],
    };
    // What is still to do, the first stretch last; a common run has no `Some`.
    let mut todo = vec![(0..a.len(), Some(0..b.len()))];
    while let Some((old, new)) = todo.pop() {
        let Some(new) = new else {
            out.extend(old.map(|_| Op::Eq));
            continue;
        };
        let mut split = Err(false);
        if !old.is_empty() && !new.is_empty() {
            places.read(a, &old);
            split = places.split((a, &old), (b, &new));
            places.forget(a, &old);
        }
        match split {
            Ok((run, start)) => {
                todo.push((run.end..old.end, Some(start.end..new.end)));
                todo.push((run.clone(), None));
                todo.push((old.start..run.start, Some(new.start..start.start)));
            }
            Err(true) => out.extend(myers(&a[old], &b[new], &[], CUT)),
            Err(false) => {
                out.extend(old.map(|_| Op::Del));
                out.extend(new.map(|_| Op::Ins));
            }
        }
    }
    out
}

/// Inserted / deleted line counts of an edit script.
pub fn count(ops: &[Op]) -> (usize, usize) {
    let ins = ops.iter().filter(|o| **o == Op::Ins).count();
    let del = ops.iter().filter(|o| **o == Op::Del).count();
    (ins, del)
}

/// One hunk: op index range plus the line positions where it starts.
#[derive(Debug, Clone, Copy)]
pub struct Hunk {
    pub start: usize,
    pub end: usize,
    pub a0: usize,
    pub b0: usize,
    pub a_len: usize,
    pub b_len: usize,
}

/// Hunk grouping knobs (`-U`, `--inter-hunk-context`, `-W`).
#[derive(Debug, Clone, Copy)]
pub struct HunkOpts {
    pub context: usize,
    pub inter: usize,
    pub function_context: bool,
}

/// Positions `(ai, bi)` before each op (plus the end position).
pub fn positions(ops: &[Op]) -> Vec<(usize, usize)> {
    let mut pos = Vec::with_capacity(ops.len() + 1);
    let (mut ai, mut bi) = (0usize, 0usize);
    for op in ops {
        pos.push((ai, bi));
        match op {
            Op::Eq => {
                ai += 1;
                bi += 1;
            }
            Op::Del => ai += 1,
            Op::Ins => bi += 1,
        }
    }
    pos.push((ai, bi));
    pos
}

/// Group change runs into hunks. `ignorable(i)` marks change ops that
/// `--ignore-blank-lines` / `-I` drop when no other change is near.
pub fn hunks(
    ops: &[Op],
    a: &[&[u8]],
    ho: HunkOpts,
    ignorable: &dyn Fn(usize, usize) -> bool,
    is_func: &dyn Fn(&[u8]) -> bool,
) -> Vec<Hunk> {
    let pos = positions(ops);
    // Change runs as (first op, last op).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        if ops[i] == Op::Eq {
            i += 1;
            continue;
        }
        let s = i;
        while i < ops.len() && ops[i] != Op::Eq {
            i += 1;
        }
        if !ignorable(s, i) {
            runs.push((s, i - 1));
        }
    }
    let ctx = ho.context;
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for (s, e) in runs {
        match groups.last_mut() {
            Some((_, end)) if s <= *end + 2 * ctx + ho.inter + 1 => *end = e,
            _ => groups.push((s, e)),
        }
    }
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (first, last) in groups {
        let mut start = first.saturating_sub(ctx);
        let mut end = (last + ctx + 1).min(ops.len());
        if ho.function_context {
            // Extend back to the function header line before the change
            // and forward to just before the next header.
            let (a_first, _) = pos[first];
            let mut fstart = a_first;
            loop {
                if fstart < a.len() && is_func(a[fstart]) && fstart <= a_first {
                    break;
                }
                if fstart == 0 {
                    break;
                }
                fstart -= 1;
            }
            while start > 0 && pos[start].0 > fstart {
                start -= 1;
            }
            let (a_last, _) = pos[last + 1];
            let mut fend = a_last;
            while fend < a.len() && !is_func(a[fend]) {
                fend += 1;
            }
            // Blank lines before the next function belong to neither.
            while fend > a_last && a[fend - 1].iter().all(|c| c.is_ascii_whitespace()) {
                fend -= 1;
            }
            while end < ops.len() && pos[end].0 < fend {
                end += 1;
            }
        }
        match out.last_mut() {
            Some((_, pend)) if start <= *pend => *pend = end.max(*pend),
            _ => out.push((start, end)),
        }
    }
    out.into_iter()
        .map(|(start, end)| {
            let (a0, b0) = pos[start];
            let a_len = ops[start..end].iter().filter(|o| **o != Op::Ins).count();
            let b_len = ops[start..end].iter().filter(|o| **o != Op::Del).count();
            Hunk {
                start,
                end,
                a0,
                b0,
                a_len,
                b_len,
            }
        })
        .collect()
}

/// Count lines in `b` identically to `split_lines(b).len()` without allocating.
#[inline]
pub fn count_lines_bytes(b: &[u8]) -> usize {
    if b.is_empty() {
        return 0;
    }
    let nl = b.iter().filter(|&&c| c == b'\n').count();
    if b.ends_with(b"\n") { nl } else { nl + 1 }
}

/// Compute `(insertions, deletions)` for diffstat without allocating Myers
/// backtracking traces or splitting unchanged prefix/suffix regions when
/// standard raw-identity Myers/Minimal options are active.
pub fn stat_counts(a: &[u8], b: &[u8], o: &LineOpts) -> (usize, usize) {
    if a == b {
        return (0, 0);
    }
    let raw_simple = o.is_raw_identity() && !o.ignore_blank_lines && o.ignore_regex.is_empty();
    if !raw_simple || !o.anchors.is_empty() || !matches!(o.algo, Algo::Myers | Algo::Minimal) {
        let (al, bl) = (split_lines(a), split_lines(b));
        let ops = diff_lines(&al, &bl, o);
        return count(&ops);
    }
    if a.is_empty() {
        return (count_lines_bytes(b), 0);
    }
    if b.is_empty() {
        return (0, count_lines_bytes(a));
    }

    // 1. Trim byte-identical line-aligned prefix and suffix before splitting lines.
    let pre_bytes = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let pre_cut = if pre_bytes == 0 {
        0
    } else {
        a[..pre_bytes]
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |k| k + 1)
    };
    let rem_a = &a[pre_cut..];
    let rem_b = &b[pre_cut..];
    let suf_bytes = rem_a
        .iter()
        .rev()
        .zip(rem_b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let suf_cut = if suf_bytes == 0 {
        0
    } else {
        let sa = rem_a.len() - suf_bytes;
        let sb = rem_b.len() - suf_bytes;
        if (sa == 0 || rem_a[sa - 1] == b'\n') && (sb == 0 || rem_b[sb - 1] == b'\n') {
            suf_bytes
        } else if let Some(k) = rem_a[sa..].iter().position(|&c| c == b'\n') {
            suf_bytes - (k + 1)
        } else {
            0
        }
    };
    let mid_a = &rem_a[..rem_a.len() - suf_cut];
    let mid_b = &rem_b[..rem_b.len() - suf_cut];
    if mid_a.is_empty() {
        return (count_lines_bytes(mid_b), 0);
    }
    if mid_b.is_empty() {
        return (0, count_lines_bytes(mid_a));
    }

    let ra = split_lines(mid_a);
    let rb = split_lines(mid_b);
    if ra.len() + rb.len() > MAX_LINES {
        return (rb.len(), ra.len());
    }

    // 2. Intern lines and leave out the lines that the other side does not have:
    //    any line not present on the other side can never be `Op::Eq`, so counting it
    //    directly preserves exact shortest-edit (ins, del) while shrinking Myers D.
    let mut ids: HashMap<&[u8], (u32, u8)> = HashMap::with_capacity(ra.len().max(rb.len()));
    let mut ai = Vec::with_capacity(ra.len());
    for &l in &ra {
        let next_id = ids.len() as u32;
        let e = ids.entry(l).or_insert((next_id, 0));
        e.1 |= 1;
        ai.push(e.0);
    }
    let mut bi = Vec::with_capacity(rb.len());
    let mut ins_absent = 0usize;
    for &l in &rb {
        if let Some(e) = ids.get_mut(l) {
            e.1 |= 2;
            bi.push(e.0);
        } else {
            ins_absent += 1;
        }
    }
    // Build fast lookup for IDs present in both sides (mask == 3).
    let mut both = vec![false; ids.len()];
    for &(id, mask) in ids.values() {
        if mask == 3 {
            both[id as usize] = true;
        }
    }
    let mut ca = Vec::with_capacity(ai.len());
    let mut del_absent = 0usize;
    for id in ai {
        if both[id as usize] {
            ca.push(id);
        } else {
            del_absent += 1;
        }
    }

    // The search for the patch may meet the left out lines too, so they count for its limit.
    let most = shortest_up_to(o.cut()).checked_sub(ins_absent + del_absent);
    match most.and_then(|most| myers_counts(&ca, &bi, most)) {
        Some((ins, del)) => (ins_absent + ins, del_absent + del),
        // The patch has a longer script than the shortest one, and the counts are its own.
        None => count(&diff_lines(&split_lines(a), &split_lines(b), o)),
    }
}

/// Linear-space Myers edit distance returning exact `(insertions, deletions)`
/// with zero O(D^2) trace allocations; nothing with more than `most` changes.
fn myers_counts(a: &[u32], b: &[u32], most: usize) -> Option<(usize, usize)> {
    let mut pre = 0usize;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let a = &a[pre..a.len() - suf];
    let b = &b[pre..b.len() - suf];
    if a.is_empty() || b.is_empty() {
        return Some((b.len(), a.len()));
    }
    let n = a.len() as isize;
    let m = b.len() as isize;
    let max = (n + m) as usize;
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    for d in 0..=max.min(most) as isize {
        let mut k = -d;
        while k <= d {
            let idx = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                let d_usize = d as usize;
                // d = ins + del and (b.len() - a.len()) = ins - del
                let ins = (d_usize as isize + (m - n)) as usize / 2;
                let del = d_usize - ins;
                return Some((ins, del));
            }
            k += 2;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(a: &str, b: &str, o: &LineOpts) -> Vec<Op> {
        diff_lines(&split_lines(a.as_bytes()), &split_lines(b.as_bytes()), o)
    }

    #[test]
    fn myers_basic() {
        let ops = run("a\nb\nc\n", "a\nx\nc\n", &LineOpts::default());
        assert_eq!(ops, vec![Op::Eq, Op::Del, Op::Ins, Op::Eq]);
    }

    #[test]
    fn whitespace_all_ignores_spaces() {
        let o = LineOpts {
            ignore_all_space: true,
            ..Default::default()
        };
        assert_eq!(run("a  b\n", "ab\n", &o), vec![Op::Eq]);
    }

    #[test]
    fn patience_uses_unique_anchor() {
        let o = LineOpts {
            algo: Algo::Patience,
            ..Default::default()
        };
        let ops = run("x\nu\ny\n", "y\nu\nx\n", &o);
        assert_eq!(count(&ops), (2, 2));
    }

    #[test]
    fn single_line_edit_short_circuit_parity_across_algorithms() {
        let cases = [
            ("only-a\n", "only-b\n", vec![Op::Del, Op::Ins]),
            (
                "a\nb\nc\n",
                "x\nb\nc\n",
                vec![Op::Del, Op::Ins, Op::Eq, Op::Eq],
            ),
            (
                "a\nb\nc\nd\n",
                "a\nb\nX\nd\n",
                vec![Op::Eq, Op::Eq, Op::Del, Op::Ins, Op::Eq],
            ),
            (
                "a\nb\nc\n",
                "a\nb\nz\n",
                vec![Op::Eq, Op::Eq, Op::Del, Op::Ins],
            ),
            ("no-nl-a", "no-nl-b", vec![Op::Del, Op::Ins]),
        ];
        for algo in [Algo::Myers, Algo::Minimal, Algo::Patience, Algo::Histogram] {
            let o = LineOpts {
                algo,
                ..Default::default()
            };
            for (a, b, expected) in &cases {
                let got = run(a, b, &o);
                assert_eq!(&got, expected, "algo={algo:?} a={a:?} b={b:?}");
                // Verify exact parity with direct Myers on interned IDs.
                let al = split_lines(a.as_bytes());
                let bl = split_lines(b.as_bytes());
                let mut ids: HashMap<&[u8], u32> = HashMap::new();
                let ai: Vec<u32> = al
                    .iter()
                    .map(|l| {
                        let n = ids.len() as u32;
                        *ids.entry(*l).or_insert(n)
                    })
                    .collect();
                let bi: Vec<u32> = bl
                    .iter()
                    .map(|l| {
                        let n = ids.len() as u32;
                        *ids.entry(*l).or_insert(n)
                    })
                    .collect();
                assert_eq!(got, myers(&ai, &bi, &[], usize::MAX));
            }
        }
    }

    #[test]
    fn single_line_edit_respects_whitespace_options() {
        let ws_opts = [
            (
                LineOpts {
                    ignore_all_space: true,
                    ..Default::default()
                },
                "a\nfoo  bar\nc\n",
                "a\nfoobar\nc\n",
            ),
            (
                LineOpts {
                    ignore_space_change: true,
                    ..Default::default()
                },
                "a\nfoo   bar\nc\n",
                "a\nfoo bar\nc\n",
            ),
            (
                LineOpts {
                    ignore_space_at_eol: true,
                    ..Default::default()
                },
                "a\nfoo   \nc\n",
                "a\nfoo\nc\n",
            ),
            (
                LineOpts {
                    ignore_cr_at_eol: true,
                    ..Default::default()
                },
                "a\nfoo\r\nc\n",
                "a\nfoo\nc\n",
            ),
        ];
        for (o, a, b) in ws_opts {
            assert_eq!(run(a, b, &o), vec![Op::Eq, Op::Eq, Op::Eq]);
        }
    }

    /// Files of very different length with common lines at both ends: some of the lines
    /// between them stand in the ends only, and the script passes the limit through those.
    #[test]
    fn the_counts_are_those_of_the_patch_above_the_limit() {
        let mut state = 3u32;
        let mut below = |limit: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) % limit
        };
        for case in 0..60 {
            let kinds = [3, 10, 200, 400][case % 4];
            let mut lines = |n: u32| -> Vec<u32> { (0..n).map(|_| below(kinds)).collect() };
            let (start, end) = (lines(150), lines(150));
            let (long, short) = (lines(700), lines([1, 30, 300][case % 3]));
            let text = |middle: &[u32]| -> String {
                let all = start.iter().chain(middle).chain(&end);
                all.map(|line| format!("{line}\n")).collect()
            };
            let (a, b) = (text(&long), text(&short));
            for algo in [Algo::Myers, Algo::Minimal] {
                let o = LineOpts {
                    algo,
                    ..Default::default()
                };
                for (a, b) in [(&a, &b), (&b, &a)] {
                    let patch = count(&run(a, b, &o));
                    let counts = stat_counts(a.as_bytes(), b.as_bytes(), &o);
                    assert_eq!(counts, patch, "case {case}, {algo:?}");
                }
            }
        }
    }

    #[test]
    fn stat_counts_matches_full_diff_lines_across_edge_cases() {
        let o = LineOpts::default();
        let cases = [
            ("", ""),
            ("", "a\nb\n"),
            ("a\nb\n", ""),
            ("", "no-nl"),
            ("no-nl", ""),
            ("a\nb\nc", "a\nb\nc\n"),
            ("a\nb\nc\n", "a\nb\nc"),
            ("a\nb\nc\n", "a\nx\nc\n"),
            ("a\nb\nc\n", "c\nb\na\n"),
            ("a\na\nb\na\n", "a\nb\na\na\n"),
            ("x\ny", "x\nz\ny"),
            (
                "p1\np2\nold1\nold2\ns1\ns2\n",
                "p1\np2\nnew1\nnew2\nnew3\ns1\ns2\n",
            ),
            ("a\nb\nc\nd\ne\n", "b\nc\nf\ng\ne\nh\n"),
        ];
        for (a, b) in cases {
            let expected = count(&run(a, b, &o));
            let got = stat_counts(a.as_bytes(), b.as_bytes(), &o);
            assert_eq!(got, expected, "mismatch for a={a:?} b={b:?}");
        }
    }
}
