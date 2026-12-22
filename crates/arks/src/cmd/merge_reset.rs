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
pub(crate) fn merge_reset_tree(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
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
    for p in idx.keys() {
        if !tgt.contains_key(p) {
            let abs = work.join(p);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                fs::remove_file(&abs)?;
            }
        }
    }
    for (p, f) in &tgt {
        match idx.get(p) {
            Some(e) if e.oid == f.oid && e.mode == f.mode => entries.push(e.clone()),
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
                    fs::write(&abs, &payload)?;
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
