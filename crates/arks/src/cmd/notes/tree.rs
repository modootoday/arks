//! The tree of a notes ref: the notes, and the entries that are no notes.

use crate::cmd::shared::{commit_signature, committer_signature};
use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_refs::RefsError;
use arks_repo::Repository;
use arks_store::{FilesystemGitStore, ObjectStore};
use std::collections::{BTreeMap, BTreeSet};

/// Object id in hex -> note blob.
pub(super) type NoteMap = BTreeMap<String, Oid>;
/// Path -> what stands there and is no note. It is written back as it was.
pub(super) type Others = BTreeMap<String, (TreeMode, Oid)>;

/// How often the ref may move under a change before it is given up.
const ROUNDS: usize = 50;

/// What a notes ref holds, and what a command makes of it in `notes`.
#[derive(Default)]
pub(super) struct Notes {
    tip: Option<Oid>,
    /// The tip, when it is a commit.
    parent: Option<Oid>,
    read: NoteMap,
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
        tip: Some(tip),
        parent: (obj.kind == ObjectKind::Commit).then_some(tip),
        read: notes.clone(),
        notes,
        others,
    })
}

/// The notes below `tree`, in any fan-out, and the entries that are no notes.
/// An object that has a note at more than one path gets the texts of all.
pub(super) fn read_tree(repo: &Repository, tree: Oid) -> CliResult<(NoteMap, Others)> {
    let width = repo.oid_kind().digest_len() * 2;
    let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    let (mut found, mut others) = (Vec::new(), Others::new());
    let mut stack = vec![(String::new(), String::new(), tree)];
    while let Some((dir, digits, tree)) = stack.pop() {
        let raw = repo.get_object(&tree)?;
        for e in Tree::decode(&raw.payload, repo.oid_kind())?.entries {
            let path = format!("{dir}{}", e.name);
            let all = format!("{digits}{}", e.name);
            if e.mode.is_tree() && e.name.len() == 2 && hex(&e.name) && all.len() < width {
                stack.push((format!("{path}/"), all, e.oid));
            } else if !e.mode.is_tree() && all.len() == width && hex(&e.name) {
                found.push((dir.len(), all.to_ascii_lowercase(), e.oid));
            } else {
                others.insert(path, (e.mode, e.oid));
            }
        }
    }
    // Git puts the text with the longest path first (observed with 2.43.0).
    found.sort_by_key(|(depth, ..)| std::cmp::Reverse(*depth));
    let mut notes = NoteMap::new();
    for (_, key, note) in found {
        let note = match notes.get(&key) {
            Some(first) => join(repo, first, &note)?,
            None => note,
        };
        notes.insert(key, note);
    }
    Ok((notes, others))
}

/// One note with the text of both, an empty line between them.
fn join(repo: &Repository, first: &Oid, second: &Oid) -> CliResult<Oid> {
    if first == second {
        return Ok(*first);
    }
    let text = |note| Ok::<_, CliError>(repo.get_object(note)?.payload);
    let raw = RawObject::new(ObjectKind::Blob, concatenated(text(first)?, text(second)?));
    let mut store = FilesystemGitStore::open(repo.store().objects_dir());
    Ok(store.put(repo.object_format(), &raw)?)
}

/// Both texts with an empty line between them; an empty one leaves the other as it is.
pub(super) fn concatenated(mut first: Vec<u8>, second: Vec<u8>) -> Vec<u8> {
    if first.is_empty() || second.is_empty() {
        first.extend(second);
        return first;
    }
    if first.ends_with(b"\n") {
        first.pop();
    }
    first.extend_from_slice(b"\n\n");
    first.extend(second);
    first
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

/// What to say when the ref cannot be moved. A lock that stays is REF-016 of
/// the concurrency catalog: waited for as long as git does, then refused.
pub(super) fn not_moved(repo: &Repository, notes_ref: &str, e: RefsError) -> CliError {
    if !matches!(e, RefsError::LockFailed(_)) {
        return e.into();
    }
    let lock = repo.common_dir().join(format!("{notes_ref}.lock"));
    CliError::fatal(format!(
        "update_ref failed for ref '{notes_ref}': cannot lock ref '{notes_ref}': \
         Unable to create '{}': File exists.\n\
         hint: another process holds this lock, or left it behind (REF-016)",
        lock.display()
    ))
}

impl Notes {
    /// Commit the notes with `message` on top of the tip that was read.
    ///
    /// When another process has moved the ref meanwhile, its notes are read and
    /// the change is made to them, so the notes of both are kept. Git reports
    /// success there and loses notes (observed with 2.43.0).
    pub(super) fn store(
        self,
        repo: &mut Repository,
        notes_ref: &str,
        message: &str,
    ) -> CliResult<()> {
        let people = (commit_signature()?, committer_signature()?);
        self.store_as(repo, notes_ref, message, &people, |_| {})
    }

    /// `before_update` runs before each try to move the ref.
    fn store_as(
        mut self,
        repo: &mut Repository,
        notes_ref: &str,
        message: &str,
        (author, committer): &(Signature, Signature),
        mut before_update: impl FnMut(usize),
    ) -> CliResult<()> {
        let mut round = 0;
        loop {
            let commit = Commit {
                tree: write_tree(repo, &self.notes, &self.others)?,
                parents: self.parent.into_iter().collect(),
                author: author.clone(),
                committer: committer.clone(),
                gpgsig: None,
                message: format!("{message}\n"),
            };
            let raw = RawObject::new(ObjectKind::Commit, commit.encode()?);
            let format = repo.object_format();
            let new = repo.store_mut().put(format, &raw)?;
            before_update(round);
            round += 1;
            let refs = repo.refs_mut();
            let moved = match self.tip {
                Some(tip) => refs.update(notes_ref, &new, Some(&tip)),
                None => refs.update_if_absent(notes_ref, &new),
            };
            match moved {
                Ok(()) => {
                    let what = format!("notes: {message}");
                    let old = self.tip.as_ref();
                    let _ = crate::reflog::append_reflog(repo, notes_ref, old, &new, &what);
                    return Ok(());
                }
                Err(RefsError::UpdateRejected { .. }) if round < ROUNDS => {
                    self = self.on_top_of(load(repo, notes_ref)?)?;
                }
                Err(e) => return Err(not_moved(repo, notes_ref, e)),
            }
        }
    }

    /// What this command changed, made to `now`. Refused only when both changed
    /// the note of the same object.
    fn on_top_of(self, mut now: Self) -> CliResult<Self> {
        let keys: BTreeSet<&String> = self.read.keys().chain(self.notes.keys()).collect();
        for key in keys {
            let (was, is) = (self.read.get(key), self.notes.get(key));
            let theirs = now.read.get(key);
            if was == is || theirs == is {
                continue;
            }
            if theirs != was {
                return Err(CliError::fatal(format!(
                    "the notes for object {key} were changed by another process"
                )));
            }
            match is {
                Some(note) => now.notes.insert(key.clone(), *note),
                None => now.notes.remove(key),
            };
        }
        Ok(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const REF: &str = "refs/notes/commits";

    fn open(dir: &Path) -> Repository {
        Repository::open(dir).unwrap()
    }

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["objects", "refs/heads"] {
            std::fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(dir.path().join("config"), "[core]\n\tbare = true\n").unwrap();
        dir
    }

    fn people() -> (Signature, Signature) {
        let one = Signature {
            name: "N".into(),
            email: "n@example.com".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        (one.clone(), one)
    }

    fn key(n: usize) -> String {
        format!("{n:040x}")
    }

    fn set(dir: &Path, notes: &mut Notes, n: usize, text: &str) {
        let raw = RawObject::new(ObjectKind::Blob, text.as_bytes().to_vec());
        let mut repo = open(dir);
        let format = repo.object_format();
        let blob = repo.store_mut().put(format, &raw).unwrap();
        notes.notes.insert(key(n), blob);
    }

    /// What another process does: it reads, adds one note and writes.
    fn other_process(dir: &Path, n: usize, text: &str) {
        let mut repo = open(dir);
        let mut notes = load(&repo, REF).unwrap();
        set(dir, &mut notes, n, text);
        notes
            .store_as(&mut repo, REF, "other", &people(), |_| {})
            .unwrap();
    }

    #[test]
    fn a_ref_that_moves_before_the_update_keeps_the_notes_of_both() {
        for first in [true, false] {
            let dir = repository();
            let dir = dir.path();
            if !first {
                other_process(dir, 1, "before");
            }
            let mut repo = open(dir);
            let mut notes = load(&repo, REF).unwrap();
            set(dir, &mut notes, 2, "ours");
            notes
                .store_as(&mut repo, REF, "ours", &people(), |round| {
                    if round < 3 {
                        other_process(dir, 10 + round, "theirs");
                    }
                })
                .unwrap();
            let mut want = vec![key(2), key(10), key(11), key(12)];
            if !first {
                want.insert(0, key(1));
            }
            let now = load(&open(dir), REF).unwrap().notes;
            assert_eq!(now.into_keys().collect::<Vec<_>>(), want);
        }
    }

    #[test]
    fn two_changes_to_one_note_are_refused_unless_they_are_the_same() {
        for (theirs, refused) in [("other", true), ("ours", false)] {
            let dir = repository();
            let dir = dir.path();
            let mut repo = open(dir);
            let mut notes = load(&repo, REF).unwrap();
            set(dir, &mut notes, 2, "ours");
            let done = notes.store_as(&mut repo, REF, "ours", &people(), |round| {
                if round == 0 {
                    other_process(dir, 2, theirs);
                }
            });
            assert_eq!(done.is_err(), refused);
            let note = load(&open(dir), REF).unwrap().notes[&key(2)];
            assert_eq!(
                open(dir).get_object(&note).unwrap().payload,
                theirs.as_bytes()
            );
        }
    }

    #[test]
    fn the_change_is_given_up_after_a_fixed_number_of_rounds() {
        let dir = repository();
        let dir = dir.path();
        let mut repo = open(dir);
        let mut notes = load(&repo, REF).unwrap();
        set(dir, &mut notes, 1, "ours");
        let mut rounds = 0;
        let done = notes.store_as(&mut repo, REF, "ours", &people(), |round| {
            rounds += 1;
            other_process(dir, 100 + round, "theirs");
        });
        assert!(done.is_err());
        assert_eq!(rounds, ROUNDS);
        let now = load(&open(dir), REF).unwrap().notes;
        assert_eq!(now.len(), ROUNDS);
    }
}
