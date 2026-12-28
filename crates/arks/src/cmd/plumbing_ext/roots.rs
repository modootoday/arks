//! Roots of the walk that decides which objects are still in use.
//!
//! Every worktree has a `HEAD`, an index, a `HEAD` log and refs of its own.
//! `prune`, `gc`, `repack` and `maintenance` run in one worktree but delete
//! from the store all of them share, so the roots are those of all worktrees.
//! A root that cannot be read is an error: what it uses is not known.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (REFS, DETAILS),
//! <https://git-scm.com/docs/git-prune>.

use crate::error::{CliError, CliResult};
use arks_index::{CacheTree, Index, IndexError, TREE_SIGNATURE, has_wrong_checksum, wrong_order};
use arks_oid::Oid;
use arks_refs::reftable::{REFTABLE_HEAD_STUB, ReftableStack};
use arks_repo::Repository;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Ref namespaces that each worktree has for itself.
const WORKTREE_REFS: [&str; 3] = ["refs/bisect", "refs/worktree", "refs/rewritten"];

/// Files of a stopped rebase that name a commit nothing else may name.
const REBASE_FILES: [&str; 4] = [
    "rebase-apply/autostash",
    "rebase-apply/orig-head",
    "rebase-merge/autostash",
    "rebase-merge/orig-head",
];

/// Where the walk found the name of a root.
pub(super) enum Source {
    /// A ref or a file such as `HEAD`.
    Named(String),
    /// A line of a log.
    Log,
    /// A tree the index remembers from the last `write-tree`.
    CachedTree,
    /// A directory of a sparse index.
    Index,
}

impl Source {
    /// As in Git, what only a log names may be gone, and a remembered tree is
    /// written again when it is needed.
    pub(super) fn may_be_gone(&self) -> bool {
        matches!(self, Source::Log | Source::CachedTree)
    }
}

/// What the walk starts from.
#[derive(Default)]
pub(super) struct Roots {
    /// Objects to walk from, the current `HEAD` first.
    pub(super) tips: Vec<(Oid, Source)>,
    /// Staged files as `(object, path)`.
    pub(super) staged: Vec<(Oid, String)>,
}

impl Roots {
    fn named(&mut self, oid: Oid, name: impl Into<String>) {
        self.tips.push((oid, Source::Named(name.into())));
    }

    fn add_refs(&mut self, repo: &Repository) -> CliResult<()> {
        let refs = repo.refs().list_refs("");
        for (name, oid) in refs.map_err(|e| CliError::fatal(e.to_string()))? {
            self.named(oid, name);
        }
        Ok(())
    }
}

/// The roots of all worktrees: `extra`, refs, logs, stopped rebases and indexes.
pub(super) fn collect(repo: &Repository, extra: &[Oid]) -> CliResult<Roots> {
    let mut roots = Roots::default();
    for oid in extra {
        roots.named(*oid, oid.to_hex());
    }
    if let Ok(h) = repo.head_oid() {
        roots.named(h, "HEAD");
    }
    roots.add_refs(repo)?;
    let dirs = git_dirs(repo)?;
    let logged = logged_in(repo, &dirs)?.into_iter();
    roots.tips.extend(logged.map(|oid| (oid, Source::Log)));
    for dir in &dirs {
        check_tables(dir)?;
        add_file(&dir.join("HEAD"), true, &mut roots)?;
        for file in REBASE_FILES {
            add_file(&dir.join(file), false, &mut roots)?;
        }
        for refs in WORKTREE_REFS {
            add_loose_refs(&dir.join(refs), &mut roots)?;
        }
        if dir != repo.common_dir() && repo.refs().is_reftable() {
            roots.add_refs(&Repository::open(dir)?)?;
        }
    }
    // The index named by `GIT_INDEX_FILE` counts beside those in the worktrees.
    let mut indexes = vec![repo.index_path()];
    for path in dirs.iter().map(|dir| dir.join("index")) {
        if !indexes.contains(&path) {
            indexes.push(path);
        }
    }
    for path in indexes {
        add_index(repo, &path, &mut roots)?;
    }
    Ok(roots)
}

/// The git directory of every worktree, the current one first. A worktree
/// that is locked, or whose files are gone, still counts until it is pruned.
fn git_dirs(repo: &Repository) -> CliResult<Vec<PathBuf>> {
    let mut dirs = vec![repo.git_dir().to_path_buf()];
    let mut seen = vec![canonical(repo.git_dir())];
    let mut add = |dir: PathBuf| {
        let real = canonical(&dir);
        if !seen.contains(&real) {
            seen.push(real);
            dirs.push(dir);
        }
    };
    add(repo.common_dir().to_path_buf());
    entries(&repo.common_dir().join("worktrees"))?
        .into_iter()
        .filter(|dir| dir.is_dir())
        .for_each(&mut add);
    Ok(dirs)
}

/// The indexes of all worktrees, for `fsck`. It looks at the files in the git
/// directories, and `GIT_INDEX_FILE` does not count.
pub(crate) fn check_index_checksums(repo: &Repository) -> CliResult<()> {
    for dir in git_dirs(repo)? {
        let Some(index) = read(&dir.join("index"))? else {
            continue;
        };
        if has_wrong_checksum(&index, repo.oid_kind()) {
            let text = "error: bad index file sha1 signature\nfatal: index file corrupt";
            return Err(CliError::Exit(128, text.into()));
        }
        // arks cannot read a split index or a name that is not UTF-8 yet, and says nothing
        // about it.
        match Index::read(&index, repo.oid_kind()) {
            Ok(index) => {
                if let Some(what) = wrong_order(&index.entries) {
                    return Err(CliError::fatal(what));
                }
            }
            Err(IndexError::RefusedExtension(_) | IndexError::NameNotUtf8) => {}
            Err(why) => return Err(why.into()),
        }
    }
    Ok(())
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn unreadable(path: &Path, why: impl std::fmt::Display) -> CliError {
    CliError::fatal(format!("cannot read '{}': {why}", path.display()))
}

fn absent(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The paths in `dir`, sorted; none when it does not exist.
fn entries(dir: &Path) -> CliResult<Vec<PathBuf>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if absent(&e) => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(dir, e)),
    };
    let mut out = Vec::new();
    for entry in rd {
        out.push(entry.map_err(|e| unreadable(dir, e))?.path());
    }
    out.sort();
    Ok(out)
}

/// The bytes of `path`; `None` when it does not exist.
fn read(path: &Path) -> CliResult<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if absent(&e) => Ok(None),
        Err(e) => Err(unreadable(path, e)),
    }
}

/// With refs in tables, the file `HEAD` only says so. Without the list of the
/// tables, nothing would tell what the worktree stands on. A list that is there and cannot be
/// read gives no refs, as in git.
fn check_tables(dir: &Path) -> CliResult<()> {
    let list = dir.join("reftable/tables.list");
    let stub = read(&dir.join("HEAD"))?.is_some_and(|t| t == REFTABLE_HEAD_STUB.as_bytes());
    if (stub || dir.join("reftable").is_dir()) && fs::metadata(&list).is_err_and(|e| absent(&e)) {
        return Err(unreadable(&list, "it does not exist"));
    }
    Ok(())
}

fn parse_oid(hex: &[u8]) -> Option<Oid> {
    let oid = Oid::from_hex(std::str::from_utf8(hex).ok()?).ok()?;
    (!is_zero(&oid)).then_some(oid)
}

fn is_zero(oid: &Oid) -> bool {
    oid.as_bytes().iter().all(|b| *b == 0)
}

/// The object a file such as a detached `HEAD` names. A symbolic one names a
/// ref, which is a root already. As in Git, other content is no error; with
/// `report`, it is mentioned.
fn add_file(path: &Path, report: bool, roots: &mut Roots) -> CliResult<()> {
    let Some(text) = read(path)? else {
        return Ok(());
    };
    let text = text.trim_ascii();
    match parse_oid(text) {
        Some(oid) => roots.named(oid, path.display().to_string()),
        None if report && !text.starts_with(b"ref:") => {
            eprintln!("error: bad ref for {}", path.display());
        }
        None => {}
    }
    Ok(())
}

fn add_loose_refs(dir: &Path, roots: &mut Roots) -> CliResult<()> {
    for path in entries(dir)? {
        if path.is_dir() {
            add_loose_refs(&path, roots)?;
        } else if path.extension().is_none_or(|x| x != "lock") {
            add_file(&path, false, roots)?;
        }
    }
    Ok(())
}

/// Every object that a reflog names, in files and in tables, of all worktrees. Every log counts,
/// including logs of deleted refs (as git prune does). One that cannot be read is an error and
/// never an empty one: the callers delete, or report, what nothing names.
pub(crate) fn logged(repo: &Repository) -> CliResult<Vec<Oid>> {
    logged_in(repo, &git_dirs(repo)?)
}

fn logged_in(repo: &Repository, dirs: &[PathBuf]) -> CliResult<Vec<Oid>> {
    let mut named = Vec::new();
    for dir in dirs {
        add_log(&dir.join("logs/HEAD"), &mut named)?;
        add_logs(&dir.join("logs/refs"), &mut named)?;
        check_tables(dir)?;
        if dir.join("reftable").is_dir() {
            add_logs_in_tables(repo, dir, &mut named)?;
        }
    }
    Ok(named)
}

/// The entries that git keeps in its tables.
/// Cite: <https://git-scm.com/docs/reftable>, "Log record".
fn add_logs_in_tables(repo: &Repository, dir: &Path, named: &mut Vec<Oid>) -> CliResult<()> {
    let tables = dir.join("reftable");
    let logs = ReftableStack::open(&tables, repo.oid_kind()).logs();
    for log in logs.map_err(|why| unreadable(&tables, why))? {
        let sides = log.update.map(|update| [update.new_oid, update.old_oid]);
        named.extend(sides.into_iter().flatten().filter(|oid| !is_zero(oid)));
    }
    Ok(())
}

fn add_logs(dir: &Path, named: &mut Vec<Oid>) -> CliResult<()> {
    for path in entries(dir)? {
        if path.is_dir() {
            add_logs(&path, named)?;
        } else {
            add_log(&path, named)?;
        }
    }
    Ok(())
}

/// Both sides of every line. A line is read as bytes: a message in another
/// encoding must not hide the objects of the whole log.
fn add_log(path: &Path, named: &mut Vec<Oid>) -> CliResult<()> {
    let text = read(path)?.unwrap_or_default();
    for line in text.split(|b| *b == b'\n') {
        let mut names = line.splitn(3, |b| *b == b' ');
        let old = names.next().and_then(parse_oid);
        let new = names.next().and_then(parse_oid);
        named.extend(new.into_iter().chain(old));
    }
    Ok(())
}

fn add_index(repo: &Repository, path: &Path, roots: &mut Roots) -> CliResult<()> {
    let Some(bytes) = read(path)? else {
        return Ok(());
    };
    let index = Index::read_path(path, repo.oid_kind()).map_err(|e| {
        let why = e.to_string();
        if is_split(&bytes, repo.oid_kind().digest_len()) {
            let hint = "it is a split index; run `update-index --no-split-index` with git there";
            return unreadable(path, hint);
        }
        let text = format!(
            "error: {}: {why}\nfatal: index file corrupt",
            path.display()
        );
        CliError::Exit(128, text)
    })?;
    for ext in &index.extensions {
        if ext.signature == *b"REUC" {
            add_resolved(repo, &ext.data, roots);
        } else if ext.signature == TREE_SIGNATURE
            && let Ok(tree) = CacheTree::decode(&ext.data, repo.oid_kind())
        {
            add_cached(&tree, roots);
        }
    }
    for e in index.entries {
        match e.mode {
            0o160000 => {}
            0o040000 => roots.tips.push((e.oid, Source::Index)),
            _ => roots.staged.push((e.oid, e.path)),
        }
    }
    Ok(())
}

/// Whether an index has the extension `link`, which names a shared index with
/// the rest of its entries.
fn is_split(index: &[u8], hash_len: usize) -> bool {
    let rest = |at: usize| index.len().saturating_sub(at + 8 + hash_len);
    index.windows(8).enumerate().any(|(at, head)| {
        let size = head[4..].iter().fold(0, |n, b| n << 8 | usize::from(*b));
        head.starts_with(b"link") && (hash_len..=rest(at)).contains(&size)
    })
}

fn add_cached(tree: &CacheTree, roots: &mut Roots) {
    roots
        .tips
        .extend(tree.oid.map(|oid| (oid, Source::CachedTree)));
    for child in &tree.subtrees {
        add_cached(child, roots);
    }
}

/// The sides of resolved conflicts, which `checkout -m` can bring back. Per
/// path: the name, three octal modes, and an object for each mode but `0`.
fn add_resolved(repo: &Repository, mut data: &[u8], roots: &mut Roots) {
    let len = repo.oid_kind().digest_len();
    let field = |data: &mut &[u8]| -> Option<Vec<u8>> {
        let end = data.iter().position(|b| *b == 0)?;
        let out = data[..end].to_vec();
        *data = &data[end + 1..];
        Some(out)
    };
    while let Some(path) = field(&mut data) {
        let path = String::from_utf8_lossy(&path).into_owned();
        let modes: Vec<_> = (0..3).map_while(|_| field(&mut data)).collect();
        for _ in modes.iter().filter(|m| m.as_slice() != b"0") {
            let Some((hash, rest)) = data.split_at_checked(len) else {
                return;
            };
            data = rest;
            if let Ok(oid) = Oid::from_bytes(repo.oid_kind(), hash) {
                roots.staged.push((oid, path.clone()));
            }
        }
    }
}
