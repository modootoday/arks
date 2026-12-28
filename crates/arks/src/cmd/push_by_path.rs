//! A push into a repository on this machine. It changes a ref only from the id that the push
//! has seen, as a peer does that gets this id as the old one.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-pack#_reference_update_request_and_packfile_transfer>.

use super::delete_ref::{delete_log, not_deleted};
use super::remote_local::{
    LocalPush, LocalPushOpts, PushStatus, checked_out_branch, classify_push, report_push,
};
use super::stale_refs::is_symbolic;
use super::unreadable_refs::{reject_deletion, reject_push};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_refs::{FilesystemRefStore, RefsError};
use arks_repo::Repository;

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
        let old = seen(remote_refs, &u.dst);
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
        if o.atomic {
            refuse_all(&dst_repo, updates, remote_refs, &mut statuses);
        }
        for (u, s) in updates.iter().zip(&mut statuses) {
            let old = seen(remote_refs, &u.dst);
            match (&*s, u.new) {
                (PushStatus::New | PushStatus::FastForward(_) | PushStatus::Forced(_), Some(n)) => {
                    update(&mut dst_repo, &u.dst, &n, old, s)?;
                }
                (PushStatus::Deleted, _) => {
                    delete(&mut dst_repo, &u.dst, old, s);
                }
                _ => {}
            }
        }
    }
    report_push(&repo, url, updates, &statuses, remote_refs, o)?;
    Ok(statuses)
}

/// The id of the ref `name` when the push looked at the refs of the repository.
fn seen(refs: &[(String, Oid)], name: &str) -> Option<Oid> {
    refs.iter().find(|(n, _)| n == name).map(|(_, id)| *id)
}

/// Let `name` have the value `new`, unless it has another one than `old` by now.
fn update(
    repo: &mut Repository,
    name: &str,
    new: &Oid,
    old: Option<Oid>,
    s: &mut PushStatus,
) -> CliResult<()> {
    let refs = repo.refs().clone();
    let moved = match old {
        _ if is_symbolic(repo, name) => {
            let first = |_: Option<&_>| unmoved(&refs, name, old);
            repo.refs_mut().update_with(name, new, None, first)
        }
        Some(old) => repo.refs_mut().update(name, new, Some(&old)),
        None => repo.refs_mut().update_if_absent(name, new),
    };
    match moved {
        Err(RefsError::UpdateRejected { .. }) => {
            *s = refused(repo, name, old);
            Ok(())
        }
        other => reject_push(other, s),
    }
}

/// A symbolic ref has no id of its own: the one that it leads to is compared, with the lock of the
/// symbolic ref held.
fn unmoved(refs: &FilesystemRefStore, name: &str, old: Option<Oid>) -> Result<(), RefsError> {
    let now = refs.resolve(name).ok();
    if now == old {
        return Ok(());
    }
    let hex = |id: Option<Oid>| id.map_or_else(|| "(missing)".into(), |id| id.to_hex());
    Err(RefsError::UpdateRejected {
        expected: hex(old),
        actual: hex(now),
    })
}

/// Delete `name` and its reflog, unless it has another value than `old` by now.
fn delete(repo: &mut Repository, name: &str, old: Option<Oid>, s: &mut PushStatus) {
    let refs = repo.refs().clone();
    let gone = if is_symbolic(repo, name) {
        let first = || unmoved(&refs, name, old);
        repo.refs_mut().delete_with(name, None, first)
    } else {
        repo.refs_mut().delete(name, old.as_ref())
    };
    match gone {
        Ok(()) => delete_log(repo, name),
        Err(RefsError::UpdateRejected { .. } | RefsError::NotFound(_)) => {
            *s = refused(repo, name, old);
        }
        Err(e) => reject_deletion(Err(not_deleted(repo, name, e)), s),
    }
}

/// With `--atomic`: when one of the refs has moved, none is changed.
fn refuse_all(
    repo: &Repository,
    updates: &[LocalPush],
    refs: &[(String, Oid)],
    statuses: &mut [PushStatus],
) {
    let sent = |s: &PushStatus| {
        use PushStatus::{Deleted, FastForward, Forced, New};
        matches!(s, New | FastForward(_) | Forced(_) | Deleted)
    };
    let moved = updates
        .iter()
        .zip(&*statuses)
        .find(|(u, s)| sent(s) && now(repo, &u.dst) != seen(refs, &u.dst));
    let Some((first, _)) = moved else { return };
    let _ = refused(repo, &first.dst, seen(refs, &first.dst));
    for s in statuses.iter_mut().filter(|s| sent(s)) {
        *s = PushStatus::RemoteRejected("atomic transaction failed".into());
    }
}

/// Say why the ref was not changed. The reason in brackets is that of git 2.56.1; 2.43.0 has
/// `failed to update ref` for each.
fn refused(repo: &Repository, name: &str, old: Option<Oid>) -> PushStatus {
    let (why, short) = match (old, now(repo, name)) {
        (Some(old), Some(now)) => (
            format!("is at {} but expected {}", now.to_hex(), old.to_hex()),
            "incorrect old value provided",
        ),
        (Some(_), None) => (
            format!("unable to resolve reference '{name}'"),
            "reference does not exist",
        ),
        (None, _) => (
            "reference already exists".to_string(),
            "reference already exists",
        ),
    };
    eprintln!("remote: error: cannot lock ref '{name}': {why}");
    PushStatus::RemoteRejected(short.into())
}

fn now(repo: &Repository, name: &str) -> Option<Oid> {
    repo.refs().resolve(name).ok()
}
