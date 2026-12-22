//! Objects a partial clone left out on purpose.
//!
//! A pack with a `.promisor` file came from a remote that promised to hand out
//! what its objects refer to, so such an object may be missing.
//!
//! Cite: <https://git-scm.com/docs/partial-clone> (Design Details).

use arks_object::{ObjectKind, Tree};
use arks_oid::Oid;
use arks_pack::PackIndexView;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;

/// Answers whether a missing object was promised. The packs are read at the
/// first question only.
pub(crate) struct Promised<'a> {
    repo: &'a Repository,
    names: Option<HashSet<Oid>>,
}

impl<'a> Promised<'a> {
    pub(crate) fn new(repo: &'a Repository) -> Self {
        Self { repo, names: None }
    }

    pub(crate) fn contains(&mut self, oid: &Oid) -> bool {
        let repo = self.repo;
        self.names
            .get_or_insert_with(|| referred_to(repo))
            .contains(oid)
    }
}

/// Everything the objects of the promisor packs refer to.
fn referred_to(repo: &Repository) -> HashSet<Oid> {
    let mut out = HashSet::new();
    let Ok(rd) = fs::read_dir(repo.store().objects_dir().join("pack")) else {
        return out;
    };
    for path in rd.flatten().map(|e| e.path()) {
        if path.extension().is_none_or(|x| x != "promisor") {
            continue;
        }
        let Ok(bytes) = fs::read(path.with_extension("idx")) else {
            continue;
        };
        let Ok(index) = PackIndexView::from_bytes(bytes, repo.object_format()) else {
            continue;
        };
        for oid in index.iter_oids() {
            let _ = repo.store().visit_object(&oid, |kind, payload| {
                add_links(repo, kind, payload, &mut out);
            });
        }
    }
    out
}

fn add_links(repo: &Repository, kind: ObjectKind, payload: &[u8], out: &mut HashSet<Oid>) {
    match kind {
        ObjectKind::Commit => {
            for line in payload.split(|b| *b == b'\n') {
                let hex = line
                    .strip_prefix(b"tree ")
                    .or_else(|| line.strip_prefix(b"parent "));
                let Some(hex) = hex else { break };
                let hex = std::str::from_utf8(hex).ok();
                out.extend(hex.and_then(|h| Oid::from_hex(h).ok()));
            }
        }
        ObjectKind::Tree => {
            let _ = Tree::visit_raw(payload, repo.oid_kind(), |_, _, oid| {
                out.insert(oid);
            });
        }
        ObjectKind::Tag => out.extend(crate::cmd::shared::tag_target(payload)),
        ObjectKind::Blob => {}
    }
}
