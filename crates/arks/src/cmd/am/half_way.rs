//! What a mail leaves in the work tree when there is no room for one of its new files.
//!
//! git first takes away every tracked file that the mail changes, renames or deletes, then writes
//! the files in the order of the mail, and stops with 128 at the one without room. The index stays
//! as it was. Measured with git 2.43.0 and 2.56.1.
//!
//! Cite: <https://git-scm.com/docs/git-am>, <https://git-scm.com/docs/git-apply> (`--index`).

use super::{MailMessage, Opts, in_the_way, names};
use crate::cmd::merge_engine::write_version;
use crate::cmd::replay::put_blob;
use crate::cmd::replay_room::would_be_overwritten;
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::switch_tree::verify_no_symlink_ancestors;
use crate::error::CliResult;
use crate::util::{read_index, work_tree};
use arks_object::{FilePatch, apply_hunks};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path};

/// The errors when there is no room for a file of a mail, after what git writes by then. A name
/// that a file of `head` keeps is refused before anything is written.
/// `applies` tells whether the mail applies to `head`.
///
/// A submodule that would replace files that are not tracked is refused before that, with 1. With
/// `-3` the merge refuses it.
pub(super) fn stop(
    repo: &mut Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    msg: &MailMessage,
    applies: &dyn Fn(&Repository) -> CliResult<bool>,
    o: &Opts,
) -> CliResult<Option<String>> {
    if let Some(errors) = names::errors(head, files, o.three_way) {
        return Ok(Some(errors));
    }
    if !o.three_way
        && let Some(way) = in_the_way::below_a_submodule(repo, head, files)?
        && (o.reject || applies(repo)?)
    {
        return Err(would_be_overwritten(&way));
    }
    let Some(errors) = in_the_way::errors(repo, head, files, o.three_way)? else {
        return Ok(None);
    };
    let is_stopped =
        applies(repo)? || !o.three_way && in_the_way::stops_at(repo, head, files, true)?.is_none();
    if !is_stopped {
        return Ok(None);
    }
    write(repo, head, files, msg.patch.as_bytes())?;
    Ok(Some(errors))
}

/// Write the files `files` of the mail `patch`, which applies to `head`, up to the first one
/// without room. Nothing happens when all have room, or when a file exists already.
pub(super) fn write(
    repo: &mut Repository,
    head: &HashMap<String, Oid>,
    files: &[FilePatch],
    patch: &[u8],
) -> CliResult<()> {
    let Some(end) = in_the_way::stops_at(repo, head, files, true)? else {
        return Ok(());
    };
    let work = work_tree(repo)?;
    let modes: HashMap<String, u32> = read_index(repo)?
        .entries
        .into_iter()
        .map(|entry| (entry.path, entry.mode))
        .collect();
    let copied: HashSet<&[u8]> = patch
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"copy from "))
        .collect();
    let is_plain = |path: &String| {
        let mut parts = Path::new(path).components();
        parts.all(|part| matches!(part, Component::Normal(name) if name != ".git"))
            && verify_no_symlink_ancestors(&work, path).is_ok()
    };
    let named = files
        .iter()
        .flat_map(|file| [&file.old_path, &file.new_path]);
    if !named.flatten().all(is_plain) {
        return Ok(());
    }
    let mut written = Vec::new();
    for file in &files[..end] {
        let Some(path) = &file.new_path else {
            continue;
        };
        let old = file.old_path.as_ref();
        let base = match old.and_then(|old| head.get(old)) {
            Some(oid) => repo.get_object(oid)?.payload,
            None => Vec::new(),
        };
        let Ok(content) = apply_hunks(&base, file) else {
            return Ok(());
        };
        let before = old.and_then(|old| modes.get(old)).copied();
        let mode = file.new_mode.or(before).unwrap_or(0o100644);
        let oid = put_blob(repo, &content)?;
        written.push((path, (mode, oid)));
    }
    for file in files {
        let Some(old) = &file.old_path else {
            continue;
        };
        if copied.contains(old.as_bytes()) && file.new_path.as_ref() != Some(old) {
            continue;
        }
        let place = work.join(old);
        let is_gone = fs::remove_file(&place).is_ok();
        if is_gone && file.new_path.as_ref() != Some(old) {
            remove_empty_parents(&work, &place);
        }
    }
    for (path, version) in written {
        write_version(repo, &work, path, version)?;
    }
    Ok(())
}
