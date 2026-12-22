//! Roots of the walk that decides which objects are still in use.
//!
//! Every worktree has a `HEAD`, an index, a `HEAD` log and refs of its own.
//! `prune`, `gc`, `repack` and `maintenance` run in one worktree but delete
//! from the store all of them share, so the roots are those of all worktrees.
//!
//! Cite: <https://git-scm.com/docs/git-worktree> (REFS, DETAILS),
//! <https://git-scm.com/docs/git-prune>.

use crate::error::CliResult;
use arks_index::Index;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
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

/// What the walk starts from.
#[derive(Default)]
pub(super) struct Roots {
    /// Objects to walk from, the current `HEAD` first.
    pub(super) tips: Vec<Oid>,
    /// Staged files as `(object, path)`.
    pub(super) staged: Vec<(Oid, String)>,
}

/// The roots of all worktrees: `extra`, refs, logs, stopped rebases and indexes.
pub(super) fn collect(repo: &Repository, extra: &[Oid]) -> CliResult<Roots> {
    let mut roots = Roots {
        tips: extra.to_vec(),
        ..Roots::default()
    };
    if let Ok(h) = repo.head_oid() {
        roots.tips.push(h);
    }
    for (_name, oid) in repo.refs().list_refs("")? {
        roots.tips.push(oid);
    }
    // Every log counts, including logs of deleted refs (as git prune does).
    let dirs = git_dirs(repo);
    add_logs(&repo.common_dir().join("logs/refs"), &mut roots.tips);
    for dir in &dirs {
        add_log(&dir.join("logs/HEAD"), &mut roots.tips);
    }
    for dir in &dirs {
        roots.tips.extend(object_name(&dir.join("HEAD")));
        for file in REBASE_FILES {
            roots.tips.extend(object_name(&dir.join(file)));
        }
        for refs in WORKTREE_REFS {
            add_loose_refs(&dir.join(refs), &mut roots.tips);
        }
        if dir != repo.common_dir() {
            add_logs(&dir.join("logs/refs"), &mut roots.tips);
            if repo.refs().is_reftable()
                && let Ok(other) = Repository::open(dir)
                && let Ok(refs) = other.refs().list_refs("")
            {
                roots.tips.extend(refs.into_iter().map(|(_, oid)| oid));
            }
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
        add_index(repo, &path, &mut roots);
    }
    Ok(roots)
}

/// The git directory of every worktree, the current one first. A worktree
/// that is locked, or whose files are gone, still counts until it is pruned.
fn git_dirs(repo: &Repository) -> Vec<PathBuf> {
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
    let mut linked: Vec<PathBuf> = fs::read_dir(repo.common_dir().join("worktrees"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    linked.sort();
    linked
        .into_iter()
        .filter(|dir| dir.is_dir())
        .for_each(&mut add);
    dirs
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn parse_oid(hex: &[u8]) -> Option<Oid> {
    let oid = Oid::from_hex(std::str::from_utf8(hex).ok()?).ok()?;
    (!oid.as_bytes().iter().all(|b| *b == 0)).then_some(oid)
}

/// The object a file such as a detached `HEAD` names; `None` for a symbolic one.
fn object_name(path: &Path) -> Option<Oid> {
    parse_oid(fs::read(path).ok()?.trim_ascii())
}

fn add_loose_refs(dir: &Path, out: &mut Vec<Oid>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for path in rd.flatten().map(|e| e.path()) {
        if path.is_dir() {
            add_loose_refs(&path, out);
        } else {
            out.extend(object_name(&path));
        }
    }
}

fn add_logs(dir: &Path, out: &mut Vec<Oid>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            add_logs(&path, out);
        } else {
            add_log(&path, out);
        }
    }
}

/// Both sides of every line. A line is read as bytes: a message in another
/// encoding must not hide the objects of the whole log.
fn add_log(path: &Path, out: &mut Vec<Oid>) {
    let Ok(text) = fs::read(path) else {
        return;
    };
    for line in text.split(|b| *b == b'\n') {
        let mut names = line.splitn(3, |b| *b == b' ');
        let old = names.next().and_then(parse_oid);
        let new = names.next().and_then(parse_oid);
        out.extend(new);
        out.extend(old);
    }
}

fn add_index(repo: &Repository, path: &Path, roots: &mut Roots) {
    if !path.is_file() {
        return;
    }
    let Ok(index) = Index::read_path(path, repo.oid_kind()) else {
        return;
    };
    for e in index.entries {
        match e.mode {
            0o160000 => {}
            // A directory of a sparse index.
            0o040000 => roots.tips.push(e.oid),
            _ => roots.staged.push((e.oid, e.path)),
        }
    }
}
