//! Several refs that go together, or stay together.

use super::FilesystemRefStore;
use crate::RefsError;
use crate::lock::RefLock;
use crate::loose::read_loose_at;
use crate::packed::filter_out_packed_refs;
use crate::reftable::RefValue;
use std::collections::BTreeSet;
use std::io::ErrorKind;

impl FilesystemRefStore {
    /// Delete the shared refs `names`; none of them need exist. The locks of all refs and of
    /// `packed-refs` are taken before the first one goes, so that every ref stays when one of
    /// them is locked. The error names the ref whose lock failed.
    pub fn delete_all(&mut self, names: &BTreeSet<String>) -> Result<(), (String, RefsError)> {
        let Some(first) = names.first() else {
            return Ok(());
        };
        let whole = |why: RefsError| (first.clone(), why);
        for name in names {
            Self::require_valid(name).map_err(|why| (name.clone(), why))?;
        }
        if self.is_reftable() {
            let gone = names.iter().map(|name| (name.clone(), RefValue::Deletion));
            let written = self
                .reftable_stack()
                .append_transaction(gone.collect(), Vec::new());
            return written.map(drop).map_err(whole);
        }

        let mut locked = Vec::new();
        for name in names {
            let path = self.ref_path(name);
            match RefLock::acquire(&path) {
                Ok(lock) => locked.push((name, path, lock)),
                Err(why) => {
                    self.release_all(locked);
                    return Err((name.clone(), why));
                }
            }
        }
        let gone = self.delete_locked(names, &locked);
        self.release_all(locked);
        gone
    }

    /// The deletion, with the locks of all refs held.
    fn delete_locked(&self, names: &BTreeSet<String>, locked: &[Locked]) -> Done {
        let whole = |why: RefsError| (locked[0].0.clone(), why);
        let io = |e: std::io::Error| RefsError::Io(e.to_string());
        let packed_path = self.packed_path();
        let packed_lock = RefLock::acquire_packed(&packed_path).map_err(whole)?;
        // A loose ref that cannot be read stops the deletion before anything is changed.
        for (name, path, _) in locked {
            read_loose_at(path).map_err(|why| ((*name).clone(), why))?;
        }
        // `packed-refs` first: a loose ref that is gone must not show its older packed value.
        let raw = match std::fs::read_to_string(&packed_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
            Err(e) => return Err(whole(io(e))),
        };
        let (rest, removed) =
            filter_out_packed_refs(&raw, |name| names.contains(name)).map_err(whole)?;
        let mut held = None;
        if removed {
            packed_lock.commit(rest.as_bytes(), true).map_err(whole)?;
        } else {
            held = Some(packed_lock);
        }
        for (name, path, _) in locked {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(((*name).clone(), io(e))),
                _ => {}
            }
        }
        match held {
            Some(lock) => lock.release().map_err(whole),
            None => Ok(()),
        }
    }

    /// Release the locks, and remove the directories that are empty then.
    fn release_all(&self, locked: Vec<Locked>) {
        for (name, path, lock) in locked {
            drop(lock);
            self.prune_empty_ref_parents(name, &path);
        }
    }
}

/// A ref, its loose file and the lock of it.
type Locked<'a> = (&'a String, std::path::PathBuf, RefLock);
type Done = Result<(), (String, RefsError)>;
