//! Rename / copy detection and rewrite breaking (gitdiffcore
//! "diffcore-rename" and "diffcore-break").
//!
//! Similarity follows the documented measure: the share of the larger
//! file that is common content, counted over chunks that end at a newline
//! or after 64 bytes (CR before LF ignored in text). Exact (same object)
//! renames are found first. Without `-C` and `-B` a file that keeps its name
//! in another directory comes next, when it is similar enough; the remaining
//! created files are matched to the most similar source above the score
//! threshold. Without `-C` a source is used once. With it every deleted source
//! has one turn first; after that the best one is taken, also a modified or, with
//! `--find-copies-harder`, an unmodified file. The last use of a deleted source is
//! the rename, the others are copies. What the documents leave open is measured
//! with git 2.43.0 and 2.56.1.
//!
//! Primary: <https://git-scm.com/docs/gitdiffcore>,
//! <https://git-scm.com/docs/diff-options> (`-M`, `-C`, `-B`, `-l`).

use super::options::{Detect, DiffOptions, MAX_SCORE};
use super::similarity::{Pieces, count_changes, out_of_reach};
use super::{Content, Pair, Side};
use crate::error::CliResult;
use std::cell::{Cell, OnceCell};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// How many files on each side are compared with all of the other one (`-l`).
const DEFAULT_LIMIT: usize = 1000;

/// So many sources are remembered for a created file; the others are left out.
const BEST_SOURCES: usize = 4;

#[derive(Clone, Copy, Default)]
struct LeftOut {
    /// Files that did not change were left out as sources of a copy, and nothing else.
    unchanged_only: bool,
    /// The smallest limit with which nothing is left out; 0 when nothing was.
    needed: usize,
}

thread_local! {
    static LEFT_OUT: Cell<LeftOut> = const { Cell::new(LeftOut { unchanged_only: false, needed: 0 }) };
}

/// Lives as long as a command that shows differences, or as the search of a merge, and warns
/// at its end when the limit left something out. It has the name of the setting.
pub struct LimitNote(&'static str);

impl LimitNote {
    pub fn start() -> Self {
        LEFT_OUT.take();
        Self("diff.renameLimit")
    }

    pub fn for_merge() -> Self {
        LEFT_OUT.take();
        Self("merge.renamelimit")
    }
}

impl Drop for LimitNote {
    fn drop(&mut self) {
        let LeftOut {
            unchanged_only,
            needed,
        } = LEFT_OUT.take();
        if needed == 0 {
            return;
        }
        let what = if unchanged_only {
            "only found copies from modified paths"
        } else {
            "exhaustive rename detection was skipped"
        };
        eprintln!("warning: {what} due to too many files.");
        eprintln!(
            "warning: you may want to set your {} variable to at least {needed} and retry the command.",
            self.0
        );
    }
}

/// The name of a file without its directory.
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The content in `cell`, read with `load` at the first call.
fn once(
    cell: &OnceCell<Rc<Vec<u8>>>,
    load: impl FnOnce() -> CliResult<Rc<Vec<u8>>>,
) -> CliResult<&[u8]> {
    if cell.get().is_none() {
        let _ = cell.set(load()?);
    }
    Ok(cell.get().map(|bytes| bytes.as_slice()).unwrap_or_default())
}

/// A file that a created one may come from.
struct Src {
    side: Side,
    /// The pair of a deleted file.
    deleted: Option<usize>,
    /// The file is deleted or modified.
    changed: bool,
}

impl Src {
    fn has_name_of(&self, path: &str) -> bool {
        file_name(&self.side.path) == file_name(path)
    }
}

/// The deleted files, and with `-C` the modified ones.
fn changed_sources(pairs: &[Pair], copies: bool) -> Vec<Src> {
    let mut srcs = Vec::new();
    for (i, p) in pairs.iter().enumerate() {
        let Some(side) = p.old.as_ref().filter(|side| !side.is_tree()) else {
            continue;
        };
        let deleted = p.new.is_none().then_some(i);
        if deleted.is_some() || copies {
            srcs.push(Src {
                side: side.clone(),
                deleted,
                changed: true,
            });
        }
    }
    srcs
}

/// Gives each of the created files `dsts` a source with the same content and file type.
fn match_same_content(
    c: &Content<'_>,
    o: &DiffOptions,
    pairs: &[Pair],
    dsts: &[usize],
    srcs: &[Src],
    used: &mut HashSet<usize>,
) -> CliResult<HashMap<usize, (usize, u32)>> {
    let mut matched = HashMap::new();
    for &d in dsts {
        let Some(new) = &pairs[d].new else {
            continue;
        };
        let oid = c.oid(new)?;
        if !o.rename_empty && c.bytes(new)?.is_empty() {
            continue;
        }
        // One point for a source without a use and one for the same name; the first of the
        // best wins.
        let mut best: Option<(u8, usize)> = None;
        for (si, s) in srcs.iter().enumerate() {
            let free = !used.contains(&si);
            if !free && o.detect != Detect::Copies
                || s.side.mode & 0o170000 != new.mode & 0o170000
                || c.oid(&s.side)? != oid
            {
                continue;
            }
            let points = u8::from(free) + u8::from(s.has_name_of(&new.path));
            if best.is_none_or(|(most, _)| points > most) {
                best = Some((points, si));
            }
        }
        if let Some((_, si)) = best {
            matched.insert(d, (si, MAX_SCORE));
            used.insert(si);
        }
    }
    Ok(matched)
}

/// The score, and whether the name is the same.
type Alike = (u32, bool);

/// Puts a source into `best`. When that is full, a better one takes the place of the first of
/// the least alike ones.
fn keep_best(best: &mut Vec<(Alike, usize)>, alike: Alike, source: usize) {
    if best.len() < BEST_SOURCES {
        best.push((alike, source));
        return;
    }
    let least = (0..best.len()).min_by_key(|&at| best[at].0);
    if let Some(at) = least.filter(|&at| best[at].0 < alike) {
        best[at] = (alike, source);
    }
}

/// Writes the source and the score that were found for a file (`matched`) into its pair, and
/// takes out the deleted files that were renamed.
fn give_sources(pairs: &mut Vec<Pair>, srcs: &[Src], matched: &HashMap<usize, (usize, u32)>) {
    // The last use (in destination order) of a deleted source is the rename.
    let mut renamed: HashSet<usize> = HashSet::new();
    let mut drop: Vec<usize> = Vec::new();
    let mut order: Vec<usize> = matched.keys().copied().collect();
    order.sort_by(|a, b| pairs[*b].path().cmp(pairs[*a].path()));
    for d in order {
        let (si, score) = matched[&d];
        let src = &srcs[si];
        let rename = src.deleted.is_some() && renamed.insert(si);
        if let Some(di) = src.deleted.filter(|_| rename) {
            drop.push(di);
        }
        let p = &mut pairs[d];
        p.old = Some(src.side.clone());
        p.status = Some(if rename { 'R' } else { 'C' });
        p.score = score;
    }
    drop.sort_unstable();
    drop.dedup();
    for i in drop.into_iter().rev() {
        pairs.remove(i);
    }
    // Queue order: by the destination path (renames sort with creates).
    pairs.sort_by(|a, b| a.path().cmp(b.path()));
}

/// Detect renames / copies in place (and `-B` rewrites). With `only` a source is looked for
/// that one created file and no other.
pub fn detect(
    c: &Content<'_>,
    o: &DiffOptions,
    pairs: &mut Vec<Pair>,
    unchanged: &[Side],
    only: Option<&str>,
) -> CliResult<()> {
    if let Some((brk, _merge)) = o.break_rewrites {
        mark_rewrites(c, pairs, brk)?;
    }
    if o.detect == Detect::Off {
        return Ok(());
    }
    let copies = o.detect == Detect::Copies;
    // Destinations: created files.
    let dsts: Vec<usize> = (0..pairs.len())
        .filter(|&i| pairs[i].old.is_none() && pairs[i].new.as_ref().is_some_and(|s| !s.is_tree()))
        .filter(|&i| only.is_none_or(|path| pairs[i].path() == path))
        .collect();
    if dsts.is_empty() {
        return Ok(());
    }
    let mut srcs = changed_sources(pairs, copies);
    if copies && o.find_copies_harder {
        // The list can have the changed files too, and each file counts once.
        let known: HashSet<String> = srcs.iter().map(|s| s.side.path.clone()).collect();
        let others = unchanged.iter().filter(|s| !known.contains(&s.path));
        srcs.extend(others.map(|s| Src {
            side: s.clone(),
            deleted: None,
            changed: false,
        }));
        srcs.sort_by(|a, b| a.side.path.cmp(&b.side.path));
    }
    if srcs.is_empty() {
        return Ok(());
    }
    // A file that still exists counts as used from the start.
    let mut used: HashSet<usize> = (0..srcs.len())
        .filter(|&si| srcs[si].deleted.is_none())
        .collect();
    // Destination to source and score; the same content comes first.
    let mut matched = match_same_content(c, o, pairs, &dsts, &srcs, &mut used)?;
    // Each content is read, and its pieces are made, once and only when a pair needs them.
    let old: Vec<OnceCell<Rc<Vec<u8>>>> = srcs.iter().map(|_| OnceCell::new()).collect();
    let new: Vec<OnceCell<Rc<Vec<u8>>>> = dsts.iter().map(|_| OnceCell::new()).collect();
    let old_pieces: Vec<OnceCell<Pieces<'_>>> = old.iter().map(|_| OnceCell::new()).collect();
    let new_pieces: Vec<OnceCell<Pieces<'_>>> = new.iter().map(|_| OnceCell::new()).collect();
    // Each of so few sources has a place in `keep_best`, and a score that is too low does not
    // matter there.
    let is_few = srcs.len() <= BEST_SOURCES;
    let score_of = |si: usize, d: usize| -> CliResult<u32> {
        let (s, Some(ds)) = (&srcs[si], &pairs[d].new) else {
            return Ok(0);
        };
        // Links and submodules are paired only when they are the same.
        if [s.side.mode, ds.mode]
            .iter()
            .any(|mode| mode & 0o170000 != 0o100000)
        {
            return Ok(0);
        }
        let at = dsts.partition_point(|other| *other < d);
        let sb = once(&old[si], || c.bytes(&s.side))?;
        let db = once(&new[at], || c.bytes(ds))?;
        if !o.rename_empty && (sb.is_empty() || db.is_empty()) {
            return Ok(0);
        }
        let need = o.rename_score;
        if sb != db && out_of_reach(sb, db, need) {
            return Ok(0);
        }
        let old = old_pieces[si].get_or_init(|| Pieces::of(sb));
        if is_few {
            return Ok(old.similarity_to_content(db, need));
        }
        Ok(old.similarity_to(new_pieces[at].get_or_init(|| Pieces::of(db)), need))
    };
    let left = |matched: &HashMap<usize, (usize, u32)>, used: &HashSet<usize>| {
        let dsts: Vec<usize> = dsts
            .iter()
            .copied()
            .filter(|d| !matched.contains_key(d))
            .collect();
        let srcs: Vec<usize> = (0..srcs.len())
            .filter(|si| copies || !used.contains(si))
            .collect();
        (dsts, srcs)
    };
    // The same name in another directory, when only one file on each side has it.
    if !copies && o.break_rewrites.is_none() {
        let (dsts, from) = left(&matched, &used);
        let mut names: HashMap<&str, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for &si in &from {
            let place = names.entry(file_name(&srcs[si].side.path)).or_default();
            place.0.push(si);
        }
        for &d in &dsts {
            if let Some(place) = names.get_mut(file_name(pairs[d].path())) {
                place.1.push(d);
            }
        }
        let need = o.rename_score + (MAX_SCORE - o.rename_score) / 2;
        for (from, to) in names.values() {
            let ([si], [d]) = (&from[..], &to[..]) else {
                continue;
            };
            let score = score_of(*si, *d)?;
            if score > 0 && score >= need {
                matched.insert(*d, (*si, score));
                used.insert(*si);
            }
        }
    }
    // Inexact matches.
    let limit = o.rename_limit.unwrap_or(DEFAULT_LIMIT);
    let (rem, mut from) = left(&matched, &used);
    let fits = |from: &[usize]| {
        limit == 0 || rem.len().saturating_mul(from.len()) <= limit.saturating_mul(limit)
    };
    let mut compare = !rem.is_empty();
    if compare && !fits(&from) {
        let needed = rem.len().max(from.len());
        from.retain(|&si| srcs[si].changed);
        compare = copies && o.find_copies_harder && fits(&from);
        if !o.quiet {
            let before = LEFT_OUT.get();
            LEFT_OUT.set(LeftOut {
                unchanged_only: before.unchanged_only || compare,
                needed: before.needed.max(needed),
            });
        }
    }
    if compare {
        let mut cands: Vec<(Alike, usize, usize)> = Vec::new();
        for &d in &rem {
            let mut best: Vec<(Alike, usize)> = Vec::with_capacity(BEST_SOURCES);
            for &si in &from {
                // One that is not alike enough takes a place too.
                let alike = (score_of(si, d)?, srcs[si].has_name_of(pairs[d].path()));
                keep_best(&mut best, alike, si);
            }
            best.retain(|&((score, _), _)| score > 0 && score >= o.rename_score);
            cands.extend(best.into_iter().map(|(alike, si)| (alike, d, si)));
        }
        // The most alike first, then the earlier destination; the order in `best` stays.
        cands.sort_by_key(|&(alike, d, _)| (Reverse(alike), d));
        // One turn for each deleted source, then all sources for copies.
        for again in [false, true] {
            for &((score, _), d, si) in &cands {
                if !matched.contains_key(&d) && (again && copies || !used.contains(&si)) {
                    matched.insert(d, (si, score));
                    used.insert(si);
                }
            }
        }
    }
    if matched.is_empty() {
        return Ok(());
    }
    give_sources(pairs, &srcs, &matched);
    Ok(())
}

/// `-B`: mark modified pairs whose content was mostly rewritten.
fn mark_rewrites(c: &Content<'_>, pairs: &mut [Pair], brk: u32) -> CliResult<()> {
    for p in pairs.iter_mut() {
        let (Some(a), Some(b)) = (&p.old, &p.new) else {
            continue;
        };
        if a.is_tree() || b.is_tree() || a.mode & 0o170000 != b.mode & 0o170000 {
            continue;
        }
        let (ab, bb) = (c.bytes(a)?, c.bytes(b)?);
        // Small files are never broken (git's minimum break size).
        if ab.is_empty() || ab.len().max(bb.len()) < 400 {
            continue;
        }
        let (copied, added) = count_changes(&ab, &bb);
        let src_removed = ab.len() as u64 - copied.min(ab.len() as u64);
        let delta = src_removed + added;
        let base = (ab.len() as u64).max(bb.len() as u64).max(1);
        let dissim = (delta.min(base) * MAX_SCORE as u64 / base) as u32;
        if dissim >= brk {
            p.score = (src_removed * MAX_SCORE as u64 / ab.len() as u64) as u32;
            p.status = Some('M');
            p.unmerged = false;
            // Rewrites keep status M; the score shows as dissimilarity.
            p.score = p.score.max(1);
        }
    }
    Ok(())
}
