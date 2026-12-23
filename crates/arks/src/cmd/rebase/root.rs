//! `--root` without `--onto`. As git, the rebase starts on an empty commit, so
//! no file of a later commit is in the work tree before its turn. The commit
//! that a pick puts on top of it becomes a root commit.
//!
//! Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase#Documentation/git-rebase.txt---root>.

use super::put;
use crate::cmd::shared::{commit_signature, committer_signature};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// Names the empty commit.
const START: &str = "squash-onto";

/// Make the commit to start on.
pub(super) fn empty_commit(repo: &mut Repository) -> CliResult<Oid> {
    let tree = put(repo, ObjectKind::Tree, Vec::new())?;
    let commit = Commit {
        tree,
        parents: Vec::new(),
        author: commit_signature()?,
        committer: committer_signature()?,
        gpgsig: None,
        message: String::new(),
    };
    let payload = commit.encode().map_err(|e| CliError::Msg(e.to_string()))?;
    put(repo, ObjectKind::Commit, payload)
}

pub(super) fn record_start(dir: &Path, start: &Oid) -> CliResult<()> {
    Ok(fs::write(dir.join(START), format!("{}\n", start.to_hex()))?)
}

/// The parent of a commit picked now: HEAD, or none on the empty commit.
pub(super) fn pick_parent(repo: &Repository, dir: &Path) -> Option<Oid> {
    let head = repo.head_oid().ok()?;
    let start = fs::read_to_string(dir.join(START)).unwrap_or_default();
    (start.trim() != head.to_hex()).then_some(head)
}
