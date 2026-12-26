//! How a fetched ref is moved. The caller may do it, with an entry in the log of the ref.

use crate::error::RemoteError;
use crate::fetch::FetchOptions;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fmt::{Debug, Formatter};
use std::rc::Rc;

/// Gets the ref of the remote, the own ref, and its new value.
type Move = dyn Fn(&mut Repository, &str, &str, &Oid) -> Result<(), String>;

/// Moves one ref. See [`FetchOptions::move_ref`].
#[derive(Clone)]
pub struct MoveRef(Rc<Move>);

impl MoveRef {
    pub fn new(with: Rc<Move>) -> Self {
        Self(with)
    }

    /// Move the own ref `name` to the value `to` of `source`.
    pub fn store(
        &self,
        repo: &mut Repository,
        source: &str,
        name: &str,
        to: &Oid,
    ) -> Result<(), RemoteError> {
        (self.0)(repo, source, name, to).map_err(RemoteError::Msg)
    }
}

impl Debug for MoveRef {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("MoveRef")
    }
}

impl PartialEq for MoveRef {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for MoveRef {}

impl FetchOptions {
    /// The same, also without a [`MoveRef`].
    pub fn store(
        &self,
        repo: &mut Repository,
        source: &str,
        name: &str,
        to: &Oid,
    ) -> Result<(), RemoteError> {
        match &self.move_ref {
            Some(with) => with.store(repo, source, name, to),
            None => {
                let moved = repo.refs_mut().update(name, to, None);
                moved.map_err(|e| RemoteError::Msg(e.to_string()))
            }
        }
    }
}
