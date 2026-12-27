//! Core blame attribution engine, line buffer, and parent pass-through logic.

use crate::cmd::diffcore;
use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::xdiff::{LineOpts, Op, diff_lines};
use crate::cmd::file_kind::FileKinds;
use crate::cmd::log_format::read_commit;
use crate::error::{CliError, CliResult};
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

#[derive(Clone)]
enum RawBuf {
    Object(Arc<RawObject>),
    Bytes(Arc<[u8]>),
}

impl RawBuf {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Object(obj) => &obj.payload,
            Self::Bytes(bytes) => bytes,
        }
    }
}

/// Contiguous blob bytes plus line-end offsets (1 allocation per touched blob
/// instead of one `Vec<u8>` per line).
#[derive(Clone)]
pub(super) struct LineBuf {
    raw: RawBuf,
    /// End byte offset of each line (`[prev_end..ends[i]]`, matching `xdiff::split_lines`).
    ends: Arc<Vec<usize>>,
}

fn compute_line_ends(bytes: &[u8]) -> Vec<usize> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut ends = Vec::with_capacity(bytes.len() / 32 + 4);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            ends.push(i + 1);
        }
    }
    if bytes.last().copied() != Some(b'\n') {
        ends.push(bytes.len());
    }
    ends
}

impl LineBuf {
    fn from_object(obj: Arc<RawObject>) -> Self {
        let ends = Arc::new(compute_line_ends(&obj.payload));
        Self {
            raw: RawBuf::Object(obj),
            ends,
        }
    }

    pub(super) fn from_bytes(bytes: Vec<u8>) -> Self {
        let ends = Arc::new(compute_line_ends(&bytes));
        Self {
            raw: RawBuf::Bytes(Arc::from(bytes)),
            ends,
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline]
    pub(super) fn line(&self, idx: usize) -> &[u8] {
        let start = if idx == 0 { 0 } else { self.ends[idx - 1] };
        &self.raw.as_bytes()[start..self.ends[idx]]
    }

    fn slices(&self) -> Vec<&[u8]> {
        let bytes = self.raw.as_bytes();
        let mut out = Vec::with_capacity(self.ends.len());
        let mut start = 0;
        for &end in self.ends.iter() {
            out.push(&bytes[start..end]);
            start = end;
        }
        out
    }

    fn slices_range(&self, start_line: usize, count: usize) -> Vec<&[u8]> {
        let bytes = self.raw.as_bytes();
        let mut out = Vec::with_capacity(count);
        let mut start = if start_line == 0 {
            0
        } else {
            self.ends[start_line - 1]
        };
        for &end in &self.ends[start_line..start_line + count] {
            out.push(&bytes[start..end]);
            start = end;
        }
        out
    }

    pub(super) fn alnum_score_range(&self, start_line: usize, count: usize) -> usize {
        if count == 0 {
            return 1;
        }
        let byte_start = if start_line == 0 {
            0
        } else {
            self.ends[start_line - 1]
        };
        let byte_end = self.ends[start_line + count - 1];
        1 + self.raw.as_bytes()[byte_start..byte_end]
            .iter()
            .filter(|c| c.is_ascii_alphanumeric())
            .count()
    }
}

/// A (commit, path) pair and its file content.
pub(super) struct Origin {
    pub(super) commit: Oid,
    pub(super) path: String,
    pub(super) blob: Option<Oid>,
    pub(super) lines: LineBuf,
    pub(super) previous: Option<usize>,
}

#[derive(Clone, Copy)]
struct CommitHeaderFast {
    tree: Oid,
    first_parent: Option<Oid>,
    parent_count: usize,
    committer_ts: i64,
}

enum ParentBlobProbe {
    Same,
    Different(Oid),
    Missing,
}

pub(super) fn split_path_components(path: &str) -> Vec<&[u8]> {
    path.split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .map(str::as_bytes)
        .collect()
}

fn parse_commit_header_fast(
    oid: &Oid,
    kind: arks_object::ObjectKind,
    payload: &[u8],
) -> CliResult<CommitHeaderFast> {
    if kind != arks_object::ObjectKind::Commit {
        return Err(CliError::Msg(format!("{}: not a commit", oid.to_hex())));
    }
    let mut tree: Option<Oid> = None;
    let mut first_parent: Option<Oid> = None;
    let mut parent_count = 0usize;
    let mut committer_ts: i64 = 0;
    for line in payload.split(|&b| b == b'\n') {
        if line.is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix(b"tree ") {
            let s = std::str::from_utf8(rest)
                .map_err(|_| CliError::Msg("invalid commit tree utf-8".into()))?;
            tree = Some(Oid::from_hex(s)?);
        } else if let Some(rest) = line.strip_prefix(b"parent ") {
            if parent_count == 0 {
                let s = std::str::from_utf8(rest)
                    .map_err(|_| CliError::Msg("invalid commit parent utf-8".into()))?;
                first_parent = Some(Oid::from_hex(s)?);
            }
            parent_count += 1;
        } else if let Some(rest) = line.strip_prefix(b"committer ") {
            if let Some(gt) = rest.iter().rposition(|&b| b == b'>')
                && let Ok(s) = std::str::from_utf8(&rest[gt + 1..])
                && let Some(ts_str) = s.split_whitespace().next()
                && let Ok(ts) = ts_str.parse::<i64>()
            {
                committer_ts = ts;
            }
            break;
        }
    }
    let tree =
        tree.ok_or_else(|| CliError::Msg(format!("{}: commit missing tree", oid.to_hex())))?;
    Ok(CommitHeaderFast {
        tree,
        first_parent,
        parent_count,
        committer_ts,
    })
}

fn collect_path_trees(repo: &Repository, root_tree: Oid, parts: &[&[u8]]) -> Option<Vec<Oid>> {
    if parts.is_empty() {
        return None;
    }
    let oid_kind = repo.oid_kind();
    let mut trees = Vec::with_capacity(parts.len());
    let mut cur = root_tree;
    for &comp in &parts[..parts.len() - 1] {
        trees.push(cur);
        let (mode, oid) = crate::cmd::shared::tree_single_entry_bytes(repo, &cur, oid_kind, comp)?;
        if !mode.is_tree() {
            return None;
        }
        cur = oid;
    }
    trees.push(cur);
    Some(trees)
}

fn probe_parent_blob(
    repo: &Repository,
    p_tree: Oid,
    parts: &[&[u8]],
    tb: Oid,
    cur_trees: &mut [Oid],
    next_trees: &mut Vec<Oid>,
) -> ParentBlobProbe {
    let oid_kind = repo.oid_kind();
    let last = parts.len() - 1;
    next_trees.clear();
    let mut cur = p_tree;
    for level in 0..last {
        if cur == cur_trees[level] {
            cur_trees[..level].copy_from_slice(next_trees);
            return ParentBlobProbe::Same;
        }
        next_trees.push(cur);
        let Some((mode, oid)) =
            crate::cmd::shared::tree_single_entry_bytes(repo, &cur, oid_kind, parts[level])
        else {
            return ParentBlobProbe::Missing;
        };
        if !mode.is_tree() {
            return ParentBlobProbe::Missing;
        }
        cur = oid;
    }
    if cur == cur_trees[last] {
        cur_trees[..last].copy_from_slice(next_trees);
        return ParentBlobProbe::Same;
    }
    let Some((mode, oid)) =
        crate::cmd::shared::tree_single_entry_bytes(repo, &cur, oid_kind, parts[last])
    else {
        return ParentBlobProbe::Missing;
    };
    if mode.is_tree() || mode == arks_object::TreeMode::Gitlink {
        return ParentBlobProbe::Missing;
    }
    if oid == tb {
        cur_trees[..last].copy_from_slice(next_trees);
        cur_trees[last] = cur;
        ParentBlobProbe::Same
    } else {
        ParentBlobProbe::Different(oid)
    }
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

pub(super) fn alnum_score(lines: &[&[u8]]) -> usize {
    1 + lines
        .iter()
        .map(|l| l.iter().filter(|c| c.is_ascii_alphanumeric()).count())
        .sum::<usize>()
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
            parse_commit_header_fast(&oid, kind, payload)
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
            crate::cmd::shared::tree_entry_mode_at_parts(self.repo, &tree, &parts)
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
        let target_blob = self.origins[target].blob;
        let mut prefound_single: Option<(Oid, Option<Oid>)> = None;

        // Tight linear unchanged pass-through fast-forward loop: skips allocating
        // intermediate Origins, path clones, by_key/pending/queue traffic, and redundant
        // child-tree lookups across linear commits that leave the target blob unchanged.
        if self.children.is_none()
            && Some(c) != self.fake
            && let Some(tb) = target_blob
        {
            let c_hdr = self.commit_header_fast(c)?;
            if let Some(first_p) = self.single_parent_from_hdr(c, &c_hdr) {
                let parts_owned: Vec<Vec<u8>>;
                let parts_vec: Vec<&[u8]> = if self.origins[target].path == self.target_path {
                    self.target_path_parts.iter().map(Vec::as_slice).collect()
                } else {
                    parts_owned = split_path_components(&self.origins[target].path)
                        .into_iter()
                        .map(|s| s.to_vec())
                        .collect();
                    parts_owned.iter().map(Vec::as_slice).collect()
                };
                if let Some(mut cur_trees) = collect_path_trees(self.repo, c_hdr.tree, &parts_vec) {
                    let mut next_trees = Vec::with_capacity(cur_trees.len());
                    let p_hdr = self.commit_header_fast(first_p)?;
                    match probe_parent_blob(
                        self.repo,
                        p_hdr.tree,
                        &parts_vec,
                        tb,
                        &mut cur_trees,
                        &mut next_trees,
                    ) {
                        ParentBlobProbe::Same => {
                            let mut cur_commit = first_p;
                            let mut cur_hdr = p_hdr;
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
                                let Some(next_p) =
                                    self.single_parent_from_hdr(cur_commit, &cur_hdr)
                                else {
                                    break;
                                };
                                let next_hdr = self.commit_header_fast(next_p)?;
                                match probe_parent_blob(
                                    self.repo,
                                    next_hdr.tree,
                                    &parts_vec,
                                    tb,
                                    &mut cur_trees,
                                    &mut next_trees,
                                ) {
                                    ParentBlobProbe::Same => {
                                        cur_commit = next_p;
                                        cur_hdr = next_hdr;
                                    }
                                    ParentBlobProbe::Different(_) | ParentBlobProbe::Missing => {
                                        break;
                                    }
                                }
                            }
                            if cur_hdr.parent_count <= 1 && !self.lites.contains_key(&cur_commit) {
                                self.lites.insert(
                                    cur_commit,
                                    crate::cmd::shared::CommitLite {
                                        tree: cur_hdr.tree,
                                        parents: cur_hdr.first_parent.into_iter().collect(),
                                        committer_ts: cur_hdr.committer_ts,
                                    },
                                );
                            }
                            let path = self.origins[target].path.clone();
                            let shared = self.origins[target].lines.clone();
                            let po = self.get_origin_shared(cur_commit, &path, tb, shared);
                            let moved: Vec<Entry> = entries
                                .into_iter()
                                .map(|e| Entry { origin: po, ..e })
                                .collect();
                            return Ok((moved, Vec::new()));
                        }
                        ParentBlobProbe::Different(b) => {
                            prefound_single = Some((first_p, Some(b)));
                        }
                        ParentBlobProbe::Missing => {
                            prefound_single = Some((first_p, None));
                        }
                    }
                }
            }
        }

        let path = self.origins[target].path.clone();
        let parents = self.scapegoats(c)?;
        let target_tree = if Some(c) != self.fake {
            Some(self.commit_lite(c)?.tree)
        } else {
            None
        };
        let mut porigins: Vec<Option<usize>> = Vec::new();
        for p in &parents {
            let mut prefound_parent_origin: Option<usize> = None;
            if let Some((sp, maybe_blob)) = prefound_single {
                if sp == *p
                    && let Some(b) = maybe_blob
                {
                    prefound_parent_origin = Some(self.get_origin(*p, &path, b)?);
                }
                // When `maybe_blob` is `None`, path is missing/non-blob in parent;
                // fall through directly to `find_origin` for whole-file rename detection.
            } else if let Some(tb) = target_blob {
                if let Some(tt) = target_tree {
                    let pt = self.commit_lite(*p)?.tree;
                    match crate::cmd::shared::compare_path_in_trees(
                        self.repo, &tt, &pt, &path, false,
                    ) {
                        crate::cmd::shared::TreePathCmp::Same => {
                            let shared = self.origins[target].lines.clone();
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
                                let shared = self.origins[target].lines.clone();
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
                    let shared = self.origins[target].lines.clone();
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
            // For lines without a commit the index says which files have changed.
            let changed = match Some(c) == self.fake {
                true => index_files(self.repo)?,
                false => diffcore::flat_tree(self.repo, &self.commit_lite(c)?.tree)?,
            };
            for (i, p) in parents.iter().enumerate() {
                if entries.is_empty() {
                    break;
                }
                let ptree = self.commit_lite(*p)?.tree;
                let pf = crate::cmd::diffcore::flat_tree(self.repo, &ptree)?;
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
        }
        Ok((passed, entries))
    }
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
