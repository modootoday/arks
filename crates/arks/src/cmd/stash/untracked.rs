//! The untracked files of `git stash push -u` and `-a`.
//!
//! Primary: <https://git-scm.com/docs/git-stash> (`--include-untracked`, `--all`).

use super::{PushOpts, Selected, Untracked, put};
use crate::cmd::attr::EolConfig;
use crate::cmd::shared::{TrustedModes, effective_file_mode};
use crate::error::CliResult;
use crate::util::read_index;
use arks_index::{IndexEntry, sort_entries};
use arks_object::ObjectKind;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// The untracked files of the work tree. A repository among them ends with `/`.
pub(super) fn list(
    work: &Path,
    entries: &[IndexEntry],
    which: Untracked,
) -> CliResult<Vec<String>> {
    let mut paths = Vec::new();
    if which != Untracked::None {
        let ignore_rules = which == Untracked::NotIgnored;
        crate::cmd::shared::collect_untracked_sorted(
            work,
            work,
            entries,
            &mut paths,
            ignore_rules,
        )?;
    }
    Ok(paths)
}

/// The files to record. An untracked repository stays where it is, with all its files, and is
/// named; it is still a reason to make a stash. The second value says whether there is such a
/// reason.
pub(super) fn to_save(
    work: &Path,
    entries: &[IndexEntry],
    which: Untracked,
    selected: &Selected<'_>,
) -> CliResult<(Vec<String>, bool)> {
    let mut paths = list(work, entries, which)?;
    paths.retain(|path| selected.has_untracked(path));
    let any = !paths.is_empty();
    paths.retain(|path| {
        let repository = path.ends_with('/');
        if repository {
            eprintln!("Ignoring path {path}");
        }
        !repository
    });
    Ok((paths, any))
}

/// Remove the files that git takes out when the stash is stored, and the directories that are empty then.
pub(super) fn remove_saved(
    repo: &Repository,
    work: &Path,
    o: &PushOpts,
    files: &[String],
) -> CliResult<()> {
    let all = o.untracked == Untracked::All;
    // Without a path argument git takes them out as `clean -d` does, which skips a directory
    // with the git directory in use: its files are in the stash and stay as well.
    let skipped = match files.is_empty() || !o.pathspecs.is_empty() {
        true => None,
        false => crate::repository_in_use::directory_below(work),
    };
    let skipped = match skipped {
        Some(dir) => {
            crate::cmd::clean::skips(work, &dir, &read_index(repo)?.entries, all).then_some(dir)
        }
        None => None,
    };
    for path in files {
        let abs = work.join(path);
        if skipped.as_deref().is_some_and(|dir| abs.starts_with(dir)) {
            continue;
        }
        let _ = fs::remove_file(&abs);
        remove_empty_parents(work, &abs);
    }
    if o.untracked != Untracked::None {
        let index = read_index(repo)?;
        crate::cmd::clean::remove_empty_directories(work, &index.entries, all);
    }
    Ok(())
}

/// Their entries for the third parent, with the content written to the object store.
pub(super) fn entries(
    repo: &mut Repository,
    work: &Path,
    files: &[String],
    eol_cfg: &EolConfig,
) -> CliResult<Vec<IndexEntry>> {
    let mut u_entries = Vec::with_capacity(files.len());
    for p in files {
        let abs = work.join(p);
        let meta = fs::symlink_metadata(&abs)?;
        let bytes = if meta.file_type().is_symlink() {
            crate::cmd::shared::read_link_git_bytes(&abs)?
        } else {
            let raw = fs::read(&abs)?;
            eol_cfg
                .normalize_checkin_for_entry(repo, work, p, None, &raw)
                .into_owned()
        };
        let byte_len = bytes.len();
        let oid = put(repo, ObjectKind::Blob, bytes)?;
        let mut ent = crate::cmd::working_tree::stat_entry(p, oid, &meta);
        if meta.file_type().is_symlink() {
            ent.mode = 0o120000;
            ent.size = byte_len.min(u32::MAX as usize) as u32;
        } else {
            ent.mode = effective_file_mode(&meta, None, TrustedModes::of(repo), None);
        }
        u_entries.push(ent);
    }
    sort_entries(&mut u_entries);
    Ok(u_entries)
}

pub(super) fn remove_empty_parents(work: &Path, abs: &Path) {
    let mut dir = abs.parent();
    while let Some(d) = dir {
        if d == work || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}
