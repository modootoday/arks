//! What `repack` asks before it deletes the packs it replaces.

use super::packs::{Packs, is_intact, is_sound};
use super::promised::Promised;
use crate::error::{CliError, CliResult};
use arks_object::RawObject;
use arks_oid::Oid;
use arks_pack::{PackIndexEntry, PackIndexView};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;
use std::path::PathBuf;

fn unable_to_read(oid: &Oid) -> CliError {
    CliError::fatal(format!("unable to read {}", oid.to_hex()))
}

/// Those of the `old` packs that are damaged. Everything in use there can be
/// read, and has to be unpacked instead of copied.
pub(crate) fn damaged<'a>(
    repo: &Repository,
    old: impl Iterator<Item = (&'a PathBuf, &'a PackIndexView)>,
    used: impl Fn(&Oid) -> bool,
) -> CliResult<Vec<PathBuf>> {
    let mut out = Vec::new();
    for (base, view) in old {
        if is_intact(repo, base)? {
            continue;
        }
        if let Some(oid) = view.iter_oids().find(|x| used(x) && !is_sound(repo, x)) {
            return Err(unable_to_read(&oid));
        }
        out.push(base.clone());
    }
    Ok(out)
}

/// The objects as they are written again before their pack is gone.
pub(crate) fn read_all(
    repo: &Repository,
    oids: impl Iterator<Item = Oid>,
) -> CliResult<Vec<RawObject>> {
    let read = |oid: Oid| match repo.get_object(&oid) {
        Ok(object) if is_sound(repo, &oid) => Ok(object),
        _ => Err(unable_to_read(&oid)),
    };
    oids.map(read).collect()
}

/// The pack writer leaves out what it cannot read. Stop before the old packs
/// and loose copies are deleted, unless a remote promised the object.
pub(crate) fn refuse_unread(
    repo: &Repository,
    want: &[(Oid, u32)],
    entries: &[PackIndexEntry],
    packs: &Packs,
) -> CliResult<()> {
    if let Some((oid, _)) = want.iter().find(|(oid, _)| packs.is_lost(repo, oid)) {
        return Err(unable_to_read(oid));
    }
    if entries.len() == want.len() {
        return Ok(());
    }
    let packed: HashSet<Oid> = entries.iter().map(|e| e.oid).collect();
    let mut promised = Promised::new(repo);
    for (oid, _) in want.iter().filter(|(oid, _)| !packed.contains(oid)) {
        if repo.store().exists(oid)? || !promised.contains(oid) {
            return Err(unable_to_read(oid));
        }
    }
    Ok(())
}
