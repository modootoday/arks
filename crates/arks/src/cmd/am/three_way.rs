//! `am -3`: a mail that does not apply as it is is merged as a whole.
//!
//! The `index` lines of the mail name the contents that it was made from. They are the base,
//! the mail applied to them is the other side, and `HEAD` is ours. This way each change comes
//! into the place where it belongs, and the files without a conflict are there when `am` stops.
//!
//! Cite: <https://git-scm.com/docs/git-am> (`--3way`).

use crate::cmd::merge_engine::{
    Favor, MergeLabels, MergeResult, edited, may_merge_in_worktree, merge_trees_in_memory,
    merge_trees_worktree, write_version,
};
use crate::cmd::merge_helpers::{Side, entry_for, tree_sides};
use crate::cmd::merge_strategies::{empty_tree, tree_of};
use crate::cmd::replay::{PathDelta, put_blob};
use crate::cmd::replay_room::{Room, non_directory_parent};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_index::IndexEntry;
use arks_object::{FilePatch, ObjectKind, apply_hunks};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

type Files = BTreeMap<String, Side>;

/// What came of the merge.
pub(super) enum Merged {
    /// No conflict. Nothing is written yet.
    Clean(Change),
    /// `HEAD` has all of it.
    Nothing,
    /// The errors to show. With a conflict, index and work tree have the result.
    Stopped(String),
}

/// A merge without a conflict.
pub(super) struct Change {
    base: Oid,
    ours: Oid,
    theirs: Oid,
    pub deltas: Vec<PathDelta>,
}

impl Change {
    /// Write index and work tree, with the modes. The inner error is for the user: files are in
    /// the way, and nothing is written.
    pub(super) fn write(&self) -> CliResult<Result<(), String>> {
        let mut repo = open_repo()?;
        let written = write(&mut repo, [&self.base, &self.ours, &self.theirs], "");
        Ok(written?.map(|_| ()))
    }
}

/// Write the merge of the trees base, ours and theirs.
fn write(
    repo: &mut Repository,
    [base, ours, theirs]: [&Oid; 3],
    subject: &str,
) -> CliResult<Result<MergeResult, String>> {
    let labels = MergeLabels {
        ours: "HEAD".into(),
        base: "base".into(),
        theirs: subject.to_owned(),
        diff3: false,
        favor: Favor::None,
        ..Default::default()
    };
    let work = work_tree(repo)?;
    let _lock = crate::index_lock::keep(repo)?;
    // All that refuses the merge comes before the first directory is taken away.
    let merged = may_merge_in_worktree(repo, &work, [base, ours, theirs], &labels);
    if let Ok(files) = &merged
        && let Some(why) = make_room(repo, &work, ours, files)?
    {
        return Ok(Err(format!("{why}\n{FAILED}")));
    }
    let merged =
        merged.and_then(|_| merge_trees_worktree(repo, &work, base, ours, theirs, true, &labels));
    match merged {
        Ok(result) => {
            write_kept(repo, &work, ours, &result)?;
            Ok(Ok(result))
        }
        // Files of the user are in the way.
        Err(CliError::Exit(1, why)) => Ok(Err(format!("{why}\n{FAILED}"))),
        Err(e) => Err(e),
    }
}

/// Our version of each file that the mail deletes and we changed, unless there is a file already.
fn write_kept(repo: &Repository, work: &Path, ours: &Oid, result: &MergeResult) -> CliResult<()> {
    let kept = |path: &&String| result.has(path) == [true, true, false];
    let kept: Vec<&String> = result.conflicts.iter().filter(kept).collect();
    if kept.is_empty() {
        return Ok(());
    }
    let files = tree_sides(repo, ours)?;
    for path in kept {
        let is_free = work.join(path).symlink_metadata().is_err();
        if let Some(side) = files.get(path).filter(|_| is_free) {
            write_version(repo, work, path, (side.mode, side.oid))?;
        }
    }
    Ok(())
}

/// Take away the directories in the place of the new ones of the files that the merge writes. A
/// name that only the mail has does not count: its change can belong to a file that we have
/// renamed, and what lies there stays. The text names the edited
/// files in them, or the directories with files that git keeps: nothing is taken away then.
fn make_room(
    repo: &Repository,
    work: &Path,
    ours: &Oid,
    files: &BTreeSet<String>,
) -> CliResult<Option<String>> {
    let head = tree_sides(repo, ours)?;
    let is_dir = |path: &&String| {
        non_directory_parent(work, path).is_none()
            && work.join(path).symlink_metadata().is_ok_and(|m| m.is_dir())
    };
    let new = files.iter().filter(|path| !head.contains_key(*path));
    let directories: Vec<&String> = new.filter(is_dir).collect();
    let mut changed = String::new();
    for entry in &read_index(repo)?.entries {
        let below = |dir: &&String| {
            let rest = entry.path.strip_prefix(dir.as_str());
            rest.is_some_and(|rest| rest.starts_with('/'))
        };
        if directories.iter().any(below) && edited(repo, work, entry)? {
            changed.push_str(&format!("\t{}\n", entry.path));
        }
    }
    if !changed.is_empty() {
        return Ok(Some(format!(
            "error: Your local changes to the following files would be overwritten by merge:\n{changed}Please commit your changes or stash them before you merge.\nAborting"
        )));
    }
    // The directory that `am` was started in stays.
    let here = std::env::current_dir().and_then(|dir| dir.canonicalize());
    let is_here = |path: &&&String| {
        let dir = work.join(path).canonicalize();
        dir.is_ok_and(|dir| here.as_ref().is_ok_and(|here| dir == *here))
    };
    if let Some(path) = directories.iter().find(is_here) {
        let what = "Refusing to remove the current working directory";
        return Ok(Some(format!("error: {what}:\n\t{path}\n\nAborting")));
    }
    let mut room = Room::new(work, |path: &str| head.contains_key(path));
    let mut kept = String::new();
    for path in &directories {
        if room.untracked_in_the_way(path, false).is_some() {
            kept.push_str(&format!("\t{path}\n"));
        }
    }
    if kept.is_empty() {
        for path in directories {
            room.make(path, false);
        }
        return Ok(None);
    }
    let what = "Updating the following directories would lose untracked files in them";
    Ok(Some(format!("error: {what}:\n{kept}\nAborting")))
}

/// The base and the other side.
#[derive(Default)]
struct Sides {
    base: Files,
    theirs: Files,
    /// Names that the mail has given to a file or whose contents it has changed.
    made: BTreeSet<String>,
}

/// The contents that `hex` in an `index` line names.
fn blob(repo: &Repository, hex: &str) -> Option<(Oid, Vec<u8>)> {
    let oid = resolve_rev(repo, hex).ok()?;
    let object = repo.get_object(&oid).ok()?;
    (object.kind == ObjectKind::Blob).then_some((oid, object.payload))
}

fn does_not_apply(path: &str, line: usize) -> String {
    format!(
        "error: patch failed: {path}:{line}\nerror: {path}: patch does not apply\n\
         error: Did you hand edit your patch?\nIt does not apply to blobs recorded in its index."
    )
}

impl Sides {
    /// Where the change of a file starts.
    fn start(&mut self, repo: &Repository, fp: &FilePatch, head: &Files) -> Result<Side, String> {
        let old = fp.old_path.as_deref().unwrap_or_default();
        // A rename takes the file from before the mail, not the one that has its name by now.
        let is_taken =
            fp.new_path.as_ref().is_some_and(|new| new != old) && self.made.contains(old);
        let known = if is_taken { &self.base } else { &self.theirs };
        if let Some(side) = known.get(old) {
            return Ok(*side);
        }
        if self.base.contains_key(old) {
            return Err(does_not_apply(old, 0));
        }
        let ours = head.get(old);
        let named = fp.index_oids.as_ref();
        // Without a change of the contents there is no `index` line.
        let oid = match named {
            Some((hex, _)) => blob(repo, hex).map(|(oid, _)| oid),
            None if fp.hunks.is_empty() && !fp.binary => ours.map(|side| side.oid),
            None => None,
        };
        let oid = oid.ok_or_else(|| {
            format!("error: sha1 information is lacking or useless ({old}).\n{NO_BASE}")
        })?;
        let mode = fp.old_mode.or(ours.map(|side| side.mode));
        let mode = mode.unwrap_or(0o100644);
        let side = Side { mode, oid };
        self.base.insert(old.to_owned(), side);
        if !is_taken {
            self.theirs.insert(old.to_owned(), side);
        }
        Ok(side)
    }

    /// Apply the patch of one file to the other side.
    fn change(
        &mut self,
        repo: &mut Repository,
        fp: &FilePatch,
        head: &Files,
    ) -> CliResult<Result<(), String>> {
        let shown = fp.display_path();
        let start = match &fp.old_path {
            Some(_) => match self.start(repo, fp, head) {
                Ok(side) => Some(side),
                Err(why) => return Ok(Err(why)),
            },
            None => None,
        };
        let before = match &start {
            Some(side) => repo.get_object(&side.oid)?.payload,
            None => Vec::new(),
        };
        let full_len = repo.head_oid()?.to_hex().len();
        let after = if fp.binary {
            // As in git, only a full name stands for the contents of a binary file.
            let named = fp.index_oids.as_ref();
            let named = named.filter(|(_, hex)| hex.len() == full_len);
            let found = named.and_then(|(_, hex)| blob(repo, hex));
            match found {
                Some((_, bytes)) => bytes,
                None if fp.new_path.is_none() && named.is_some() => Vec::new(),
                None => return Ok(Err(does_not_apply(shown, 0))),
            }
        } else {
            match apply_hunks(&before, fp) {
                Ok(bytes) if fp.new_path.is_none() && !bytes.is_empty() => {
                    let why = format!("error: deleted file {shown} still has contents");
                    return Ok(Err(format!("{why}\n{NO_BASE}")));
                }
                Ok(bytes) => bytes,
                Err(line) => return Ok(Err(does_not_apply(shown, line))),
            }
        };
        if let Some(old) = fp.old_path.as_ref().filter(|old| !self.made.contains(*old)) {
            self.theirs.remove(old);
        }
        if let Some(new) = &fp.new_path {
            let mode = fp.new_mode.or(start.map(|side| side.mode));
            let side = Side {
                mode: mode.unwrap_or(0o100644),
                oid: put_blob(repo, &after)?,
            };
            self.theirs.insert(new.clone(), side);
            self.made.insert(new.clone());
        }
        Ok(Ok(()))
    }
}

fn tree(repo: &mut Repository, files: &Files) -> CliResult<Oid> {
    if files.is_empty() {
        return empty_tree(repo);
    }
    if let Some(path) = files.keys().find(|path| path.split('/').any(str::is_empty)) {
        return Err(CliError::Msg(format!("invalid path '{path}'")));
    }
    let entries: Vec<_> = files.iter().map(|(p, s)| entry_for(p, s, 0)).collect();
    let format = repo.object_format();
    crate::write_tree::write_tree_from_index(repo.store_mut(), &entries, format)
}

/// Merge `files` as a whole.
pub(super) fn merge(
    repo: &mut Repository,
    files: &[FilePatch],
    subject: &str,
    is_quiet: bool,
) -> CliResult<Merged> {
    let ours = repo.head_oid()?;
    let ours = tree_of(repo, &ours)?;
    let head = tree_sides(repo, &ours)?;
    let other = files.iter().filter(|fp| other_than_file(fp, &head));
    let other: Vec<&FilePatch> = other.collect();
    let only_files = |fp: &FilePatch| {
        let why = "only files can be merged with --3way";
        Ok(Merged::Stopped(format!(
            "error: {}: {why}\n{FAILED}",
            fp.display_path()
        )))
    };
    if let Some(fp) = other.iter().find(|fp| !is_same_link(fp, &head)) {
        return only_files(fp);
    }
    let mut sides = Sides::default();
    for fp in files {
        if let Err(why) = sides.change(repo, fp, &head)? {
            return Ok(Merged::Stopped(why));
        }
    }
    if let Some((file, below)) = in_the_way(&sides, &head) {
        return Ok(Merged::Stopped(format!(
            "error: {file}: a file is where {below} needs a directory\n{FAILED}"
        )));
    }
    let say = |line: &str| {
        if !is_quiet {
            println!("{line}");
        }
    };
    say("Using index info to reconstruct a base tree...");
    for (path, side) in &sides.base {
        match head.get(path) {
            None => say(&format!("A\t{path}")),
            Some(now) if now.oid != side.oid => say(&format!("M\t{path}")),
            Some(_) => {}
        }
    }
    say("Falling back to patching base and 3-way merge...");
    let base = tree(repo, &sides.base);
    let (base, theirs) = match base.and_then(|base| Ok((base, tree(repo, &sides.theirs)?))) {
        Ok(trees) => trees,
        Err(why) => return Ok(Merged::Stopped(format!("error: {why}\n{NO_BASE}"))),
    };
    let result = merge_trees_in_memory(repo, &base, &ours, &theirs)?;
    if let Some(merged) = result.tree {
        for path in &result.auto_merged {
            result.merged_lines(path).iter().for_each(|line| say(line));
        }
        if merged == ours {
            say("No changes -- Patch already applied.");
            return Ok(Merged::Nothing);
        }
        let deltas = changes(&head, &tree_sides(repo, &merged)?);
        return Ok(Merged::Clean(Change {
            base,
            ours,
            theirs,
            deltas,
        }));
    }
    if let Some(fp) = other.first() {
        return only_files(fp);
    }
    if let Some((file, below)) = stays_in_the_way(&result.conflicts, &sides.theirs, &head) {
        return Ok(Merged::Stopped(format!(
            "error: {file}: a file is where {below} needs a directory\n{FAILED}"
        )));
    }
    // A new file that the merge does not name would be left out: nothing is written then.
    let is_left_out = |path: &&String| {
        let (ours, theirs) = (head.get(*path), sides.theirs.get(*path));
        let is_other = ours.map(|side| side.oid) != theirs.map(|side| side.oid);
        ours.is_some() && is_other && !result.conflicts.contains(path)
    };
    let new = files.iter().filter(|fp| fp.old_path.is_none());
    let mut new = new.filter_map(|fp| fp.new_path.as_ref());
    if let Some(path) = new.find(is_left_out) {
        return Ok(Merged::Stopped(format!(
            "error: {path}: HEAD has another file with this name\n{FAILED}"
        )));
    }
    let result = match write(repo, [&base, &ours, &theirs], subject)? {
        Ok(result) => result,
        Err(why) => return Ok(Merged::Stopped(why)),
    };
    let index = read_index(repo)?;
    for line in conflicts(&result, &index.entries, subject) {
        say(&line);
    }
    Ok(Merged::Stopped(FAILED.to_owned()))
}

const NO_BASE: &str = "error: could not build fake ancestor";
const FAILED: &str = "error: Failed to merge in the changes.";

/// A file of one side whose name is a directory of the other side. The merge can not write
/// both, so it does not begin.
fn in_the_way<'a>(sides: &'a Sides, head: &'a Files) -> Option<(&'a str, &'a str)> {
    let is_removed = |path: &str| sides.base.contains_key(path) && !sides.theirs.contains_key(path);
    let above = |path: &'a str| path.match_indices('/').map(move |(end, _)| &path[..end]);
    let mut theirs = sides.theirs.keys();
    let over_ours = theirs.find_map(|path| {
        let mut dirs = above(path);
        let file = dirs.find(|dir| head.contains_key(*dir) && !is_removed(dir))?;
        Some((file, path.as_str()))
    });
    over_ours.or_else(|| {
        head.keys()
            .filter(|path| !is_removed(path))
            .find_map(|path| {
                let mut dirs = above(path);
                let file = dirs.find(|dir| sides.theirs.contains_key(*dir))?;
                Some((file, path.as_str()))
            })
    })
}

/// The same for a file that the mail deletes and `HEAD` has changed: it stays, as a conflict.
fn stays_in_the_way<'a>(
    conflicts: &'a [String],
    theirs: &'a Files,
    head: &Files,
) -> Option<(&'a str, &'a str)> {
    let mut ours = conflicts.iter().filter(|path| head.contains_key(*path));
    ours.find_map(|path| {
        let mut dirs = path.match_indices('/').map(|(end, _)| &path[..end]);
        if let Some(file) = dirs.find(|dir| theirs.contains_key(*dir)) {
            return Some((file, path.as_str()));
        }
        let dir = format!("{path}/");
        let (below, _) = theirs.range(dir.clone()..).next()?;
        below
            .starts_with(&dir)
            .then_some((path.as_str(), below.as_str()))
    })
}

/// Is one of the paths of `fp` something else than a file, before it or after it?
fn other_than_file(fp: &FilePatch, head: &Files) -> bool {
    let is_other = |mode: u32| mode & 0o170000 != 0o100000;
    let paths = [fp.old_path.as_ref(), fp.new_path.as_ref()];
    let in_head = paths.map(|path| head.get(path?).map(|side| side.mode));
    let mut modes = [fp.old_mode, fp.new_mode].into_iter().chain(in_head);
    modes.any(|mode| mode.is_some_and(is_other))
}

/// Does `fp` change or remove a link of `head` that is a link before and after it?
fn is_same_link(fp: &FilePatch, head: &Files) -> bool {
    let link = |mode: Option<u32>| mode.is_none_or(|mode| mode == 0o120000);
    let old = fp.old_path.as_ref();
    let is_there = old
        .and_then(|path| head.get(path))
        .is_some_and(|side| side.mode == 0o120000);
    let stays = fp.new_path.is_none() || fp.new_path.as_ref() == old;
    is_there && stays && link(fp.old_mode) && link(fp.new_mode)
}

/// The changes of contents from `head` to `merged`.
fn changes(head: &Files, merged: &Files) -> Vec<PathDelta> {
    let paths: BTreeSet<&String> = head.keys().chain(merged.keys()).collect();
    let oid = |files: &Files, path: &String| files.get(path).map(|side| side.oid);
    let deltas = paths.into_iter().map(|path| PathDelta {
        path: path.clone(),
        base: oid(head, path),
        tip: oid(merged, path),
    });
    deltas.filter(|delta| delta.base != delta.tip).collect()
}

/// The lines about the files that were merged.
fn conflicts(result: &MergeResult, index: &[IndexEntry], subject: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for path in &result.auto_merged {
        if !result.conflicts.contains(path) {
            lines.extend(result.merged_lines(path));
        }
    }
    for path in &result.conflicts {
        // The stages tell which sides have the file, also after a rename.
        let has = |stage: u16| {
            let mut found = index.iter().filter(|entry| &entry.path == path);
            found.any(|entry| (entry.flags >> 12) & 3 == stage)
        };
        let kind = match (has(2), has(3)) {
            (true, true) if has(1) => "content",
            (true, true) => "add/add",
            (is_ours, _) => {
                let (gone, kept) = if is_ours {
                    (subject, "HEAD")
                } else {
                    ("HEAD", subject)
                };
                lines.push(format!(
                    "CONFLICT (modify/delete): {path} deleted in {gone} and modified in {kept}.  \
                     Version {kept} of {path} left in tree."
                ));
                continue;
            }
        };
        lines.push(format!("Auto-merging {path}"));
        lines.push(format!("CONFLICT ({kind}): Merge conflict in {path}"));
    }
    lines
}
