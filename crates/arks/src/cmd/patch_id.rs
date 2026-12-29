//! `git patch-id`: ids of patches read from stdin, and the same of commits.
//!
//! A patch id is the hash (that of the repository's objects) of the patch text with `index` lines, hunk
//! headers (line numbers) and, unless `--verbatim`, `\ No newline` markers
//! and all whitespace removed. `--unstable` (the default) hashes the whole
//! patch; `--stable` hashes each file separately and adds the digests, so
//! file order does not matter. A binary file has no lines to compare: its
//! object names from the `index` line count, whether the content follows or
//! not. Each id is printed with the commit id taken
//! from the preceding `commit <id>` / `From <id>` line (zeros if none).
//!
//! Primary: <https://git-scm.com/docs/git-patch-id>.

use crate::cmd::diffcore::emit::pair_is_binary;
use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::xdiff::{self, HunkOpts, Op};
use crate::cmd::diffcore::{self, Content, MODE_GITLINK, Pair, Side};
use crate::error::{CliError, CliResult};
use arks_hash::{Hasher, ObjectFormat};
use arks_object::Commit;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Unstable,
    Stable,
    Verbatim,
}

struct Acc {
    mode: Mode,
    whole: Hasher,
    file: Hasher,
    file_has: bool,
    format: ObjectFormat,
    total: Vec<u8>,
    any: bool,
    /// The last file was binary, and no other has begun.
    after_binary: bool,
}

impl Acc {
    fn new(mode: Mode, format: ObjectFormat) -> Self {
        Self {
            mode,
            whole: Hasher::new(format),
            file: Hasher::new(format),
            file_has: false,
            format,
            total: Vec::new(),
            any: false,
            after_binary: false,
        }
    }

    fn flush_file(&mut self) {
        if self.file_has {
            self.add_file();
        }
    }

    fn add_file(&mut self) {
        let d = std::mem::replace(&mut self.file, Hasher::new(self.format))
            .finalize()
            .map(|d| d.as_bytes().to_vec())
            .unwrap_or_default();
        add_digest(&mut self.total, &d);
        self.file_has = false;
    }

    fn add(&mut self, line: &[u8]) {
        let data: Vec<u8> = if self.mode == Mode::Verbatim {
            line.to_vec()
        } else {
            line.iter()
                .copied()
                .filter(|c| !c.is_ascii_whitespace())
                .collect()
        };
        self.whole.update(&data);
        self.file.update(&data);
        self.file_has = true;
        self.any = true;
    }

    /// The object names of a binary file, `<old>..<new>`, in place of its content.
    fn add_binary(&mut self, names: &str) {
        self.add(names.replace("..", "").as_bytes());
        self.flush_file();
        self.after_binary = true;
    }

    fn finish(mut self) -> Option<String> {
        if !self.any {
            return None;
        }
        self.flush_file();
        if self.after_binary {
            // Measured: git adds the digest of nothing for a binary file at the end.
            self.add_file();
        }
        let bytes: Vec<u8> = match self.mode {
            Mode::Unstable => self
                .whole
                .finalize()
                .map(|d| d.as_bytes().to_vec())
                .unwrap_or_default(),
            _ => self.total,
        };
        Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }
}

fn digest_len(format: ObjectFormat) -> usize {
    match format {
        ObjectFormat::Sha1 => 20,
        ObjectFormat::Sha256 => 32,
    }
}

/// Add `digest` to `total`, both numbers with the lowest byte first.
fn add_digest(total: &mut Vec<u8>, digest: &[u8]) {
    total.resize(digest.len(), 0);
    let mut carry: u32 = 0;
    for (t, b) in total.iter_mut().zip(digest) {
        carry += u32::from(*t) + u32::from(*b);
        *t = carry as u8;
        carry >>= 8;
    }
}

/// Patch ids of every patch in `text` as `(patch id, commit id)`.
pub fn patch_ids(text: &[u8], mode: Mode, format: ObjectFormat) -> Vec<(String, String)> {
    let zero = "00".repeat(digest_len(format));
    let mut out = Vec::new();
    let mut commit = zero.clone();
    let mut acc: Option<Acc> = None;
    let mut in_diff = false;
    let mut file_has_hunk = false;
    let mut pending_header = false;
    let mut names = String::new();
    for line in text.split_inclusive(|c| *c == b'\n') {
        let s = String::from_utf8_lossy(line);
        let new_commit = s
            .strip_prefix("commit ")
            .or_else(|| s.strip_prefix("From "))
            // git reads as many digits as the hash has, and does not look at the rest.
            .and_then(|r| r.get(..zero.len()))
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase);
        if let Some(h) = new_commit {
            if let Some(a) = acc.take()
                && let Some(id) = a.finish()
            {
                out.push((id, commit.clone()));
            }
            commit = h;
            in_diff = false;
            continue;
        }
        if s.starts_with("diff ") {
            let a = acc.get_or_insert_with(|| Acc::new(mode, format));
            // Header-only files (pure renames, mode changes) share the
            // hash of the next file that has content.
            if file_has_hunk || !pending_header {
                a.flush_file();
            }
            in_diff = true;
            file_has_hunk = false;
            pending_header = true;
            names.clear();
            // Measured: git does not count this line after a binary file.
            if std::mem::take(&mut a.after_binary) {
                continue;
            }
        }
        if !in_diff {
            continue;
        }
        if s.starts_with("--- ") {
            file_has_hunk = true;
        }
        if let Some(rest) = s.strip_prefix("index ") {
            names = rest.split_whitespace().next().unwrap_or("").to_string();
            continue;
        }
        if s.starts_with("@@ ") {
            continue;
        }
        if !file_has_hunk && (s.starts_with("Binary files ") || s.starts_with("GIT binary patch")) {
            if let Some(a) = acc.as_mut() {
                a.add_binary(&names);
            }
            // The rest up to the next file is the content.
            in_diff = false;
            continue;
        }
        if s.starts_with('\\') && mode != Mode::Verbatim {
            continue;
        }
        if let Some(a) = acc.as_mut() {
            a.add(line);
        }
    }
    if let Some(a) = acc.take()
        && let Some(id) = a.finish()
    {
        out.push((id, commit));
    }
    out
}

/// Whether `id` is the one of every commit that changes nothing.
pub fn is_of_nothing(id: &str) -> bool {
    id.bytes().all(|digit| digit == b'0')
}

/// The patch id of what `c` changes against its first parent: what `cherry`, `--cherry-pick` and
/// `rebase` compare. `None` for a merge. As in git, two commits
/// that change nothing have the same id, which is all zeros.
///
/// Measured: a change of the type is one change with an old and a new mode, a file without
/// changed lines still has its `---` and `+++` lines, and a binary file counts by its object
/// names, also when only its mode changes.
pub fn of_commit(repo: &Repository, c: &Commit) -> CliResult<Option<String>> {
    id_of_commit(repo, c, false)
}

/// The same with a renamed file as one change, as `format-patch --base` names the commits below.
pub fn of_commit_with_renames(repo: &Repository, c: &Commit) -> CliResult<Option<String>> {
    id_of_commit(repo, c, true)
}

fn id_of_commit(repo: &Repository, c: &Commit, renames: bool) -> CliResult<Option<String>> {
    let Some(mut pairs) = pairs_of(repo, c)? else {
        return Ok(None);
    };
    let content = Content::new(repo);
    if renames {
        let mut o = DiffOptions {
            detect: Detect::Renames,
            ..Default::default()
        };
        o.finish()?;
        diffcore::transform(&content, &o, &mut pairs)?;
    }
    let mut total = vec![0; digest_len(repo.object_format())];
    for pair in &pairs {
        let mut hasher = Hasher::new(repo.object_format());
        hash_pair(&content, pair, &mut |bytes| {
            let kept: Vec<u8> = bytes.iter().copied().filter(|b| !is_space(*b)).collect();
            hasher.update(&kept);
        })?;
        let digest = hasher
            .finalize()
            .map_err(|e| CliError::Msg(e.to_string()))?;
        add_digest(&mut total, digest.as_bytes());
    }
    Ok(Some(total.iter().map(|b| format!("{b:02x}")).collect()))
}

/// The patch ids of the commits on two sides, as far as a commit of the other side can have the
/// same one: equal ids need the same changed paths, and those are known without the content.
pub fn of_both_sides(
    repo: &Repository,
    one: &[Oid],
    other: &[Oid],
) -> CliResult<HashMap<Oid, String>> {
    let mut ids = HashMap::new();
    if one.is_empty() || other.is_empty() {
        return Ok(ids);
    }
    let read = |oid: &Oid| crate::cmd::log_format::read_commit(repo, oid);
    let paths = |side: &[Oid]| -> CliResult<Vec<(Oid, Vec<Vec<u8>>)>> {
        let mut all = Vec::new();
        for oid in side {
            if let Some(changed) = changed_paths(repo, &read(oid)?)? {
                all.push((*oid, changed));
            }
        }
        Ok(all)
    };
    let (one, other) = (paths(one)?, paths(other)?);
    for (side, against) in [(&one, &other), (&other, &one)] {
        let there: HashSet<_> = against.iter().map(|(_, changed)| changed).collect();
        for (oid, _) in side.iter().filter(|(_, changed)| there.contains(changed)) {
            if let Some(id) = of_commit(repo, &read(oid)?)? {
                ids.insert(*oid, id);
            }
        }
    }
    Ok(ids)
}

/// The paths that `c` changes, as they count for its patch id: in no order, and without spaces.
fn changed_paths(repo: &Repository, c: &Commit) -> CliResult<Option<Vec<Vec<u8>>>> {
    let Some(pairs) = pairs_of(repo, c)? else {
        return Ok(None);
    };
    let name = |pair: &Pair| pair.path().bytes().filter(|b| !is_space(*b)).collect();
    let mut all: Vec<Vec<u8>> = pairs.iter().map(name).collect();
    all.sort_unstable();
    Ok(Some(all))
}

/// What `c` changes against its first parent, a rename as two files. `None` for a merge.
fn pairs_of(repo: &Repository, c: &Commit) -> CliResult<Option<Vec<Pair>>> {
    if c.parents.len() > 1 {
        return Ok(None);
    }
    let parent = match c.parents.first() {
        Some(p) => Some(crate::cmd::log_format::read_commit(repo, p)?.tree),
        None => None,
    };
    diffcore::tree_pairs(repo, parent.as_ref(), Some(&c.tree), true, false, &[]).map(Some)
}

fn is_space(b: u8) -> bool {
    b.is_ascii_whitespace() || b == 0x0b
}

/// Give `add` the text of one changed file that its patch id is made of.
fn hash_pair(content: &Content<'_>, pair: &Pair, add: &mut dyn FnMut(&[u8])) -> CliResult<()> {
    let (old, new) = (
        format!("a/{}", pair.old_path()),
        format!("b/{}", pair.path()),
    );
    add(format!("diff --git {old} {new}").as_bytes());
    match (&pair.old, &pair.new) {
        (None, Some(n)) => add(format!("new file mode {:06o}", n.mode).as_bytes()),
        (Some(o), None) => add(format!("deleted file mode {:06o}", o.mode).as_bytes()),
        (Some(o), Some(n)) if o.mode != n.mode => {
            add(format!("old mode {:06o} new mode {:06o}", o.mode, n.mode).as_bytes());
        }
        _ => {}
    }
    let bytes = |side: &Option<Side>| -> CliResult<Vec<u8>> {
        Ok(match side {
            None => Vec::new(),
            Some(s) if s.mode == MODE_GITLINK => {
                format!("Subproject commit {}\n", content.oid(s)?.to_hex()).into_bytes()
            }
            Some(s) => content.bytes(s)?.to_vec(),
        })
    };
    let (a, b) = (bytes(&pair.old)?, bytes(&pair.new)?);
    if pair_is_binary(content, pair, &a, &b) {
        for side in [&pair.old, &pair.new] {
            let name = side.as_ref().map(|s| content.oid(s)).transpose()?;
            add(name
                .map_or_else(|| content.zero_hex(), |n| n.to_hex())
                .as_bytes());
        }
        return Ok(());
    }
    let none = "/dev/null".to_string();
    let old = if pair.old.is_some() { &old } else { &none };
    let new = if pair.new.is_some() { &new } else { &none };
    add(format!("--- {old} +++ {new}").as_bytes());
    let (al, bl) = (xdiff::split_lines(&a), xdiff::split_lines(&b));
    let ops = xdiff::diff_lines(&al, &bl, &Default::default());
    let context = HunkOpts {
        context: 3,
        inter: 0,
        function_context: false,
    };
    let at = xdiff::positions(&ops);
    for hunk in xdiff::hunks(&ops, &al, context, &|_, _| false, &|_| false) {
        for i in hunk.start..hunk.end {
            match ops[i] {
                Op::Eq => add(bl[at[i].1]),
                Op::Del => {
                    add(b"-");
                    add(al[at[i].0]);
                }
                Op::Ins => {
                    add(b"+");
                    add(bl[at[i].1]);
                }
            }
        }
    }
    Ok(())
}

pub fn cmd_patch_id(args: &[String]) -> CliResult<()> {
    let repo = crate::util::open_repo().ok();
    let cfg = arks_config::ConfigSet::load(repo.as_ref().map(|r| r.common_dir()));
    let mut mode = if cfg.get_bool("patchid.verbatim") == Some(true) {
        Mode::Verbatim
    } else if cfg.get_bool("patchid.stable") == Some(true) {
        Mode::Stable
    } else {
        Mode::Unstable
    };
    for a in args {
        match a.as_str() {
            "--stable" => mode = Mode::Stable,
            "--unstable" => mode = Mode::Unstable,
            "--verbatim" => mode = Mode::Verbatim,
            "--no-verbatim" => {
                if mode == Mode::Verbatim {
                    mode = Mode::Stable;
                }
            }
            x => {
                return Err(CliError::NotImplemented(format!("unsupported option: {x}")));
            }
        }
    }
    // Outside of a repository SHA-1, as git.
    let format = repo
        .as_ref()
        .map_or(ObjectFormat::Sha1, Repository::object_format);
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf)?;
    let mut out = io::stdout().lock();
    for (id, commit) in patch_ids(&buf, mode, format) {
        writeln!(out, "{id} {commit}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
