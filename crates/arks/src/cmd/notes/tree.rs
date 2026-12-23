//! The tree of a notes ref: the notes, and the entries that are no notes.

use crate::cmd::shared::{commit_signature, committer_signature};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;

/// Object id in hex -> note blob.
pub(super) type NoteMap = BTreeMap<String, Oid>;
/// Path -> what stands there and is no note. It is written back as it was.
pub(super) type Others = BTreeMap<String, (TreeMode, Oid)>;

/// What a notes ref holds, and what a command makes of it in `notes`.
#[derive(Default)]
pub(super) struct Notes {
    /// The commit that was read, if the ref names one.
    parent: Option<Oid>,
    pub(super) notes: NoteMap,
    others: Others,
}

pub(super) fn load(repo: &Repository, notes_ref: &str) -> CliResult<Notes> {
    let Ok(tip) = repo.refs().resolve(notes_ref) else {
        return Ok(Notes::default());
    };
    let obj = repo.get_object(&tip)?;
    let tree = match obj.kind {
        ObjectKind::Commit => Commit::decode(&obj.payload)?.tree,
        ObjectKind::Tree => tip,
        _ => {
            return Err(CliError::fatal(format!(
                "{notes_ref} does not point to a notes commit"
            )));
        }
    };
    let (notes, others) = read_tree(repo, tree)?;
    Ok(Notes {
        parent: (obj.kind == ObjectKind::Commit).then_some(tip),
        notes,
        others,
    })
}

/// The notes below `tree`, in any fan-out, and the entries that are no notes.
pub(super) fn read_tree(repo: &Repository, tree: Oid) -> CliResult<(NoteMap, Others)> {
    let width = repo.oid_kind().digest_len() * 2;
    let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    let (mut notes, mut others) = (NoteMap::new(), Others::new());
    let mut stack = vec![(String::new(), String::new(), tree)];
    while let Some((dir, digits, tree)) = stack.pop() {
        let raw = repo.get_object(&tree)?;
        for e in Tree::decode(&raw.payload, repo.oid_kind())?.entries {
            let path = format!("{dir}{}", e.name);
            let all = format!("{digits}{}", e.name);
            if e.mode.is_tree() && e.name.len() == 2 && hex(&e.name) && all.len() < width {
                stack.push((format!("{path}/"), all, e.oid));
            } else if !e.mode.is_tree() && all.len() == width && hex(&e.name) {
                notes.insert(all.to_ascii_lowercase(), e.oid);
            } else {
                others.insert(path, (e.mode, e.oid));
            }
        }
    }
    Ok((notes, others))
}

/// Write the notes as one flat tree, with the other entries where they were.
pub(super) fn write_tree(
    repo: &mut Repository,
    notes: &NoteMap,
    others: &Others,
) -> CliResult<Oid> {
    let notes = notes
        .iter()
        .map(|(name, oid)| (name.as_str(), TreeMode::File, *oid));
    let others = others
        .iter()
        .map(|(path, (mode, oid))| (path.as_str(), *mode, *oid));
    write_level(repo, notes.chain(others).collect())
}

fn write_level(repo: &mut Repository, level: Vec<(&str, TreeMode, Oid)>) -> CliResult<Oid> {
    let mut entries = Vec::new();
    let mut below: BTreeMap<&str, Vec<(&str, TreeMode, Oid)>> = BTreeMap::new();
    for (path, mode, oid) in level {
        match path.split_once('/') {
            Some((dir, rest)) => below.entry(dir).or_default().push((rest, mode, oid)),
            None => entries.push(TreeEntry {
                mode,
                name: path.to_string(),
                oid,
            }),
        }
    }
    for (dir, level) in below {
        entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: dir.to_string(),
            oid: write_level(repo, level)?,
        });
    }
    let raw = RawObject::new(ObjectKind::Tree, Tree::new(entries)?.encode()?);
    let format = repo.object_format();
    Ok(repo.store_mut().put(format, &raw)?)
}

impl Notes {
    /// Commit the notes with `message`.
    pub(super) fn store(
        &self,
        repo: &mut Repository,
        notes_ref: &str,
        message: &str,
    ) -> CliResult<()> {
        let commit = Commit {
            tree: write_tree(repo, &self.notes, &self.others)?,
            parents: self.parent.into_iter().collect(),
            author: commit_signature()?,
            committer: committer_signature()?,
            gpgsig: None,
            message: format!("{message}\n"),
        };
        let raw = RawObject::new(ObjectKind::Commit, commit.encode()?);
        let format = repo.object_format();
        let new = repo.store_mut().put(format, &raw)?;
        let old = repo.refs().resolve(notes_ref).ok();
        repo.refs_mut().update(notes_ref, &new, old.as_ref())?;
        let what = format!("notes: {message}");
        let _ = crate::reflog::append_reflog(repo, notes_ref, old.as_ref(), &new, &what);
        Ok(())
    }
}
