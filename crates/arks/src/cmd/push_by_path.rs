//! A push into a repository on this machine.
//!
//! Primary: <https://git-scm.com/docs/git-push>.

use super::delete_ref::delete_ref_and_log;
use super::remote_local::{
    LocalPush, LocalPushOpts, PushStatus, checked_out_branch, classify_push, report_push,
};
use super::unreadable_refs::{reject_deletion, reject_push};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;

/// Push updates into a local repository: copy objects, refuse non-fast-forward
/// (unless forced), honor leases and the remote's checked-out branch, then
/// update refs. Returns per-update statuses (in input order).
pub(crate) fn push_local(
    url: &str,
    updates: &[LocalPush],
    remote_refs: &[(String, Oid)],
    o: &LocalPushOpts,
) -> CliResult<Vec<PushStatus>> {
    let repo = open_repo()?;
    let mut dst_repo =
        arks_remote::open_local_remote(url).map_err(|e| CliError::fatal(e.to_string()))?;
    crate::cmd::other_format::refuse_push(&repo, &dst_repo, updates)?;
    let current = checked_out_branch(&dst_repo);
    let mut statuses = Vec::new();
    for u in updates {
        let old = dst_repo.refs().resolve(&u.dst).ok();
        let st = if let Some(expect) = &u.expect {
            if old != *expect {
                PushStatus::Rejected("stale info")
            } else {
                classify_push(&repo, u, old)?
            }
        } else {
            classify_push(&repo, u, old)?
        };
        let st = match st {
            PushStatus::New | PushStatus::FastForward(_) | PushStatus::Forced(_)
                if current.as_deref() == Some(u.dst.as_str()) =>
            {
                PushStatus::RemoteRejected("branch is currently checked out".into())
            }
            PushStatus::Deleted if current.as_deref() == Some(u.dst.as_str()) => {
                PushStatus::RemoteRejected("deletion of the current branch prohibited".into())
            }
            s => s,
        };
        statuses.push(st);
    }
    let failed = statuses
        .iter()
        .any(|s| matches!(s, PushStatus::Rejected(_) | PushStatus::RemoteRejected(_)));
    if o.atomic && failed {
        for s in statuses.iter_mut() {
            if matches!(
                s,
                PushStatus::New
                    | PushStatus::FastForward(_)
                    | PushStatus::Forced(_)
                    | PushStatus::Deleted
            ) {
                *s = PushStatus::Rejected("atomic push failed");
            }
        }
    }
    if !o.dry_run {
        let tips: Vec<Oid> = updates
            .iter()
            .zip(&statuses)
            .filter(|(_, s)| {
                matches!(
                    s,
                    PushStatus::New | PushStatus::FastForward(_) | PushStatus::Forced(_)
                )
            })
            .filter_map(|(u, _)| u.new)
            .collect();
        arks_remote::copy_objects(&repo, &mut dst_repo, &tips)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        for (u, s) in updates.iter().zip(&mut statuses) {
            match (&*s, u.new) {
                (PushStatus::New | PushStatus::FastForward(_) | PushStatus::Forced(_), Some(n)) => {
                    let moved = dst_repo.refs_mut().update(&u.dst, &n, None);
                    reject_push(moved, s)?;
                }
                (PushStatus::Deleted, _) => {
                    let gone = delete_ref_and_log(&mut dst_repo, &u.dst);
                    reject_deletion(gone, s);
                }
                _ => {}
            }
        }
    }
    report_push(&repo, url, updates, &statuses, remote_refs, o)?;
    Ok(statuses)
}
