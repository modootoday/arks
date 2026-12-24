//! Core blame attribution engine and parent pass-through logic.

use crate::cmd::diffcore::xdiff::{LineOpts, Op, diff_lines, split_lines};
use crate::cmd::log_format::read_commit;
use crate::error::CliResult;
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet};

/// One run of final lines blamed (so far) on one origin.
#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    /// 0-based first line in the final file.
    pub(super) lno: usize,
    /// 0-based first line in the origin's blob.
    pub(super) s_lno: usize,
    pub(super) num: usize,
    pub(super) origin: usize,
    /// Handed over by an `--ignore-rev` commit (never coalesced with others).
    pub(super) ignored: bool,
}

/// A (commit, path) pair and its file content.
pub(super) struct Origin {
    pub(super) commit: Oid,
    pub(super) path: String,
    pub(super) blob: Option<Oid>,
    pub(super) lines: std::sync::Arc<Vec<Vec<u8>>>,
    pub(super) previous: Option<usize>,
}

pub(super) struct Engine<'a> {
    pub(super) repo: &'a Repository,
    pub(super) origins: Vec<Origin>,
    pub(super) by_key: HashMap<(Oid, String), usize>,
    pub(super) commits: HashMap<Oid, Commit>,
    pub(super) lites: HashMap<Oid, crate::cmd::shared::CommitLite>,
    pub(super) fake: Option<Oid>,
    pub(super) line_opts: LineOpts,
    pub(super) move_score: Option<usize>,
    pub(super) copy_level: usize,
    pub(super) copy_score: usize,
    pub(super) ignored: HashSet<Oid>,
    pub(super) grafts: HashMap<Oid, Vec<Oid>>,
    pub(super) uninteresting: HashSet<Oid>,
    pub(super) reverse_bottom: Option<Oid>,
    pub(super) children: Option<HashMap<Oid, Vec<Oid>>>,
    pub(super) first_parent: bool,
    pub(super) show_root: bool,
    pub(super) since: Option<i64>,
    /// Commits whose lines came from more than one path.
    pub(super) multi_path: HashSet<Oid>,
    pub(super) boundary: HashSet<Oid>,
    pub(super) patches: usize,
}

pub(super) fn alnum_score(lines: &[Vec<u8>]) -> usize {
    1 + lines
        .iter()
        .map(|l| l.iter().filter(|c| c.is_ascii_alphanumeric()).count())
        .sum::<usize>()
}

pub(super) fn to_lines(content: &[u8]) -> Vec<Vec<u8>> {
    split_lines(content)
        .into_iter()
        .map(|l| l.to_vec())
        .collect()
}

impl<'a> Engine<'a> {
    pub(super) fn commit(&mut self, oid: Oid) -> CliResult<&Commit> {
        if !self.commits.contains_key(&oid) {
            let c = read_commit(self.repo, &oid)?;
            self.commits.insert(oid, c);
        }
        Ok(&self.commits[&oid])
    }

    fn commit_lite(&mut self, oid: Oid) -> CliResult<&crate::cmd::shared::CommitLite> {
        if !self.lites.contains_key(&oid) {
            let lite = if let Some(c) = self.commits.get(&oid) {
                crate::cmd::shared::CommitLite {
                    tree: c.tree,
                    parents: c.parents.clone(),
                    committer_ts: c.committer.timestamp,
                }
            } else {
                crate::cmd::shared::read_commit_lite_only(self.repo, &oid)?
            };
            self.lites.insert(oid, lite);
        }
        Ok(&self.lites[&oid])
    }

    pub(super) fn date(&mut self, oid: Oid) -> CliResult<i64> {
        Ok(self.commit_lite(oid)?.committer_ts)
    }

    pub(super) fn blob_in(&mut self, commit: Oid, path: &str) -> CliResult<Option<Oid>> {
        let tree = self.commit_lite(commit)?.tree;
        Ok(
            crate::cmd::shared::tree_entry_mode_at(self.repo, &tree, path)
                .filter(|(m, _)| !m.is_tree() && *m != arks_object::TreeMode::Gitlink)
                .map(|(_, o)| o),
        )
    }

    pub(super) fn get_origin(&mut self, commit: Oid, path: &str, blob: Oid) -> CliResult<usize> {
        if let Some(i) = self.by_key.get(&(commit, path.to_string())) {
            return Ok(*i);
        }
        let content = self.repo.store().get_shared(&blob)?;
        self.origins.push(Origin {
            commit,
            path: path.to_string(),
            blob: Some(blob),
            lines: std::sync::Arc::new(to_lines(&content.payload)),
            previous: None,
        });
        let i = self.origins.len() - 1;
        self.by_key.insert((commit, path.to_string()), i);
        Ok(i)
    }

    fn get_origin_shared(
        &mut self,
        commit: Oid,
        path: &str,
        blob: Oid,
        shared_lines: std::sync::Arc<Vec<Vec<u8>>>,
    ) -> usize {
        if let Some(i) = self.by_key.get(&(commit, path.to_string())) {
            return *i;
        }
        self.origins.push(Origin {
            commit,
            path: path.to_string(),
            blob: Some(blob),
            lines: shared_lines,
            previous: None,
        });
        let i = self.origins.len() - 1;
        self.by_key.insert((commit, path.to_string()), i);
        i
    }

    /// The parents blame passes to (children with `--reverse`).
    fn scapegoats(&mut self, c: Oid) -> CliResult<Vec<Oid>> {
        let mut v = if let Some(ch) = &self.children {
            ch.get(&c).cloned().unwrap_or_default()
        } else if let Some(g) = self.grafts.get(&c) {
            g.clone()
        } else {
            self.commit_lite(c)?.parents.clone()
        };
        if self.first_parent {
            v.truncate(1);
        }
        Ok(v)
    }

    /// The origin of `path` (or what it was renamed from) in `parent`.
    fn find_origin(&mut self, parent: Oid, child: Oid, path: &str) -> CliResult<Option<usize>> {
        if let Some(b) = self.blob_in(parent, path)? {
            return Ok(Some(self.get_origin(parent, path, b)?));
        }
        if self.children.is_some() || Some(child) == self.fake {
            return Ok(None);
        }
        // Whole-file rename: the most similar file deleted by `child`.
        let ptree = self.commit_lite(parent)?.tree;
        let ctree = self.commit_lite(child)?.tree;
        let pf = crate::cmd::diffcore::flat_tree(self.repo, &ptree)?;
        let cf = crate::cmd::diffcore::flat_tree(self.repo, &ctree)?;
        let Some((_, dst_oid)) = cf.get(path) else {
            return Ok(None);
        };
        let dst = self.repo.get_object(dst_oid)?.payload;
        let max = crate::cmd::diffcore::options::MAX_SCORE;
        let min = max / 2;
        let mut best: Option<(u32, String, Oid)> = None;
        for (p, (mode, oid)) in &pf {
            if cf.contains_key(p) || (mode & 0o170000) == 0o160000 {
                continue;
            }
            let score = if oid == dst_oid {
                max
            } else {
                let src = self.repo.get_object(oid)?.payload;
                crate::cmd::diffcore::similarity::similarity(&src, &dst, min)
            };
            if score >= min && best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, p.clone(), *oid));
            }
        }
        match best {
            Some((_, p, oid)) => Ok(Some(self.get_origin(parent, &p, oid)?)),
            None => Ok(None),
        }
    }

    fn is_boundary(&mut self, c: Oid) -> CliResult<bool> {
        if Some(c) == self.fake {
            return Ok(false);
        }
        if self.uninteresting.contains(&c) {
            return Ok(true);
        }
        if let Some(s) = self.since
            && self.date(c)? < s
        {
            return Ok(true);
        }
        Ok(self.commit_lite(c)?.parents.is_empty() && !self.show_root)
    }

    /// Diff `parent` against `target` and hand unchanged parts of `entries`
    /// to the parent; the rest is returned.
    fn pass_to_parent(
        &mut self,
        entries: Vec<Entry>,
        target: usize,
        parent: usize,
        ignored: bool,
    ) -> (Vec<Entry>, Vec<Entry>) {
        self.patches += 1;
        let (map, hunks) = {
            let a: Vec<&[u8]> = self.origins[parent]
                .lines
                .iter()
                .map(|l| l.as_slice())
                .collect();
            let b: Vec<&[u8]> = self.origins[target]
                .lines
                .iter()
                .map(|l| l.as_slice())
                .collect();
            let ops = diff_lines(&a, &b, &self.line_opts);
            let mut map = vec![None; b.len()];
            let mut hunks: Vec<(usize, usize, usize, usize)> = Vec::new();
            let (mut ai, mut bi) = (0, 0);
            let mut cur: Option<(usize, usize, usize, usize)> = None;
            for op in ops {
                match op {
                    Op::Eq => {
                        if let Some(h) = cur.take() {
                            hunks.push(h);
                        }
                        map[bi] = Some(ai);
                        ai += 1;
                        bi += 1;
                    }
                    Op::Del => {
                        let h = cur.get_or_insert((ai, 0, bi, 0));
                        h.1 += 1;
                        ai += 1;
                    }
                    Op::Ins => {
                        let h = cur.get_or_insert((ai, 0, bi, 0));
                        h.3 += 1;
                        bi += 1;
                    }
                }
            }
            if let Some(h) = cur.take() {
                hunks.push(h);
            }
            (map, hunks)
        };
        let mut passed = Vec::new();
        let mut kept = Vec::new();
        for e in entries {
            let mut k = 0;
            while k < e.num {
                let b = e.s_lno + k;
                match map.get(b).copied().flatten() {
                    Some(a0) => {
                        let mut n = 1;
                        while k + n < e.num && map.get(b + n).copied().flatten() == Some(a0 + n) {
                            n += 1;
                        }
                        passed.push(Entry {
                            lno: e.lno + k,
                            s_lno: a0,
                            num: n,
                            origin: parent,
                            ignored: e.ignored,
                        });
                        k += n;
                    }
                    None => {
                        let guess = if ignored {
                            self.guess_line(b, &hunks, target, parent)
                        } else {
                            None
                        };
                        match guess {
                            Some(a) => passed.push(Entry {
                                lno: e.lno + k,
                                s_lno: a,
                                num: 1,
                                origin: parent,
                                ignored: true,
                            }),
                            None => {
                                let mut n = 1;
                                if !ignored {
                                    while k + n < e.num
                                        && map.get(b + n).copied().flatten().is_none()
                                    {
                                        n += 1;
                                    }
                                }
                                kept.push(Entry {
                                    lno: e.lno + k,
                                    s_lno: b,
                                    num: n,
                                    origin: target,
                                    ignored: e.ignored,
                                });
                                k += n;
                                continue;
                            }
                        }
                        k += 1;
                    }
                }
            }
        }
        (passed, merge_adjacent(kept))
    }

    /// `--ignore-rev`: the parent line a changed line most likely came from.
    fn guess_line(
        &self,
        b: usize,
        hunks: &[(usize, usize, usize, usize)],
        target: usize,
        parent: usize,
    ) -> Option<usize> {
        let &(a0, alen, b0, blen) = hunks.iter().find(|h| b >= h.2 && b < h.2 + h.3)?;
        if alen == 0 {
            return None;
        }
        let pairs = |l: &[u8]| -> HashSet<(u8, u8)> {
            l.windows(2)
                .map(|w| (w[0].to_ascii_lowercase(), w[1].to_ascii_lowercase()))
                .filter(|(x, y)| !x.is_ascii_whitespace() && !y.is_ascii_whitespace())
                .collect()
        };
        let mine = pairs(&self.origins[target].lines[b]);
        let mut best: Option<(usize, usize)> = None;
        for a in a0..a0 + alen {
            let theirs = pairs(&self.origins[parent].lines[a]);
            let common = mine.intersection(&theirs).count();
            if common > 0 && best.is_none_or(|(c, _)| common > c) {
                best = Some((common, a));
            }
        }
        if let Some((_, a)) = best {
            return Some(a);
        }
        let k = b - b0;
        let _ = blen;
        (k < alen).then_some(a0 + k)
    }

    /// Best block of `lines` (an entry's text) found in `cand`'s blob:
    /// (offset in the entry, offset in cand, length, score).
    fn best_block(&self, text: &[Vec<u8>], cand: usize) -> Option<(usize, usize, usize, usize)> {
        let a: Vec<&[u8]> = self.origins[cand]
            .lines
            .iter()
            .map(|l| l.as_slice())
            .collect();
        let b: Vec<&[u8]> = text.iter().map(|l| l.as_slice()).collect();
        let ops = diff_lines(&a, &b, &self.line_opts);
        let mut map = vec![None; b.len()];
        let (mut ai, mut bi) = (0, 0);
        for op in ops {
            match op {
                Op::Eq => {
                    map[bi] = Some(ai);
                    ai += 1;
                    bi += 1;
                }
                Op::Del => ai += 1,
                Op::Ins => bi += 1,
            }
        }
        let mut best: Option<(usize, usize, usize, usize)> = None;
        let mut k = 0;
        while k < b.len() {
            let Some(a0) = map[k] else {
                k += 1;
                continue;
            };
            let mut n = 1;
            while k + n < b.len() && map[k + n] == Some(a0 + n) {
                n += 1;
            }
            let score = alnum_score(&text[k..k + n]);
            if best.is_none_or(|x| score > x.3) {
                best = Some((k, a0, n, score));
            }
            k += n;
        }
        best
    }

    /// `-M` / `-C`: move matching blocks of `entries` to the best candidate.
    fn find_blocks(
        &mut self,
        entries: Vec<Entry>,
        target: usize,
        cands: &[usize],
        threshold: usize,
    ) -> (Vec<Entry>, Vec<Entry>) {
        let mut passed = Vec::new();
        let mut work = entries;
        loop {
            let mut progress = false;
            let mut next = Vec::new();
            for e in work {
                let text: Vec<Vec<u8>> =
                    self.origins[target].lines[e.s_lno..e.s_lno + e.num].to_vec();
                let mut best: Option<(usize, usize, usize, usize, usize)> = None;
                for &c in cands {
                    if let Some((off, a0, n, score)) = self.best_block(&text, c)
                        && best.is_none_or(|b| score > b.3)
                    {
                        best = Some((off, a0, n, score, c));
                    }
                }
                match best {
                    Some((off, a0, n, score, c)) if score > threshold => {
                        progress = true;
                        if off > 0 {
                            next.push(Entry { num: off, ..e });
                        }
                        passed.push(Entry {
                            lno: e.lno + off,
                            s_lno: a0,
                            num: n,
                            origin: c,
                            ignored: e.ignored,
                        });
                        if off + n < e.num {
                            next.push(Entry {
                                lno: e.lno + off + n,
                                s_lno: e.s_lno + off + n,
                                num: e.num - off - n,
                                origin: target,
                                ignored: e.ignored,
                            });
                        }
                    }
                    _ => next.push(e),
                }
            }
            work = next;
            if !progress || work.is_empty() {
                break;
            }
        }
        (passed, work)
    }

    /// Process one origin: returns the entries handed to other origins and
    /// the ones it keeps (guilty).
    pub(super) fn pass_blame(
        &mut self,
        target: usize,
        mut entries: Vec<Entry>,
    ) -> CliResult<(Vec<Entry>, Vec<Entry>)> {
        let c = self.origins[target].commit;
        let reverse_bottom = self.reverse_bottom == Some(c);
        if !reverse_bottom && self.is_boundary(c)? {
            self.boundary.insert(c);
            return Ok((Vec::new(), entries));
        }
        if reverse_bottom {
            self.boundary.insert(c);
        }
        let path = self.origins[target].path.clone();
        let parents = self.scapegoats(c)?;
        let target_blob = self.origins[target].blob;
        let target_tree = if Some(c) != self.fake {
            Some(self.commit_lite(c)?.tree)
        } else {
            None
        };
        let mut porigins: Vec<Option<usize>> = Vec::new();
        for p in &parents {
            let mut prefound_parent_origin: Option<usize> = None;
            if let Some(tb) = target_blob {
                if let Some(tt) = target_tree {
                    let pt = self.commit_lite(*p)?.tree;
                    match crate::cmd::shared::compare_path_in_trees(
                        self.repo, &tt, &pt, &path, false,
                    ) {
                        crate::cmd::shared::TreePathCmp::Same => {
                            let shared = std::sync::Arc::clone(&self.origins[target].lines);
                            let po = self.get_origin_shared(*p, &path, tb, shared);
                            let moved: Vec<Entry> = entries
                                .into_iter()
                                .map(|e| Entry { origin: po, ..e })
                                .collect();
                            return Ok((moved, Vec::new()));
                        }
                        crate::cmd::shared::TreePathCmp::Differs(Some((m, b)))
                            if !m.is_tree() && m != arks_object::TreeMode::Gitlink =>
                        {
                            if b == tb {
                                let shared = std::sync::Arc::clone(&self.origins[target].lines);
                                let po = self.get_origin_shared(*p, &path, tb, shared);
                                let moved: Vec<Entry> = entries
                                    .into_iter()
                                    .map(|e| Entry { origin: po, ..e })
                                    .collect();
                                return Ok((moved, Vec::new()));
                            }
                            prefound_parent_origin = Some(self.get_origin(*p, &path, b)?);
                        }
                        crate::cmd::shared::TreePathCmp::Differs(_) => {}
                    }
                } else if self.blob_in(*p, &path)? == Some(tb) {
                    let shared = std::sync::Arc::clone(&self.origins[target].lines);
                    let po = self.get_origin_shared(*p, &path, tb, shared);
                    let moved: Vec<Entry> = entries
                        .into_iter()
                        .map(|e| Entry { origin: po, ..e })
                        .collect();
                    return Ok((moved, Vec::new()));
                }
            }
            let po = match prefound_parent_origin {
                Some(po) => Some(po),
                None => self.find_origin(*p, c, &path)?,
            };
            if let Some(po) = po {
                if self.origins[po].blob.is_some()
                    && self.origins[po].blob == self.origins[target].blob
                {
                    let moved: Vec<Entry> = entries
                        .into_iter()
                        .map(|e| Entry { origin: po, ..e })
                        .collect();
                    return Ok((moved, Vec::new()));
                }
                let same = porigins
                    .iter()
                    .flatten()
                    .any(|q| self.origins[*q].blob == self.origins[po].blob);
                porigins.push(if same { None } else { Some(po) });
            } else {
                porigins.push(None);
            }
        }
        let ignored = self.ignored.contains(&c);
        let mut passed = Vec::new();
        for po in porigins.iter().flatten() {
            if self.origins[target].previous.is_none() {
                self.origins[target].previous = Some(*po);
            }
            let (p, kept) = self.pass_to_parent(entries, target, *po, ignored);
            passed.extend(p);
            entries = kept;
            if entries.is_empty() {
                return Ok((passed, entries));
            }
        }
        if let Some(score) = self.move_score {
            for po in porigins.iter().flatten() {
                if entries.is_empty() {
                    break;
                }
                let (p, kept) = self.find_blocks(entries, target, &[*po], score);
                passed.extend(p);
                entries = kept;
            }
        }
        if self.copy_level > 0 && !entries.is_empty() {
            let ctree = if Some(c) == self.fake {
                None
            } else {
                Some(self.commit_lite(c)?.tree)
            };
            for (i, p) in parents.iter().enumerate() {
                if entries.is_empty() {
                    break;
                }
                let ptree = self.commit_lite(*p)?.tree;
                let pf = crate::cmd::diffcore::flat_tree(self.repo, &ptree)?;
                let cf = match ctree {
                    Some(t) => crate::cmd::diffcore::flat_tree(self.repo, &t)?,
                    None => BTreeMap::new(),
                };
                let harder =
                    self.copy_level >= 3 || (self.copy_level == 2 && porigins[i].is_none());
                let mut cands = Vec::new();
                for (fp, (mode, oid)) in &pf {
                    if (mode & 0o170000) == 0o160000 {
                        continue;
                    }
                    if porigins[i].is_some_and(|po| self.origins[po].path == *fp) {
                        continue;
                    }
                    let modified = cf.get(fp).is_none_or(|(_, o)| o != oid);
                    if !modified && !harder {
                        continue;
                    }
                    cands.push(self.get_origin(*p, fp, *oid)?);
                }
                let (p, kept) = self.find_blocks(entries, target, &cands, self.copy_score);
                passed.extend(p);
                entries = kept;
            }
        }
        Ok((passed, entries))
    }
}

/// Merge entries of one origin that are adjacent in both files.
pub(super) fn merge_adjacent(mut v: Vec<Entry>) -> Vec<Entry> {
    v.sort_by_key(|e| e.lno);
    let mut out: Vec<Entry> = Vec::new();
    for e in v {
        if let Some(l) = out.last_mut()
            && l.origin == e.origin
            && l.ignored == e.ignored
            && l.lno + l.num == e.lno
            && l.s_lno + l.num == e.s_lno
        {
            l.num += e.num;
            continue;
        }
        out.push(e);
    }
    out
}
