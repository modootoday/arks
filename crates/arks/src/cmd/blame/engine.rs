//! Core blame attribution engine and parent pass-through logic.

use super::ancestry::{
    CommitHeaderFast, ParentBlobProbe, collect_path_trees, probe_parent_blob, split_path_components,
};
use super::lines::{LineBuf, alnum_score};
use crate::cmd::diffcore;
use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::xdiff::{LineOpts, Op, diff_lines};
use crate::cmd::file_kind::FileKinds;
use crate::cmd::log_format::read_commit;
use crate::cmd::shared::{TreePathCmp, compare_path_in_trees};
use crate::cmd::tree_entry::tree_entry_mode_at_parts;
use crate::error::CliResult;
use arks_object::{Commit, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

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
    pub(super) lines: LineBuf,
    pub(super) previous: Option<usize>,
}

pub(super) struct Engine<'a> {
    pub(super) repo: &'a Repository,
    /// By which a file is converted with `diff.<driver>.textconv`; `None` with `--no-textconv`.
    pub(super) kinds: Option<FileKinds>,
    pub(super) target_path: String,
    pub(super) target_path_parts: Vec<Vec<u8>>,
    pub(super) origins: Vec<Origin>,
    pub(super) by_key: HashMap<(Oid, String), usize>,
    pub(super) seen_commits: HashSet<Oid>,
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

    /// Zero-allocation commit header parse used by the linear pass-through loop.
    fn commit_header_fast(&self, oid: Oid) -> CliResult<CommitHeaderFast> {
        if let Some(l) = self.lites.get(&oid) {
            return Ok(CommitHeaderFast {
                tree: l.tree,
                first_parent: l.parents.first().copied(),
                parent_count: l.parents.len(),
                committer_ts: l.committer_ts,
            });
        }
        if let Some(c) = self.commits.get(&oid) {
            return Ok(CommitHeaderFast {
                tree: c.tree,
                first_parent: c.parents.first().copied(),
                parent_count: c.parents.len(),
                committer_ts: c.committer.timestamp,
            });
        }
        let mut hdr = self.repo.store().visit_object(&oid, |kind, payload| {
            CommitHeaderFast::parse(&oid, kind, payload)
        })??;
        if self.repo.is_shallow_commit(&oid) {
            hdr.first_parent = None;
            hdr.parent_count = 0;
        }
        Ok(hdr)
    }

    fn single_parent_from_hdr(&self, c: Oid, hdr: &CommitHeaderFast) -> Option<Oid> {
        if let Some(g) = self.grafts.get(&c) {
            if self.first_parent {
                g.first().copied()
            } else if g.len() == 1 {
                Some(g[0])
            } else {
                None
            }
        } else if self.first_parent || hdr.parent_count == 1 {
            hdr.first_parent
        } else {
            None
        }
    }

    pub(super) fn date(&mut self, oid: Oid) -> CliResult<i64> {
        Ok(self.commit_lite(oid)?.committer_ts)
    }

    pub(super) fn blob_in(&mut self, commit: Oid, path: &str) -> CliResult<Option<Oid>> {
        let tree = self.commit_lite(commit)?.tree;
        let hit = if path == self.target_path {
            let parts: Vec<&[u8]> = self.target_path_parts.iter().map(Vec::as_slice).collect();
            tree_entry_mode_at_parts(self.repo, &tree, &parts)
        } else {
            crate::cmd::shared::tree_entry_mode_at(self.repo, &tree, path)
        };
        Ok(hit
            .filter(|(m, _)| !m.is_tree() && *m != arks_object::TreeMode::Gitlink)
            .map(|(_, o)| o))
    }

    pub(super) fn get_origin(&mut self, commit: Oid, path: &str, blob: Oid) -> CliResult<usize> {
        if let Some(i) = self.by_key.get(&(commit, path.to_string())) {
            return Ok(*i);
        }
        let content = self.repo.store().get_shared(&blob)?;
        self.get_origin_from_object(commit, path, blob, content)
    }

    /// The lines of `content`, as `blame` compares and shows them: of a file `path`, or as they
    /// are without one.
    pub(super) fn lines_of(&self, path: Option<&str>, content: Vec<u8>) -> CliResult<LineBuf> {
        let text = match path {
            Some(path) => self.as_text(path, &content)?,
            None => None,
        };
        Ok(LineBuf::from_bytes(text.unwrap_or(content)))
    }

    fn as_text(&self, path: &str, content: &[u8]) -> CliResult<Option<Vec<u8>>> {
        match &self.kinds {
            Some(kinds) => kinds.as_text(path, content),
            None => Ok(None),
        }
    }

    /// Whether a program makes text of `path` in `commit`: never of a symbolic link.
    fn is_converted(&mut self, commit: Oid, path: &str) -> CliResult<bool> {
        if !self.kinds.as_ref().is_some_and(|k| k.has_textconv(path)) {
            return Ok(false);
        }
        let tree = self.commit_lite(commit)?.tree;
        let entry = crate::cmd::shared::tree_entry_mode_at(self.repo, &tree, path);
        Ok(entry.is_none_or(|(mode, _)| mode != arks_object::TreeMode::Symlink))
    }

    pub(super) fn get_origin_from_object(
        &mut self,
        commit: Oid,
        path: &str,
        blob: Oid,
        content: Arc<RawObject>,
    ) -> CliResult<usize> {
        if let Some(i) = self.by_key.get(&(commit, path.to_string())) {
            return Ok(*i);
        }
        let text = match self.is_converted(commit, path)? {
            true => self.as_text(path, &content.payload)?,
            false => None,
        };
        let lines = match text {
            Some(text) => LineBuf::from_bytes(text),
            None => LineBuf::from_object(content),
        };
        self.origins.push(Origin {
            commit,
            path: path.to_string(),
            blob: Some(blob),
            lines,
            previous: None,
        });
        let i = self.origins.len() - 1;
        self.by_key.insert((commit, path.to_string()), i);
        self.seen_commits.insert(commit);
        Ok(i)
    }

    fn get_origin_shared(
        &mut self,
        commit: Oid,
        path: &str,
        blob: Oid,
        shared_lines: LineBuf,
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
        self.seen_commits.insert(commit);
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
        // The file was made by `child`: the deleted file that it is a rename of, looked for as
        // with `-M`, but for this file only (measured with git 2.43.0 and 2.56.1).
        let ptree = self.commit_lite(parent)?.tree;
        let ctree = self.commit_lite(child)?.tree;
        let mut pairs =
            diffcore::tree_pairs(self.repo, Some(&ptree), Some(&ctree), true, false, &[])?;
        let search = DiffOptions {
            detect: Detect::Renames,
            rename_limit: Some(0),
            ..DiffOptions::default()
        };
        let content = diffcore::Content::new(self.repo);
        diffcore::rename::detect(&content, &search, &mut pairs, &[], Some(path))?;
        let source = pairs
            .into_iter()
            .find(|pair| pair.path() == path)
            .and_then(|pair| pair.old);
        let Some(side) = source else {
            return Ok(None);
        };
        let made = self.blob_in(child, path)?;
        match self.blob_in(parent, &side.path)? {
            // Renamed without a change: the lines stay what they are, by whatever name.
            Some(blob) if made == Some(blob) && self.by_key.contains_key(&(child, path.into())) => {
                let lines = self.origins[self.by_key[&(child, path.into())]]
                    .lines
                    .clone();
                Ok(Some(
                    self.get_origin_shared(parent, &side.path, blob, lines),
                ))
            }
            Some(blob) => Ok(Some(self.get_origin(parent, &side.path, blob)?)),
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
            let a = self.origins[parent].lines.slices();
            let b = self.origins[target].lines.slices();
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
        let mine = pairs(self.origins[target].lines.line(b));
        let mut best: Option<(usize, usize)> = None;
        for a in a0..a0 + alen {
            let theirs = pairs(self.origins[parent].lines.line(a));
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
    fn best_block(&self, text: &[&[u8]], cand: usize) -> Option<(usize, usize, usize, usize)> {
        let a = self.origins[cand].lines.slices();
        let ops = diff_lines(&a, text, &self.line_opts);
        let mut map = vec![None; text.len()];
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
        while k < text.len() {
            let Some(a0) = map[k] else {
                k += 1;
                continue;
            };
            let mut n = 1;
            while k + n < text.len() && map[k + n] == Some(a0 + n) {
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
        let target_lines = self.origins[target].lines.clone();
        let mut passed = Vec::new();
        let mut work = entries;
        loop {
            let mut progress = false;
            let mut next = Vec::new();
            for e in work {
                let text = target_lines.slices_range(e.s_lno, e.num);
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

    /// The lines of `target` as far as they reach unchanged through commits with one parent:
    /// skips allocating intermediate Origins, path clones, by_key/pending/queue traffic, and
    /// redundant child-tree lookups across linear commits that leave the target blob unchanged.
    fn pass_unchanged(&mut self, target: usize, max_other_ts: Option<i64>) -> CliResult<Linear> {
        let c = self.origins[target].commit;
        let Some(tb) = self.origins[target].blob else {
            return Ok(Linear::Unknown);
        };
        if self.children.is_some() || Some(c) == self.fake {
            return Ok(Linear::Unknown);
        }
        let c_hdr = self.commit_header_fast(c)?;
        let Some(first_p) = self.single_parent_from_hdr(c, &c_hdr) else {
            return Ok(Linear::Unknown);
        };
        let path = self.origins[target].path.clone();
        let parts = split_path_components(&path);
        let Some(mut cur_trees) = collect_path_trees(self.repo, c_hdr.tree, &parts) else {
            return Ok(Linear::Unknown);
        };
        let mut next_trees = Vec::with_capacity(cur_trees.len());
        let mut probe = |tree: Oid| {
            probe_parent_blob(self.repo, tree, &parts, tb, &mut cur_trees, &mut next_trees)
        };
        let mut cur_commit = first_p;
        let mut cur_hdr = self.commit_header_fast(first_p)?;
        match probe(cur_hdr.tree) {
            ParentBlobProbe::Same => {}
            ParentBlobProbe::Different(b) => return Ok(Linear::Parent(first_p, Some(b))),
            ParentBlobProbe::Missing => return Ok(Linear::Parent(first_p, None)),
        }
        loop {
            if max_other_ts.is_some_and(|t| cur_hdr.committer_ts <= t)
                || self.seen_commits.contains(&cur_commit)
                || self.uninteresting.contains(&cur_commit)
                || self.since.is_some_and(|s| cur_hdr.committer_ts < s)
                || (cur_hdr.parent_count == 0 && !self.show_root)
                || self.ignored.contains(&cur_commit)
            {
                break;
            }
            let Some(next_p) = self.single_parent_from_hdr(cur_commit, &cur_hdr) else {
                break;
            };
            let next_hdr = self.commit_header_fast(next_p)?;
            if !matches!(probe(next_hdr.tree), ParentBlobProbe::Same) {
                break;
            }
            cur_commit = next_p;
            cur_hdr = next_hdr;
        }
        if cur_hdr.parent_count <= 1 {
            self.lites
                .entry(cur_commit)
                .or_insert_with(|| crate::cmd::shared::CommitLite {
                    tree: cur_hdr.tree,
                    parents: cur_hdr.first_parent.into_iter().collect(),
                    committer_ts: cur_hdr.committer_ts,
                });
        }
        let shared = self.origins[target].lines.clone();
        let origin = self.get_origin_shared(cur_commit, &path, tb, shared);
        Ok(Linear::Unchanged(origin))
    }

    /// The origin of the file in each of `parents`; `single` is what is known of an only parent.
    fn parent_origins(
        &mut self,
        target: usize,
        parents: &[Oid],
        single: Option<(Oid, Option<Oid>)>,
    ) -> CliResult<Parents> {
        let c = self.origins[target].commit;
        let path = self.origins[target].path.clone();
        let target_blob = self.origins[target].blob;
        let target_tree = if Some(c) != self.fake {
            Some(self.commit_lite(c)?.tree)
        } else {
            None
        };
        let mut porigins: Vec<Option<usize>> = Vec::new();
        for p in parents {
            // The other blob of the parent, or that it has the same one.
            let mut found: Option<Oid> = None;
            if let Some((sp, maybe_blob)) = single {
                // When `maybe_blob` is `None`, path is missing/non-blob in parent;
                // fall through directly to `find_origin` for whole-file rename detection.
                found = maybe_blob.filter(|_| sp == *p);
            } else if target_blob.is_some() {
                found = match target_tree {
                    Some(tt) => {
                        let pt = self.commit_lite(*p)?.tree;
                        match compare_path_in_trees(self.repo, &tt, &pt, &path, false) {
                            TreePathCmp::Same => target_blob,
                            TreePathCmp::Differs(entry) => entry
                                .filter(|(m, _)| {
                                    !m.is_tree() && *m != arks_object::TreeMode::Gitlink
                                })
                                .map(|(_, b)| b),
                        }
                    }
                    None => self.blob_in(*p, &path)?.filter(|b| Some(*b) == target_blob),
                };
                if let Some(tb) = found.filter(|b| Some(*b) == target_blob) {
                    let shared = self.origins[target].lines.clone();
                    let origin = self.get_origin_shared(*p, &path, tb, shared);
                    return Ok(Parents::Unchanged(origin));
                }
            }
            let origin = match found {
                Some(b) => Some(self.get_origin(*p, &path, b)?),
                None => self.find_origin(*p, c, &path)?,
            };
            if let Some(po) = origin {
                let blob = self.origins[po].blob;
                if blob.is_some() && blob == target_blob {
                    return Ok(Parents::Unchanged(po));
                }
                let same = porigins
                    .iter()
                    .flatten()
                    .any(|q: &usize| self.origins[*q].blob == blob);
                porigins.push(if same { None } else { Some(po) });
            } else {
                porigins.push(None);
            }
        }
        Ok(Parents::Of(porigins))
    }

    /// `-C`: hands `entries` to other files of the parents.
    fn pass_to_copies(
        &mut self,
        mut entries: Vec<Entry>,
        target: usize,
        parents: &[Oid],
        porigins: &[Option<usize>],
    ) -> CliResult<(Vec<Entry>, Vec<Entry>)> {
        let c = self.origins[target].commit;
        let mut passed = Vec::new();
        // For lines without a commit the index says which files have changed.
        let changed = match Some(c) == self.fake {
            true => index_files(self.repo)?,
            false => diffcore::flat_tree(self.repo, &self.commit_lite(c)?.tree)?,
        };
        for (p, porigin) in parents.iter().zip(porigins) {
            if entries.is_empty() {
                break;
            }
            let ptree = self.commit_lite(*p)?.tree;
            let pf = diffcore::flat_tree(self.repo, &ptree)?;
            let harder = self.copy_level >= 3 || (self.copy_level == 2 && porigin.is_none());
            let mut cands = Vec::new();
            for (fp, (mode, oid)) in &pf {
                if (mode & 0o170000) == 0o160000 {
                    continue;
                }
                if porigin.is_some_and(|po| self.origins[po].path == *fp) {
                    continue;
                }
                let modified = changed.get(fp).is_none_or(|(_, o)| o != oid);
                if !modified && !harder {
                    continue;
                }
                cands.push(self.get_origin(*p, fp, *oid)?);
            }
            let (p, kept) = self.find_blocks(entries, target, &cands, self.copy_score);
            passed.extend(p);
            entries = kept;
        }
        Ok((passed, entries))
    }

    /// Process one origin: returns the entries handed to other origins and
    /// the ones it keeps (guilty).
    pub(super) fn pass_blame(
        &mut self,
        target: usize,
        mut entries: Vec<Entry>,
        max_other_ts: Option<i64>,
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
        let single = match self.pass_unchanged(target, max_other_ts)? {
            Linear::Unchanged(origin) => return Ok((moved_to(entries, origin), Vec::new())),
            Linear::Parent(parent, blob) => Some((parent, blob)),
            Linear::Unknown => None,
        };
        let parents = self.scapegoats(c)?;
        let porigins = match self.parent_origins(target, &parents, single)? {
            Parents::Unchanged(origin) => return Ok((moved_to(entries, origin), Vec::new())),
            Parents::Of(porigins) => porigins,
        };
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
            let (p, kept) = self.pass_to_copies(entries, target, &parents, &porigins)?;
            passed.extend(p);
            entries = kept;
        }
        Ok((passed, entries))
    }
}

/// What a walk through commits with one parent finds of a file.
enum Linear {
    /// The oldest origin that has the file unchanged.
    Unchanged(usize),
    /// The only parent, and what the file is there when it is a file.
    Parent(Oid, Option<Oid>),
    /// Not such a commit.
    Unknown,
}

/// What the parents of a commit have of its file.
enum Parents {
    /// One has it unchanged.
    Unchanged(usize),
    /// The origin in each; `None` without one, or when another parent has the same file.
    Of(Vec<Option<usize>>),
}

fn moved_to(entries: Vec<Entry>, origin: usize) -> Vec<Entry> {
    let moved = entries.into_iter();
    moved.map(|e| Entry { origin, ..e }).collect()
}

/// The mode and the object of each file in the index, without those in a conflict.
fn index_files(repo: &Repository) -> CliResult<BTreeMap<String, (u32, Oid)>> {
    let index = crate::util::read_index(repo)?;
    let files = index.entries.into_iter().filter(|e| e.stage() == 0);
    Ok(files.map(|e| (e.path, (e.mode, e.oid))).collect())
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
