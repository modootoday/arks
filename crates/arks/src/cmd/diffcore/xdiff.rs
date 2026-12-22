//! Line diff engine for the diff core: edit scripts with git's diff
//! algorithm and whitespace options, and hunk grouping.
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
//! not applied: ambiguous change groups keep the position the edit script
//! gives them.

use crate::cmd::bre::Bre;
use std::borrow::Cow;
use std::collections::HashMap;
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
            && self.algo != Algo::Histogram
    }

    /// Comparison key of one line (newline presence is kept).
    /// Zero-allocation fast path when no whitespace/CR normalization flags are active.
    fn key<'a>(&self, line: &'a [u8]) -> Cow<'a, [u8]> {
        if self.is_raw_identity() {
            return Cow::Borrowed(line);
        }
        let (body, nl) = match line.strip_suffix(b"\n") {
            Some(b) => (b, true),
            None => (line, false),
        };
        let mut body = body;
        if (self.ignore_cr_at_eol || self.ignore_all_space || self.ignore_space_change)
            && let Some(b) = body.strip_suffix(b"\r")
        {
            body = b;
        }
        let mut k: Vec<u8> = if self.ignore_all_space {
            body.iter()
                .copied()
                .filter(|c| !c.is_ascii_whitespace())
                .collect()
        } else if self.ignore_space_change {
            let trimmed = trim_end_ws(body);
            let mut v = Vec::with_capacity(trimmed.len() + usize::from(nl));
            let mut in_ws = false;
            for &c in trimmed {
                if c.is_ascii_whitespace() {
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
            let mut v = Vec::with_capacity(trimmed.len() + usize::from(nl));
            v.extend_from_slice(trimmed);
            v
        } else {
            let mut v = Vec::with_capacity(body.len() + usize::from(nl));
            v.extend_from_slice(body);
            v
        };
        if nl {
            k.push(b'\n');
        }
        Cow::Owned(k)
    }
}

fn trim_end_ws(b: &[u8]) -> &[u8] {
    let mut e = b.len();
    while e > 0 && b[e - 1].is_ascii_whitespace() {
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
pub fn diff_lines(a: &[&[u8]], b: &[&[u8]], o: &LineOpts) -> Vec<Op> {
    if a.len() + b.len() > MAX_LINES {
        let mut s = vec![Op::Del; a.len()];
        s.extend(std::iter::repeat_n(Op::Ins, b.len()));
        return s;
    }
    // Trim byte-identical common prefix and suffix before hashing/interning. Not for
    // `histogram`: copies of a line count there wherever they stand.
    let trim = o.algo != Algo::Histogram;
    let mut pre = 0usize;
    while trim && pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0usize;
    while trim
        && suf < a.len() - pre
        && suf < b.len() - pre
        && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let (ra, rb) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    if ra.is_empty() || rb.is_empty() {
        let mut ops = Vec::with_capacity(pre + ra.len() + rb.len() + suf);
        ops.extend(std::iter::repeat_n(Op::Eq, pre));
        ops.extend(std::iter::repeat_n(Op::Del, ra.len()));
        ops.extend(std::iter::repeat_n(Op::Ins, rb.len()));
        ops.extend(std::iter::repeat_n(Op::Eq, suf));
        return ops;
    }
    if ra.len() == 1 && rb.len() == 1 && ra != rb && o.is_raw_identity() {
        let mut ops = Vec::with_capacity(pre + 2 + suf);
        ops.extend(std::iter::repeat_n(Op::Eq, pre));
        ops.push(Op::Del);
        ops.push(Op::Ins);
        ops.extend(std::iter::repeat_n(Op::Eq, suf));
        return ops;
    }
    let mut ids: HashMap<Cow<'_, [u8]>, u32> = HashMap::with_capacity(ra.len().max(rb.len()));
    let mut ai = Vec::with_capacity(ra.len());
    for &l in ra {
        let k = o.key(l);
        let n = ids.len() as u32;
        ai.push(*ids.entry(k).or_insert(n));
    }
    let mut bi = Vec::with_capacity(rb.len());
    for &l in rb {
        let k = o.key(l);
        let n = ids.len() as u32;
        bi.push(*ids.entry(k).or_insert(n));
    }
    let mut inner = Vec::with_capacity(ra.len() + rb.len());
    match o.algo {
        Algo::Myers | Algo::Minimal if o.anchors.is_empty() => {
            inner = myers(&ai, &bi);
        }
        Algo::Histogram if o.anchors.is_empty() => histogram(&ai, &bi, &mut inner),
        _ => {
            let anchored: Vec<bool> = ra
                .iter()
                .map(|l| o.anchors.iter().any(|t| l.starts_with(t.as_bytes())))
                .collect();
            patience(&ai, &bi, &anchored, &mut inner)
        }
    }
    let mut ops = Vec::with_capacity(pre + inner.len() + suf);
    ops.extend(std::iter::repeat_n(Op::Eq, pre));
    ops.extend(inner);
    ops.extend(std::iter::repeat_n(Op::Eq, suf));
    normalize_runs(&mut ops);
    ops
}

/// Myers' greedy shortest edit script with compact O(D^2) trace backtracking.
fn myers(a: &[u32], b: &[u32]) -> Vec<Op> {
    // Common prefix / suffix are trivially equal.
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let (a, b) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mut ops = Vec::with_capacity(pre + a.len() + b.len() + suf);
    ops.extend(std::iter::repeat_n(Op::Eq, pre));
    let n = a.len() as isize;
    let m = b.len() as isize;
    if n == 0 || m == 0 {
        ops.extend(std::iter::repeat_n(Op::Del, a.len()));
        ops.extend(std::iter::repeat_n(Op::Ins, b.len()));
        ops.extend(std::iter::repeat_n(Op::Eq, suf));
        return ops;
    }
    let max = (n + m) as usize;
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    // Compact trace: at step d, store only v[(off - d)..=(off + d)] (length 2*d + 1).
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut final_d = 0isize;
    'outer: for d in 0..=max as isize {
        let lo = (off - d) as usize;
        let hi = (off + d) as usize;
        trace.push(v[lo..=hi].to_vec());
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
                final_d = d;
                break 'outer;
            }
            k += 2;
        }
    }
    let mut rev = Vec::with_capacity(a.len() + b.len());
    let (mut x, mut y) = (n, m);
    for d in (1..=final_d).rev() {
        let vt = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && vt[(k - 1 + d) as usize] < vt[(k + 1 + d) as usize]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = vt[(prev_k + d) as usize];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            rev.push(Op::Eq);
            x -= 1;
            y -= 1;
        }
        rev.push(if x == prev_x { Op::Ins } else { Op::Del });
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        rev.push(Op::Eq);
        x -= 1;
        y -= 1;
    }
    rev.reverse();
    ops.extend(rev);
    ops.extend(std::iter::repeat_n(Op::Eq, suf));
    ops
}

/// Patience diff: unique common lines (longest increasing run of them) as
/// anchors; ranges without anchors fall back to Myers.
fn patience(a: &[u32], b: &[u32], anchored: &[bool], out: &mut Vec<Op>) {
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre] == b[pre] {
        pre += 1;
    }
    out.extend(std::iter::repeat_n(Op::Eq, pre));
    let mut suf = 0;
    while suf < a.len() - pre && suf < b.len() - pre && a[a.len() - 1 - suf] == b[b.len() - 1 - suf]
    {
        suf += 1;
    }
    let (ra, rb) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let anch = &anchored[pre..anchored.len() - suf];
    if ra.is_empty() || rb.is_empty() {
        out.extend(std::iter::repeat_n(Op::Del, ra.len()));
        out.extend(std::iter::repeat_n(Op::Ins, rb.len()));
    } else {
        let mut count: HashMap<u32, (usize, usize, usize)> = HashMap::new();
        for (i, x) in ra.iter().enumerate() {
            let e = count.entry(*x).or_insert((0, 0, i));
            e.0 += 1;
            e.2 = i;
        }
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        let mut bcount: HashMap<u32, (usize, usize)> = HashMap::new();
        for (j, y) in rb.iter().enumerate() {
            let e = bcount.entry(*y).or_insert((0, j));
            e.0 += 1;
        }
        for (j, y) in rb.iter().enumerate() {
            if let (Some(&(1, _, i)), Some(&(1, _))) = (count.get(y), bcount.get(y)) {
                pairs.push((i, j));
            }
        }
        pairs.sort();
        // Anchored lines must stay: if any unique pair is anchored, take
        // the increasing run among the anchored pairs only.
        let anchored_pairs: Vec<(usize, usize)> =
            pairs.iter().copied().filter(|(i, _)| anch[*i]).collect();
        let chosen = if anchored_pairs.is_empty() {
            lis(&pairs)
        } else {
            lis(&anchored_pairs)
        };
        if chosen.is_empty() {
            out.extend(myers(ra, rb));
        } else {
            let (mut ai, mut bi) = (0, 0);
            for (i, j) in chosen {
                patience(&ra[ai..i], &rb[bi..j], &anch[ai..i], out);
                out.push(Op::Eq);
                ai = i + 1;
                bi = j + 1;
            }
            patience(&ra[ai..], &rb[bi..], &anch[ai..], out);
        }
    }
    out.extend(std::iter::repeat_n(Op::Eq, suf));
}

/// Longest run of pairs increasing in both coordinates (pairs sorted by a).
fn lis(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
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
fn histogram(a: &[u32], b: &[u32], out: &mut Vec<Op>) {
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
            Err(true) => out.extend(myers(&a[old], &b[new])),
            Err(false) => {
                out.extend(old.map(|_| Op::Del));
                out.extend(new.map(|_| Op::Ins));
            }
        }
    }
}

/// Inside each change run, deletions come before insertions.
fn normalize_runs(ops: &mut [Op]) {
    let mut i = 0;
    while i < ops.len() {
        if ops[i] == Op::Eq {
            i += 1;
            continue;
        }
        let start = i;
        while i < ops.len() && ops[i] != Op::Eq {
            i += 1;
        }
        let dels = ops[start..i].iter().filter(|o| **o == Op::Del).count();
        for (j, o) in ops[start..i].iter_mut().enumerate() {
            *o = if j < dels { Op::Del } else { Op::Ins };
        }
    }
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

/// Fast non-cryptographic FNV-1a 64-bit hasher for internal line interning.
#[derive(Default)]
struct FnvHasher(u64);

impl std::hash::Hasher for FnvHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf29ce484222325u64
        } else {
            self.0
        };
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        self.0 = h;
    }
}

type FnvBuildHasher = std::hash::BuildHasherDefault<FnvHasher>;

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
    let mut ids: HashMap<&[u8], (u32, u8), FnvBuildHasher> =
        HashMap::with_capacity_and_hasher(ra.len().max(rb.len()), FnvBuildHasher::default());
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

    let (ins_common, del_common) = myers_counts(&ca, &bi);
    (ins_absent + ins_common, del_absent + del_common)
}

/// Linear-space Myers edit distance returning exact `(insertions, deletions)`
/// with zero O(D^2) trace allocations.
fn myers_counts(a: &[u32], b: &[u32]) -> (usize, usize) {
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
        return (b.len(), a.len());
    }
    let n = a.len() as isize;
    let m = b.len() as isize;
    let max = (n + m) as usize;
    let off = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    for d in 0..=max as isize {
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
                return (ins, del);
            }
            k += 2;
        }
    }
    (b.len(), a.len())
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
                let mut ref_ops = myers(&ai, &bi);
                normalize_runs(&mut ref_ops);
                assert_eq!(got, ref_ops);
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
