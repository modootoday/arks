//! The tree half of `reset --merge`, also for aborted operations.
//!
//! Cite: <https://git-scm.com/docs/git-reset> (`--merge`).

use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// The tree half of `reset --merge`: the index becomes `target`; working-tree
/// files are rewritten only where the index and `target` differ.
///
/// Also what aborting or skipping a stopped merge / cherry-pick / revert uses,
/// so uncommitted edits in paths the operation never touched survive (#1002;
/// git-merge(1) `--abort`, git-reset(1) `--merge`).
pub(crate) fn merge_reset_tree(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    // Unmerged paths are known to the index too: one the target does not
    // have (deleted by us, their version left in the tree) is removed.
    let unmerged: Vec<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    let idx: HashMap<String, IndexEntry> = index
        .entries
        .into_iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e))
        .collect();
    // Validate untracked symlink ancestors before removing or writing anything.
    for p in tgt.keys() {
        let mut cur = work.to_path_buf();
        let mut parts = p.split('/').peekable();
        let mut prefix = String::new();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            cur.push(part);
            if idx.contains_key(&prefix) && !tgt.contains_key(&prefix) {
                continue;
            }
            if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CliError::Msg(format!(
                    "refusing to traverse symlink directory '{part}' for '{p}'"
                )));
            }
        }
    }
    let mut entries = Vec::new();
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for p in idx.keys().chain(unmerged.iter()) {
        if !tgt.contains_key(p) {
            let abs = work.join(p);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                fs::remove_file(&abs)?;
                crate::cmd::merge_helpers::remove_empty_parents(work, &abs);
            }
        }
    }
    // Attribute files first: the files after them are converted by them.
    let mut targets: Vec<_> = tgt.iter().collect();
    targets.sort_by_key(|(p, _)| (!p.ends_with(".gitattributes"), *p));
    for (p, f) in targets {
        match idx.get(p) {
            Some(e) if e.oid == f.oid && e.mode == f.mode => entries.push(e.clone()),
            // A submodule: only its index entry goes back, as in a checkout.
            prior if f.mode == 0o160000 => {
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, p)?;
                let abs = work.join(p);
                if prior.is_some_and(|e| e.mode != 0o160000) {
                    let _ = fs::remove_file(&abs);
                }
                if fs::symlink_metadata(&abs).is_err() {
                    fs::create_dir(&abs)?;
                }
                entries.push(gitlink_entry(p, f.oid));
            }
            _ => {
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, p)?;
                let abs = work.join(p);
                if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&abs);
                }
                let payload = repo.get_object(&f.oid)?.payload;
                if f.mode == 0o120000 {
                    let _ = fs::remove_file(&abs);
                    #[cfg(unix)]
                    {
                        use std::os::unix::ffi::OsStrExt;
                        let target = std::ffi::OsStr::from_bytes(&payload);
                        std::os::unix::fs::symlink(target, &abs)?;
                    }
                    #[cfg(not(unix))]
                    fs::write(&abs, &payload)?;
                } else {
                    let payload = arks_remote::smudge_worktree_blob(repo, work, p, &payload)
                        .map_err(|e| CliError::Msg(e.to_string()))?;
                    let out = eol_cfg.normalize_checkout(work, repo.common_dir(), p, &payload);
                    fs::write(&abs, out.as_ref())?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perm = if f.mode == 0o100755 { 0o755 } else { 0o644 };
                        fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
                    }
                }
                let meta = fs::symlink_metadata(&abs)?;
                let mut e = crate::cmd::working_tree::stat_entry(p, f.oid, &meta);
                e.mode = f.mode;
                if f.mode == 0o120000 {
                    e.size = payload.len().min(u32::MAX as usize) as u32;
                }
                entries.push(e);
            }
        }
    }
    sort_entries(&mut entries);
    write_index(
        repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )
}

/// A stage-0 submodule entry without stat data.
fn gitlink_entry(path: &str, oid: Oid) -> IndexEntry {
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: 0o160000,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: path.len().min(0x0fff) as u16,
        flags_extended: None,
        path: path.to_owned(),
    }
}
