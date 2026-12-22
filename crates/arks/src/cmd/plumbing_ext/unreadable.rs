//! Messages for an object that the walk needs and cannot read, as Git words them.

use super::roots::Source;
use crate::error::CliError;
use arks_object::{ObjectKind, loose_rel_path};
use arks_oid::Oid;
use arks_repo::Repository;

/// How the walk got to an object.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Edge {
    /// Root number `n`.
    Root(usize),
    /// Named by a commit as its parent.
    Parent,
    /// Named by a commit or a tree as a directory.
    Tree,
    /// Named by a tag.
    Tag,
}

impl Edge {
    /// Whether an object of `kind` can stand here.
    pub(super) fn allows(self, kind: ObjectKind) -> bool {
        match self {
            Edge::Parent => kind == ObjectKind::Commit,
            Edge::Tree => kind == ObjectKind::Tree,
            Edge::Root(_) | Edge::Tag => true,
        }
    }
}

/// `walked` are the objects read before `oid`; the commit that names a missing
/// parent is one of them.
pub(super) fn missing(
    repo: &Repository,
    oid: &Oid,
    edge: Edge,
    sources: &[Source],
    walked: &[(Oid, u32)],
) -> CliError {
    let hex = oid.to_hex();
    match edge {
        Edge::Root(n) => match &sources[n] {
            Source::Named(name) => CliError::fatal(format!("bad object {name}")),
            Source::Log => CliError::fatal(format!("bad object {hex}")),
            Source::Index | Source::CachedTree => CliError::fatal(format!("bad tree object {hex}")),
        },
        Edge::Tree => CliError::fatal(format!("bad tree object {hex}")),
        Edge::Tag => CliError::fatal(format!("bad object {hex}")),
        Edge::Parent => {
            let line = format!("parent {hex}");
            let names_it = |payload: &[u8]| {
                payload
                    .split(|b| *b == b'\n')
                    .take_while(|l| !l.is_empty())
                    .any(|l| l == line.as_bytes())
            };
            let child = walked.iter().map(|(o, _)| o).find(|o| {
                repo.store()
                    .visit_object(o, |kind, p| kind == ObjectKind::Commit && names_it(p))
                    .unwrap_or(false)
            });
            let child = child.map(Oid::to_hex).unwrap_or_default();
            let text = format!(
                "error: Could not read {hex}\nfatal: Failed to traverse parents of commit {child}"
            );
            CliError::Exit(128, text)
        }
    }
}

pub(super) fn corrupt(repo: &Repository, oid: &Oid, why: &str) -> CliError {
    let hex = oid.to_hex();
    let path = repo.store().objects_dir().join(loose_rel_path(oid));
    if path.is_file() {
        return CliError::fatal(format!(
            "loose object {hex} (stored in {}) is corrupt",
            path.display()
        ));
    }
    CliError::fatal(format!("object {hex} cannot be read: {why}"))
}
