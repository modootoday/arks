//! The files that `checkout-index` and `read-tree -u` write into the work tree.

use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// [`write_worktree_file`] for a tracked path of the work tree: regular
/// files go through the checkout conversion (`filter.<name>.smudge`,
/// `ident`, line endings), as `git checkout-index` and `git read-tree -u`
/// write them.
pub(super) fn write_converted_worktree_file(
    repo: &Repository,
    work: &Path,
    rel: &str,
    abs: &Path,
    oid: &Oid,
    mode: u32,
) -> CliResult<()> {
    write_worktree_file(repo, abs, oid, mode)?;
    if mode & 0o170000 != 0o100000 {
        return Ok(());
    }
    let blob = repo.get_object(oid)?;
    let smudged = arks_remote::smudge_worktree_blob(repo, work, rel, &blob.payload)?;
    let out = crate::cmd::attr::EolConfig::load(repo.git_dir()).normalize_checkout(
        work,
        repo.git_dir(),
        rel,
        &smudged,
    );
    if out.as_ref() != blob.payload.as_slice() {
        fs::write(abs, out.as_ref())?;
    }
    Ok(())
}

/// Write a blob to the work tree (files, executables, symlinks).
pub(crate) fn write_worktree_file(
    repo: &Repository,
    abs: &Path,
    oid: &Oid,
    mode: u32,
) -> CliResult<()> {
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::symlink_metadata(abs) {
        if meta.file_type().is_dir() {
            fs::remove_dir_all(abs)?;
        } else {
            fs::remove_file(abs)?;
        }
    }
    let blob = repo.get_object(oid)?;
    if mode == 0o120000 {
        let symlinks_enabled = arks_config::ConfigSet::load(Some(repo.git_dir()))
            .get_bool("core.symlinks")
            .unwrap_or(true);
        if symlinks_enabled {
            #[cfg(unix)]
            {
                let target = String::from_utf8_lossy(&blob.payload).to_string();
                std::os::unix::fs::symlink(target, abs)?;
                return Ok(());
            }
            #[cfg(windows)]
            {
                let target = String::from_utf8_lossy(&blob.payload).into_owned();
                match std::os::windows::fs::symlink_file(&target, abs) {
                    Ok(()) => return Ok(()),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            || e.raw_os_error() == Some(1314) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    if mode == 0o160000 {
        fs::create_dir_all(abs)?;
        return Ok(());
    }
    fs::write(abs, &blob.payload)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
        fs::set_permissions(abs, fs::Permissions::from_mode(perm))?;
    }
    Ok(())
}
