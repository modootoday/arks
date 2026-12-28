//! `<rev>:<path>`, `:<path>` and `:<n>:<path>`: an entry of a tree or of the index.
//!
//! A path that starts with `./` or `../` is taken from the current directory, every other one
//! from the top of the tree.
//!
//! Cite: <https://git-scm.com/docs/gitrevisions> ("<rev>:<path>", ":[<n>:]<path>"). The
//! messages are those of git 2.43.0 and 2.56.1.

use crate::cmd::diffcore::{normalize_for_prefix, relative_work_path};
use crate::cmd::shared::{ObjKind, peel_tags, peel_to_kind, resolve_rev, tree_entry_mode_at};
use crate::error::{CliError, CliResult};
use arks_object::{ObjectKind, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::{Path, PathBuf};

/// What a revision with a path names.
pub(crate) struct Entry {
    pub oid: Oid,
    pub mode: u32,
    /// From the top of the tree.
    pub path: String,
}

/// Byte offset of the colon of `<rev>:<path>` (outside any `@{...}`).
fn colon(rev: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in rev.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// The entry that `rev` names with a path; `None` for a revision without one.
pub(crate) fn entry(repo: &Repository, rev: &str) -> Option<CliResult<Entry>> {
    if rev.len() > 2 && rev.starts_with(":/") {
        return None;
    }
    let (tree, path) = rev.split_at(colon(rev)?);
    if tree.is_empty() {
        return Some(in_index(repo, rev));
    }
    let path = &path[1..];
    let found = match resolve_rev(repo, tree) {
        Ok(oid) => peel_to_kind(repo, &oid, ObjKind::Tree, rev),
        Err(error @ CliError::Exit(..)) => Err(error),
        Err(_) => Err(CliError::fatal(format!("invalid object name '{tree}'."))),
    };
    Some(found.and_then(|oid| in_tree(repo, &oid, tree, path, true)))
}

/// The tree before the colon of `rev`, its name and the path behind the colon.
fn tree_and_path<'t>(repo: &Repository, rev: &'t str) -> Option<(Oid, &'t str, &'t str)> {
    let (tree, path) = rev.split_at(colon(rev)?);
    let oid = resolve_rev(repo, tree).ok()?;
    let oid = peel_to_kind(repo, &oid, ObjKind::Tree, rev).ok()?;
    Some((oid, tree, &path[1..]))
}

/// Whether `rev` names an entry whose relative path has no place in the repository.
pub(crate) fn leads_out(repo: &Repository, rev: &str) -> bool {
    let path = match rev.strip_prefix(':') {
        Some(rest) => Some(stage_and_path(rest).1),
        None => tree_and_path(repo, rev).map(|(_, _, path)| path),
    };
    path.is_some_and(|path| from_top(repo, path).is_err())
}

/// The error for the entry of a tree that `rev` names, without the hint for another path.
/// `None` where `rev` names no tree or its entry is there.
pub(crate) fn error_without_hint(repo: &Repository, rev: &str) -> Option<CliError> {
    let (oid, tree, path) = tree_and_path(repo, rev)?;
    in_tree(repo, &oid, tree, path, false).err()
}

/// The top of the work tree and the current directory below it, which is empty at the top.
/// `None` where there is no work tree or the current directory is not in it.
fn place(repo: &Repository) -> Option<(PathBuf, String)> {
    let work = crate::util::work_tree(repo).ok()?;
    let here = crate::util::cwd().ok()?;
    let repository = normalize_for_prefix(repo.git_dir());
    let below = |path: &Path| normalize_for_prefix(path).starts_with(&repository);
    let prefix = relative_work_path(&here, &work).filter(|_| !below(&here) || below(&work))?;
    Some((work, prefix.trim_matches('/').to_string()))
}

fn is_relative(path: &str) -> bool {
    path.starts_with("./") || path.starts_with("../")
}

/// `path` from the top of the tree.
fn from_top(repo: &Repository, path: &str) -> CliResult<String> {
    if !is_relative(path) {
        return Ok(path.to_string());
    }
    let (work, prefix) = place(repo).ok_or_else(|| {
        CliError::fatal("relative path syntax can't be used outside working tree")
    })?;
    let mut parts: Vec<&str> = prefix.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.pop().is_none() => {
                let work = normalize_for_prefix(&work);
                let top = work.to_string_lossy().replace('\\', "/");
                return Err(CliError::fatal(format!(
                    "'{path}' is outside repository at '{top}'"
                )));
            }
            ".." => {}
            part => parts.push(part),
        }
    }
    let directory =
        !parts.is_empty() && (path.ends_with('/') || path.ends_with("/.") || path.ends_with("/.."));
    Ok(parts.join("/") + if directory { "/" } else { "" })
}

/// Whether the work tree has a file at `path`.
fn on_disk(repo: &Repository, path: &str) -> bool {
    place(repo).is_some_and(|(work, _)| std::fs::symlink_metadata(work.join(path)).is_ok())
}

/// `path`, which is not found, from the current directory, if that is below the top.
fn below_here(repo: &Repository, path: &str) -> Option<String> {
    let (_, prefix) = place(repo)?;
    (!prefix.is_empty()).then(|| format!("{prefix}/{path}"))
}

fn find(repo: &Repository, tree: &Oid, path: &str) -> Option<(TreeMode, Oid)> {
    let dot = |part: &str| matches!(part, "." | "..");
    if path.starts_with('/') || path.contains("//") || path.split('/').any(dot) {
        return None;
    }
    let found = tree_entry_mode_at(repo, tree, path)?;
    (!path.ends_with('/') || found.0.is_tree()).then_some(found)
}

/// The entry at `path` of `tree`, which `rev` names. With `hint` the error names the path from
/// the current directory when that is there.
fn in_tree(repo: &Repository, tree: &Oid, rev: &str, path: &str, hint: bool) -> CliResult<Entry> {
    let full = from_top(repo, path)?;
    if let Some((mode, oid)) = find(repo, tree, &full) {
        let mode = u32::from_str_radix(mode.as_str(), 8).unwrap_or(0);
        return Ok(Entry {
            oid,
            mode,
            path: full,
        });
    }
    if on_disk(repo, &full) {
        return Err(CliError::fatal(format!(
            "path '{full}' exists on disk, but not in '{rev}'"
        )));
    }
    if hint
        && let Some(meant) = below_here(repo, path)
        && !is_relative(path)
        && find(repo, tree, &meant).is_some()
    {
        return Err(CliError::fatal(format!(
            "path '{meant}' exists, but not '{path}'\n\
             hint: Did you mean '{rev}:{meant}' aka '{rev}:./{path}'?"
        )));
    }
    Err(CliError::fatal(format!(
        "path '{full}' does not exist in '{rev}'"
    )))
}

/// The stage and the path in `<n>:<path>` or `<path>`.
fn stage_and_path(text: &str) -> (Option<u8>, &str) {
    match text.split_once(':') {
        Some(("0", path)) => (Some(0), path),
        Some(("1", path)) => (Some(1), path),
        Some(("2", path)) => (Some(2), path),
        Some(("3", path)) => (Some(3), path),
        _ => (None, text),
    }
}

/// The entry of the index that `text`, which begins with a colon, names.
fn in_index(repo: &Repository, text: &str) -> CliResult<Entry> {
    let rest = text.strip_prefix(':').unwrap_or(text);
    let (stage, path) = stage_and_path(rest);
    let full = from_top(repo, path)?;
    let index = crate::util::read_index(repo)?;
    let wanted = stage.unwrap_or(0);
    if let Some(entry) = index
        .entries
        .iter()
        .find(|e| e.path == full && e.stage() == u16::from(wanted))
    {
        return Ok(Entry {
            oid: entry.oid,
            mode: entry.mode,
            path: full,
        });
    }
    // Such a word may as well be a path that has something special in front.
    if stage.is_none() && path.starts_with('.') {
        return Err(CliError::Msg(format!("unknown revision: {text}")));
    }
    let first_stage = |path: &str| {
        let entry = index.entries.iter().find(|e| e.path == path)?;
        Some(entry.stage())
    };
    if let Some(other) = first_stage(&full) {
        return Err(CliError::fatal(format!(
            "path '{full}' is in the index, but not at stage {wanted}\n\
             hint: Did you mean ':{other}:{full}'?"
        )));
    }
    if let Some(meant) = below_here(repo, path)
        && !is_relative(path)
        && let Some(other) = first_stage(&meant)
    {
        return Err(CliError::fatal(format!(
            "path '{meant}' is in the index, but not '{path}'\n\
             hint: Did you mean ':{other}:{meant}' aka ':{other}:./{path}'?"
        )));
    }
    Err(CliError::fatal(if on_disk(repo, &full) {
        format!("path '{full}' exists on disk, but not in the index")
    } else {
        format!("path '{full}' does not exist (neither on disk nor in the index)")
    }))
}

/// The error for `text`, which names no object: `error` where it already says so in git's
/// words, else that it is ambiguous.
pub(crate) fn unresolved(text: &str, error: CliError) -> CliError {
    match error {
        CliError::Exit(128, _) => error,
        _ => CliError::fatal(format!(
            "ambiguous argument '{text}': unknown revision or path not in the working tree.\n\
             Use '--' to separate paths from revisions, like this:\n\
             'git <command> [<revision>...] -- [<file>...]'"
        )),
    }
}

/// `<a>..<b>` or `<a>...<b>` whose sides both name an object.
pub(crate) struct Range<'t> {
    /// The two sides; `HEAD` where the text has none.
    pub names: (&'t str, &'t str),
    pub oids: (Oid, Oid),
    pub symmetric: bool,
}

impl Range<'_> {
    /// The commits that the sides of `<a>...<b>` are or that their tags lead to. `None` where a
    /// side is a tree or a blob, after a line on standard error for each such side.
    pub fn commits(&self, repo: &Repository) -> CliResult<Option<[Oid; 2]>> {
        let mut commits = [self.oids.0, self.oids.1];
        let mut all = true;
        for oid in &mut commits {
            let peeled = peel_tags(repo, oid)?;
            let kind = repo.store().get_shared(&peeled)?.kind;
            if kind != ObjectKind::Commit {
                let (hex, kind) = (oid.to_hex(), kind.as_str());
                eprintln!("error: object {hex} is a {kind}, not a commit");
                all = false;
            }
            *oid = peeled;
        }
        Ok(all.then_some(commits))
    }
}

/// The error for `<a>...<b>` with a side that is no commit.
pub(crate) fn not_symmetric(text: &str) -> CliError {
    CliError::fatal(format!("Invalid symmetric difference expression {text}"))
}

/// `text` as a range. `None` where a side names nothing: the dots may belong to a path or to
/// the text of a search (`HEAD:../a`, `:/one..two`).
pub(crate) fn range<'t>(repo: &Repository, text: &'t str) -> Option<Range<'t>> {
    let (left, right) = text.split_once("..")?;
    let symmetric = right.starts_with('.');
    let right = right.strip_prefix('.').unwrap_or(right);
    let side = |name: &'t str| {
        let name = if name.is_empty() { "HEAD" } else { name };
        let oid = resolve_rev(repo, name).ok()?;
        Some((name, oid))
    };
    let ((left, a), (right, b)) = (side(left)?, side(right)?);
    Some(Range {
        names: (left, right),
        oids: (a, b),
        symmetric,
    })
}
