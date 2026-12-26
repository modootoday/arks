//! What a three-way merge writes, before anything is written.
//!
//! Primary: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/merge-strategies>.
//! The stages, texts and words of the conflicts of renamed files are measured with git 2.43.0
//! and 2.56.1.

use super::renames::{kind, renamed};
use super::{Files, MergeLabels, MergePlan, Side, WorkOp, blob_sides, merge_path_sides, stage_n};
use crate::cmd::diffcore::rename::LimitNote;
use crate::cmd::merge_driver::{merge_content_with, merge_mode, warn_binary};
use crate::error::CliResult;
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};

/// A file that one side renamed, on its way to the result.
struct Moved {
    /// Our and their version, with the changes of the other side merged in.
    ours: Option<Side>,
    theirs: Option<Side>,
    /// What the merge said when it conflicted, with the old name.
    words: Vec<(String, String)>,
    /// The other side renamed the same file too, to another name.
    is_renamed_twice: bool,
}

/// The result of the merge, before anything is written.
pub(super) fn plan_trees(
    repo: &Repository,
    base: &Oid,
    ours: &Oid,
    theirs: &Oid,
    labels: &MergeLabels,
) -> CliResult<MergePlan> {
    let base = blob_sides(repo, base)?;
    let ours = blob_sides(repo, ours)?;
    let theirs = blob_sides(repo, theirs)?;
    let (our_names, their_names) = match labels.renames.search(repo) {
        Some(search) => {
            let _note = LimitNote::for_merge();
            (
                renamed(repo, &search, &base, &ours, &theirs)?,
                renamed(repo, &search, &base, &theirs, &ours)?,
            )
        }
        None => Default::default(),
    };
    // A side can have something else at the old name: a link where the file was.
    let is_other = |files: &Files, old: &str| {
        let own = files.get(old);
        own.is_some_and(|own| kind(own) != kind(&base[old]))
    };
    let now = |names: &BTreeMap<String, String>, files: &Files, old: &String| {
        let kept = || (files.contains_key(old) && !is_other(files, old)).then(|| old.clone());
        names.get(old).cloned().or_else(kept)
    };

    let mut plan = MergePlan::default();
    let mut handled: BTreeSet<String> = BTreeSet::new();
    // By new name: the files that meet another one there.
    let mut meeting: BTreeMap<String, Moved> = BTreeMap::new();
    let mut left = Vec::new();
    let renamed: BTreeSet<&String> = our_names.keys().chain(their_names.keys()).collect();
    for old in renamed {
        let x = &base[old];
        let (o, t) = (now(&our_names, &ours, old), now(&their_names, &theirs, old));
        handled.insert(old.clone());
        if is_other(&ours, old) || is_other(&theirs, old) {
            let at = |files: &'_ Files| files.get(old).filter(|_| is_other(files, old)).cloned();
            left.push((old, at(&ours), at(&theirs)));
        } else {
            plan.ops.push(WorkOp::Remove(old.clone()));
        }
        let is_both = our_names.contains_key(old) && their_names.contains_key(old);
        // Where the file is in the result, unless both sides chose a name of their own.
        let new = our_names.get(old).or(their_names.get(old)).unwrap();
        let other = if our_names.contains_key(old) {
            &theirs
        } else {
            &ours
        };
        let is_alone = o == t || !other.contains_key(new);
        if !(is_both && o != t) && is_alone {
            handled.insert(new.clone());
            let (y, z) = (o.as_ref().map(|p| &ours[p]), t.as_ref().map(|p| &theirs[p]));
            if let (Some(o), Some(t)) = (&o, &t) {
                let labels = labels_of(labels, old, o, t);
                let ours_at_target = o == new;
                merge_path_sides(repo, &labels, new, Some(x), y, z, ours_at_target, &mut plan)?;
            } else {
                let is_replaced = left.last().is_some_and(|(path, ..)| *path == old);
                rename_delete(&mut plan, labels, [old, new], x, y, z, is_replaced);
            }
            continue;
        }
        let (y, z) = (o.as_ref().map(|p| &ours[p]), t.as_ref().map(|p| &theirs[p]));
        let mut y = y.cloned();
        let mut z = z.cloned();
        let mut words = Vec::new();
        if let (Some(a), Some(b), Some(o), Some(t)) = (&y, &z, &o, &t) {
            let labels = labels_of(labels, old, o, t);
            let (a, b, conflict) = both_changes(repo, &labels, old, [x, a, b], &mut plan)?;
            if conflict && !is_both {
                words.push(format!(
                    "CONFLICT (rename involved in collision): rename of {old} -> {new} has content conflicts AND collides with another path; this may result in nested conflict markers."
                ));
            }
            (y, z) = (Some(a), Some(b));
        }
        if o.is_none() != t.is_none() && !left.last().is_some_and(|(path, ..)| *path == old) {
            words.push(rename_delete_words(labels, [old, new], t.is_none()));
        }
        if is_both {
            let (o, t) = (o.unwrap(), t.unwrap());
            plan.conflicts.push(old.clone());
            plan.entries.push(stage_n(old, x, 1));
            let said = plan.words.entry(old.clone()).or_default();
            if plan.auto_merged.contains(old) {
                said.push(format!("Auto-merging {old}"));
            }
            said.push(format!(
                "CONFLICT (rename/rename): {old} renamed to {o} in {} and to {t} in {}.",
                labels.ours, labels.theirs
            ));
            let at_ours = meeting.entry(o).or_insert_with(Moved::none);
            (at_ours.ours, at_ours.is_renamed_twice) = (y, true);
            let at_theirs = meeting.entry(t).or_insert_with(Moved::none);
            (at_theirs.theirs, at_theirs.is_renamed_twice) = (z, true);
            continue;
        }
        let place = meeting.entry(new.clone()).or_insert_with(Moved::none);
        if our_names.contains_key(old) {
            place.ours = y;
        } else {
            place.theirs = z;
        }
        place
            .words
            .extend(words.into_iter().map(|line| (old.clone(), line)));
    }
    for (path, y, z) in left {
        if !meeting.contains_key(path) {
            merge_path_sides(
                repo,
                labels,
                path,
                None,
                y.as_ref(),
                z.as_ref(),
                true,
                &mut plan,
            )?;
        }
    }
    for (path, moved) in meeting {
        handled.insert(path.clone());
        meet(repo, labels, &path, moved, [&ours, &theirs], &mut plan)?;
    }

    let paths: BTreeSet<&String> = base
        .keys()
        .chain(ours.keys())
        .chain(theirs.keys())
        .collect();
    for path in paths.into_iter().filter(|p| !handled.contains(*p)) {
        let (x, y, z) = (base.get(path), ours.get(path), theirs.get(path));
        merge_path_sides(repo, labels, path, x, y, z, true, &mut plan)?;
    }
    plan.conflicts.sort();
    // A path our side does not have is not in the work tree through git: a
    // file there is the user's (for example kept by `rm --cached`).
    plan.ops
        .retain(|op| !matches!(op, WorkOp::Remove(p) if !ours.contains_key(p)));
    Ok(plan)
}

impl Moved {
    fn none() -> Self {
        Self {
            ours: None,
            theirs: None,
            words: Vec::new(),
            is_renamed_twice: false,
        }
    }
}

/// When the names differ, the conflict markers name the file of each side.
fn labels_of(labels: &MergeLabels, old: &str, ours: &str, theirs: &str) -> MergeLabels {
    let mut labels = labels.clone();
    if ours != theirs {
        labels.ours = format!("{}:{ours}", labels.ours);
        labels.base = format!("{}:{old}", labels.base);
        labels.theirs = format!("{}:{theirs}", labels.theirs);
    }
    labels
}

/// One side renamed the file and the other deleted it, or has something else in its place.
#[allow(clippy::too_many_arguments)]
fn rename_delete(
    plan: &mut MergePlan,
    labels: &MergeLabels,
    [old, new]: [&String; 2],
    x: &Side,
    ours: Option<&Side>,
    theirs: Option<&Side>,
    is_replaced: bool,
) {
    let is_ours = ours.is_some();
    let (side, stage, here, gone) = match (ours, theirs) {
        (Some(y), _) => (y, 2, &labels.ours, &labels.theirs),
        (None, Some(z)) => (z, 3, &labels.theirs, &labels.ours),
        (None, None) => return,
    };
    let mut words = Vec::new();
    if !is_replaced {
        words.push(rename_delete_words(labels, [old, new], is_ours));
    }
    if side.oid != x.oid || is_replaced {
        words.push(format!(
            "CONFLICT (modify/delete): {new} deleted in {gone} and modified in {here}.  Version {here} of {new} left in tree."
        ));
    }
    plan.conflicts.push(new.clone());
    plan.words.insert(new.clone(), words);
    plan.entries.push(stage_n(new, x, 1));
    plan.entries.push(stage_n(new, side, stage));
    plan.ops.push(WorkOp::Write {
        path: new.clone(),
        side: side.clone(),
        ours: stage == 2,
    });
}

fn rename_delete_words(labels: &MergeLabels, [old, new]: [&String; 2], is_ours: bool) -> String {
    let (here, gone) = if is_ours {
        (&labels.ours, &labels.theirs)
    } else {
        (&labels.theirs, &labels.ours)
    };
    format!("CONFLICT (rename/delete): {old} renamed to {new} in {here}, but deleted in {gone}.")
}

/// Our and their version of `old`, each with the changes of both sides, and whether they
/// conflict. A version that cannot be merged stays as its side has it.
fn both_changes(
    repo: &Repository,
    labels: &MergeLabels,
    old: &str,
    [x, y, z]: [&Side; 3],
    plan: &mut MergePlan,
) -> CliResult<(Side, Side, bool)> {
    let mode = merge_mode(Some(x.mode), y.mode, z.mode);
    let with = |oid: &Oid| Side { mode, oid: *oid };
    if y.oid == z.oid || z.oid == x.oid {
        return Ok((with(&y.oid), with(&y.oid), false));
    }
    if y.oid == x.oid {
        return Ok((with(&z.oid), with(&z.oid), false));
    }
    if [y, z].iter().any(|side| kind(side) != 0o100000) {
        return Ok((y.clone(), z.clone(), true));
    }
    let blob = |side: &Side| -> CliResult<Vec<u8>> { Ok(repo.get_object(&side.oid)?.payload) };
    let (base, a, b) = (blob(x)?, blob(y)?, blob(z)?);
    // The result can stand between the markers of another conflict.
    let m = merge_content_with(repo, old, Some(&base), &a, &b, labels, labels.marker + 1)?;
    if m.merged {
        plan.auto_merged.push(old.to_string());
    }
    if m.binary {
        warn_binary(old, &m, labels);
        return Ok((with(&y.oid), with(&z.oid), true));
    }
    let blob = RawObject::new(ObjectKind::Blob, m.bytes);
    let oid = blob.oid(repo.object_format())?;
    plan.made.insert(oid, blob.payload);
    Ok((with(&oid), with(&oid), m.conflict))
}

/// The files that are at `path` after the renames: one of a side, or one of each.
fn meet(
    repo: &Repository,
    labels: &MergeLabels,
    path: &str,
    moved: Moved,
    [ours, theirs]: [&Files; 2],
    plan: &mut MergePlan,
) -> CliResult<()> {
    let y = moved.ours.or_else(|| ours.get(path).cloned());
    let z = moved.theirs.or_else(|| theirs.get(path).cloned());
    let is_same = y.as_ref() == ours.get(path);
    // Both sides had the same file (content and mode) at this name before the renames: git
    // 2.43.0 and 2.56.1 do not stop and take what our side has here after them, also a text
    // with conflict markers.
    if !moved.is_renamed_twice && ours.contains_key(path) && ours.get(path) == theirs.get(path) {
        for (old, line) in moved.words {
            plan.words.entry(old).or_default().push(line);
        }
        let (y, z) = (y.as_ref(), z.as_ref());
        return merge_path_sides(repo, labels, path, z, y, z, is_same, plan);
    }
    let (side, stage) = match (y, z) {
        // The name itself is in question: equal files stay a conflict.
        (Some(y), Some(z)) if y == z && moved.is_renamed_twice => {
            plan.words.insert(path.to_string(), Vec::new());
            plan.conflicts.push(path.to_string());
            plan.entries.push(stage_n(path, &y, 2));
            plan.entries.push(stage_n(path, &z, 3));
            plan.ops.push(WorkOp::Write {
                path: path.to_string(),
                side: y,
                ours: is_same,
            });
            return Ok(());
        }
        (Some(y), Some(z)) => {
            let before = plan.conflicts.len();
            merge_path_sides(repo, labels, path, None, Some(&y), Some(&z), is_same, plan)?;
            if plan.conflicts.len() > before && !moved.words.is_empty() {
                let mut words: Vec<String> =
                    moved.words.into_iter().map(|(_, line)| line).collect();
                if plan.auto_merged.iter().any(|p| p == path) {
                    words.push(format!("Auto-merging {path}"));
                }
                words.push(format!("CONFLICT (add/add): Merge conflict in {path}"));
                plan.words.insert(path.to_string(), words);
            }
            return Ok(());
        }
        (Some(y), None) => (y, 2),
        (None, Some(z)) => (z, 3),
        (None, None) => return Ok(()),
    };
    // Said already, at the old name.
    plan.words.insert(path.to_string(), Vec::new());
    plan.conflicts.push(path.to_string());
    plan.entries.push(stage_n(path, &side, stage));
    plan.ops.push(WorkOp::Write {
        path: path.to_string(),
        side,
        ours: stage == 2 && is_same,
    });
    Ok(())
}
