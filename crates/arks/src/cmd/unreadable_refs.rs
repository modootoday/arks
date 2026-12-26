//! What commands say and do when the tables of the refs cannot be read, as git 2.56.1.
//! Cite: <https://git-scm.com/docs/reftable>.

use super::remote_local::PushStatus;
use crate::error::{CliError, CliResult};
use arks_refs::{RefTarget, RefsError};
use arks_repo::Repository;

/// `HEAD` for a report; `None` when the tables cannot be read. git then shows neither a branch
/// nor a commit.
pub(super) fn head(repo: &Repository) -> CliResult<Option<RefTarget>> {
    match repo.head_target() {
        Err(_) if repo.refs().check_tables("HEAD").is_err() => Ok(None),
        read => Ok(Some(read?)),
    }
}

/// git does not say then that there is no commit yet.
pub(crate) fn refuse_history(repo: &Repository) -> CliResult<()> {
    let broken = |_| CliError::fatal("your current branch appears to be broken");
    repo.refs().check_tables("HEAD").map_err(broken)
}

/// For a command that is about to let `HEAD` name another commit.
pub(super) fn refuse_new_head(repo: &Repository) -> CliResult<()> {
    repo.refs().check_tables("HEAD").map_err(|why| {
        let text = format!("error: update_ref failed for ref 'HEAD': {why}");
        CliError::Exit(1, text)
    })
}

/// For `update-ref`, with the ref as the user named it.
pub(super) fn refuse_update(repo: &Repository, name: &str, delete: bool) -> CliResult<()> {
    repo.refs().check_tables(name).map_err(|why| match delete {
        true => CliError::Exit(1, format!("error: {why}")),
        false => CliError::fatal(format!("update_ref failed for ref '{name}': {why}")),
    })
}

/// A fetch ends with an exit code that says why the tables cannot be read.
pub(super) fn refuse_fetch(repo: &Repository) -> CliResult<()> {
    let refs = repo.refs().check_tables("refs/heads");
    refs.map_err(|why| match why {
        RefsError::Unreadable { code, .. } => CliError::Exit(code, format!("error: {why}")),
        other => other.into(),
    })
}

/// A push into such a repository is told as a rejected ref.
pub(super) fn reject_push(moved: Result<(), RefsError>, s: &mut PushStatus) -> CliResult<()> {
    match moved {
        Err(why @ RefsError::Unreadable { .. }) => {
            eprintln!("remote: error: {why}");
            *s = PushStatus::RemoteRejected("failed to update refs".into());
            Ok(())
        }
        other => Ok(other?),
    }
}

/// The same for a ref that the push deletes, whatever the reason is.
pub(super) fn reject_deletion(gone: CliResult<()>, s: &mut PushStatus) {
    if let Err(why) = gone {
        eprintln!("error: {why}");
        *s = PushStatus::RemoteRejected("failed to update refs".into());
    }
}

/// `gc` goes on when `pack-refs` could not join the tables, and says so. Its exit code is that
/// of git: 255 with a text when another process joins them, 252 to 255 when they cannot be read.
pub(super) fn after_pack_refs(packed: CliResult<()>) -> CliResult<()> {
    match packed {
        Err(CliError::Exit(252..=255, why)) => {
            let line = if why.is_empty() { "" } else { "\n" };
            eprintln!("{why}{line}error: failed to run pack-refs");
            Ok(())
        }
        other => other,
    }
}
