//! `diff <blob> <blob>` and `diff <blob> <path>`: two contents that no tree puts side by side.
//!
//! A side is named by the path of `<rev>:<path>`, else as it was given; the mode is that of the
//! tree or of the index, else `100644`. Against a file of the work tree a content without a path
//! takes the path and the mode of the file.
//!
//! Cite: <https://git-scm.com/docs/git-diff> ("git diff [<options>] <blob> <blob>"). Names,
//! modes and messages are those of git 2.43.0 and 2.56.1.

use super::diffcore::{Content, MODE_LINK, Pair, Side};
use super::rev_path;
use super::shared::{ObjKind, file_mode, peel_to_kind};
use crate::error::{CliError, CliResult};
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_repo::Repository;
use std::path::Path;

const USAGE: &str = "usage: git diff [<options>] [<commit>] [--] [<path>...]
   or: git diff [<options>] --cached [--merge-base] [<commit>] [--] [<path>...]
   or: git diff [<options>] [--merge-base] <commit> [<commit>...] <commit> [--] [<path>...]
   or: git diff [<options>] <commit>...<commit> [--] [<path>...]
   or: git diff [<options>] <blob> <blob>
   or: git diff [<options>] --no-index [--] <path> <path>
";

/// Whether `oid` is a content of its own: a blob, or a tag that leads to one.
fn is_content(repo: &Repository, oid: &Oid) -> CliResult<bool> {
    Ok(match repo.get_object(oid)?.kind {
        ObjectKind::Blob => true,
        ObjectKind::Tag => peel_to_kind(repo, oid, ObjKind::Tree, "").is_err(),
        _ => false,
    })
}

/// The pairs of a diff whose `revs` (as given, with their objects) have a blob among them;
/// `None` where they have none.
pub(super) fn pairs(
    repo: &Repository,
    work: &Path,
    revs: &[(&str, Oid)],
    paths: &[String],
    cached: bool,
) -> CliResult<Option<Vec<Pair>>> {
    let mut contents = Vec::new();
    for (name, oid) in revs {
        if is_content(repo, oid)? {
            contents.push((*name, *oid));
        }
    }
    if let Some((name, _)) = contents.get(2) {
        let text = format!("more than two blobs given: '{name}'");
        return Err(CliError::fatal(text));
    }
    if contents.is_empty() {
        return Ok(None);
    }
    let blob = |(name, oid): (&str, Oid), like: Option<&Side>| {
        let entry = rev_path::entry(repo, name).and_then(Result::ok);
        let (path, mode) = match (entry, like) {
            (Some(entry), _) => (entry.path, entry.mode),
            (None, Some(like)) => (like.path.clone(), like.mode),
            (None, None) => (name.to_string(), 0o100_644),
        };
        Side::blob(&path, mode, oid)
    };
    let only = contents.len() == revs.len() && !cached;
    let (old, new) = match (contents.as_slice(), paths) {
        ([old, new], []) if only => (blob(*old, None), blob(*new, None)),
        ([old], [path]) if only => {
            let new = file(work, path)?;
            (blob(*old, Some(&new)), new)
        }
        _ => return Err(CliError::Exit(129, USAGE.to_string())),
    };
    let content = Content::new(repo);
    if old.mode == new.mode && content.oid(&old)? == content.oid(&new)? {
        return Ok(Some(Vec::new()));
    }
    // A link and a file have no lines in common.
    if (old.mode == MODE_LINK) != (new.mode == MODE_LINK) {
        let removed = Pair::new(Some(old), None);
        return Ok(Some(vec![removed, Pair::new(None, Some(new))]));
    }
    Ok(Some(vec![Pair::new(Some(old), Some(new))]))
}

/// The file or link of the work tree at `path`.
fn file(work: &Path, path: &str) -> CliResult<Side> {
    let at = work.join(path);
    let data = std::fs::symlink_metadata(&at).map_err(|_| {
        CliError::fatal(format!(
            "failed to stat '{path}': No such file or directory"
        ))
    })?;
    let mode = if data.file_type().is_symlink() {
        MODE_LINK
    } else if data.is_file() {
        file_mode(&data)
    } else {
        let text = format!("'{path}': not a regular file or symlink");
        return Err(CliError::fatal(text));
    };
    Ok(Side {
        path: path.to_string(),
        mode,
        oid: None,
        work: Some(at),
    })
}

/// The error for `<a>...<b>` with a side that is no commit.
pub(super) fn no_commits(repo: &Repository, text: &str, sides: [&Oid; 2]) -> CliError {
    let mut lines = String::new();
    for oid in sides {
        if let Ok(object) = repo.get_object(oid)
            && matches!(object.kind, ObjectKind::Blob | ObjectKind::Tree)
        {
            let (hex, kind) = (oid.to_hex(), object.kind.as_str());
            lines += &format!("error: object {hex} is a {kind}, not a commit\n");
        }
    }
    let text = format!("{lines}fatal: Invalid symmetric difference expression {text}");
    CliError::Exit(128, text)
}
