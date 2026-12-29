//! Two-way tree switch for `checkout` / `switch` / fast-forward `merge`.
//!
//! Git semantics (git-checkout §DESCRIPTION, git-read-tree §Two Tree Merge): moving
//! from the HEAD tree `H` to a target tree `T` keeps local index / working-tree changes
//! for every path that `H` and `T` agree on, updates paths that change between them,
//! and refuses (changing nothing) when a changed path has local modifications or an
//! untracked file would be overwritten.
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §O.

use crate::cmd::entry_mode::{stands_for_a_link, write_link};
use crate::cmd::file_record::FileRecords;
use crate::cmd::in_the_way::{InTheWay, edited_below};
use crate::cmd::replay_room::Room;
use crate::cmd::shared::file_mode;
use crate::cmd::switch_goal::Goal;
use crate::cmd::written_file::entry_of_written;
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TreeFile {
    pub oid: Oid,
    pub mode: u32,
}

/// The name of the tree without entries. Its object need not be in the repository.
pub(crate) fn empty_tree(repo: &Repository) -> CliResult<Oid> {
    Ok(RawObject::new(ObjectKind::Tree, Vec::new()).oid(repo.object_format())?)
}

/// Flatten a commit's tree into `path → (oid, mode)` (gitlinks included as mode 160000).
pub(crate) fn commit_files(
    repo: &Repository,
    commit: &Oid,
) -> CliResult<HashMap<String, TreeFile>> {
    if *commit == empty_tree(repo)? {
        return Ok(HashMap::new());
    }
    let obj = repo.get_object(commit)?;
    let tree = match obj.kind {
        ObjectKind::Commit => Commit::decode(&obj.payload)?.tree,
        ObjectKind::Tree => *commit,
        _ => {
            return Err(CliError::Msg(format!(
                "{} is not a commit",
                commit.to_hex()
            )));
        }
    };
    let mut out = HashMap::new();
    walk(repo, &tree, "", &mut out)?;
    Ok(out)
}

fn walk(
    repo: &Repository,
    tree: &Oid,
    prefix: &str,
    out: &mut HashMap<String, TreeFile>,
) -> CliResult<()> {
    let obj = repo.get_object(tree)?;
    let kind = match repo.object_format() {
        arks_store::ObjectFormat::Sha256 => OidKind::Sha256,
        _ => OidKind::Sha1,
    };
    for e in Tree::decode(&obj.payload, kind)?.entries {
        let path = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}/{}", e.name)
        };
        if e.mode == TreeMode::Tree {
            walk(repo, &e.oid, &path, out)?;
        } else {
            out.insert(
                path,
                TreeFile {
                    oid: e.oid,
                    mode: e.mode.as_str().parse::<u32>().ok().map_or(0o100644, octal),
                },
            );
        }
    }
    Ok(())
}

fn octal(decimal_digits: u32) -> u32 {
    u32::from_str_radix(&decimal_digits.to_string(), 8).unwrap_or(0o100644)
}

fn tree_oid_of(repo: &Repository, oid: &Oid) -> CliResult<Oid> {
    let obj = repo.store().get_shared(oid)?;
    match obj.kind {
        ObjectKind::Commit => crate::cmd::shared::commit_tree_fast(repo, oid),
        ObjectKind::Tree => Ok(*oid),
        _ => Err(CliError::Msg(format!("{} is not a commit", oid.to_hex()))),
    }
}

/// The submodules that the target of a switch does not have.
fn submodules_leaving(pairs: &[crate::cmd::diffcore::Pair]) -> Vec<String> {
    let is_gitlink = |f: Option<u32>| f == Some(0o160000);
    pairs
        .iter()
        .filter(|p| is_gitlink(p.old.as_ref().map(|s| s.mode)) && p.new.is_none())
        .map(|p| p.path().to_owned())
        .collect()
}

/// What stands in the place of a submodule makes room for a directory, as in git.
fn makes_room(work: &Path, leaving: &[String], path: &str) -> bool {
    leaving.iter().any(|dir| {
        crate::cmd::submodule_state::any_below(dir, std::iter::once(&path.to_owned()))
            && fs::symlink_metadata(work.join(dir)).is_ok_and(|m| !m.is_dir())
    })
}

/// Only an empty directory goes away; a populated submodule stays on disk, as in Git.
fn remove_submodules(
    work: &Path,
    gitlinks: &[(String, Option<TreeFile>)],
    updates: &[(String, Option<TreeFile>)],
    removals: &mut std::collections::HashSet<String>,
) {
    for (p, _) in gitlinks.iter().filter(|(_, tv)| tv.is_none()) {
        let new = updates
            .iter()
            .chain(gitlinks)
            .filter(|(_, tv)| tv.is_some());
        let needed = crate::cmd::submodule_state::any_below(p, new.map(|(path, _)| path));
        if crate::cmd::submodule_state::remove_gitlink_dir(work, p, needed) {
            crate::cmd::start_directory::remove_empty_parents(work, &work.join(p));
        }
        removals.insert(p.clone());
    }
}

/// Whether our side of a merge has a submodule that it did not change. What is in its place is
/// then no local change that could be written over.
pub(crate) fn keeps_submodule(base: Option<&TreeFile>, ours: Option<&TreeFile>) -> bool {
    ours.is_some_and(|f| f.mode == 0o160000) && base == ours
}

/// A submodule that moves gets its directory back: a file in its place goes, as in git, which
/// keeps it when the index has the submodule of the target already or the target has none. It
/// also stays outside of the sparse patterns (measured, git 2.43.0 and 2.56.1). Whether the place
/// is free, or a directory, now.
pub(crate) fn clear_moved(
    repo: &Repository,
    work: &Path,
    path: &str,
    to: &Oid,
    index: &Index,
) -> std::io::Result<bool> {
    let place = work.join(path);
    let at = index.entries.partition_point(|e| *e.path < *path);
    let entry = index.entries.get(at).filter(|e| e.path == path);
    if entry.is_some_and(|e| e.mode == 0o160000 && e.oid != *to)
        && fs::symlink_metadata(&place).is_ok_and(|m| m.is_file())
        && crate::cmd::submodule_state::in_directories(work, path)
    {
        let outside = crate::cmd::marked::names_outside(repo, work, std::iter::once(path));
        if !outside.is_empty() {
            return Ok(false);
        }
        fs::remove_file(&place)?;
    }
    Ok(true)
}

/// Move the index entries of submodules, and make the directory of one that comes.
fn move_gitlinks(
    repo: &Repository,
    work: &Path,
    gitlinks: &[(String, Option<TreeFile>)],
    index: &mut Index,
    inserts: &mut Vec<IndexEntry>,
) -> CliResult<()> {
    for (p, tv) in gitlinks {
        let Some(f) = tv else { continue };
        clear_moved(repo, work, p, &f.oid, index)?;
        let abs = work.join(p);
        if fs::symlink_metadata(&abs).is_err() {
            ensure_safe_parent_dir(work, p)?;
            fs::create_dir_all(&abs)?;
        }
        let entry = IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o160000,
            uid: 0,
            gid: 0,
            size: 0,
            oid: f.oid,
            flags: (p.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: p.clone(),
        };
        let at = index.entries.partition_point(|e| e.path < *p);
        match index.entries.get_mut(at).filter(|e| e.path == *p) {
            Some(e) => *e = entry,
            None => inserts.push(entry),
        }
    }
    Ok(())
}

/// The refusal of a switch in the words of a merge; the lines with files stay as they are.
pub(crate) fn of_a_merge(e: CliError) -> CliError {
    let CliError::Msg(text) = e else {
        return e;
    };
    let lines = text.lines().map(|line| match line.strip_prefix('\t') {
        Some(_) => line.to_string(),
        None => line
            .replace("by checkout", "by merge")
            .replace("switch branches", "merge"),
    });
    CliError::Msg(lines.collect::<Vec<_>>().join("\n"))
}

/// Refuse a switch, before anything is changed: `edited` files, what is `in_the_way`, or one of
/// the `new` files in the place of the directory that the command was started in.
fn refuse(work: &Path, edited: &[String], in_the_way: &InTheWay, new: &[&str]) -> CliResult<()> {
    let text = if edited.is_empty() {
        crate::cmd::start_directory::merge_refusal(work, new.iter().copied())
    } else {
        None
    };
    match text {
        Some(text) => Err(CliError::Msg(text)),
        None if edited.is_empty() && in_the_way.is_empty() => Ok(()),
        None => Err(CliError::Msg(in_the_way.text(
            edited,
            "checkout",
            "switch branches",
        ))),
    }
}

/// Whether the file at `path` has the content of `want` already.
fn is_as_wanted(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    path: &str,
    want: &TreeFile,
) -> bool {
    let abs = work.join(path);
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return false;
    };
    let oid = if meta.file_type().is_symlink() {
        crate::cmd::shared::read_link_git_bytes(&abs)
            .ok()
            .and_then(|b| {
                let blob = RawObject::new(ObjectKind::Blob, b);
                blob.oid(repo.object_format()).ok()
            })
    } else {
        fs::read(&abs)
            .ok()
            .and_then(|b| eol_cfg.worktree_blob_oid(repo, work, path, None, &b).ok())
    };
    meta.file_type().is_symlink() == (want.mode == 0o120000) && oid == Some(want.oid)
}

/// The index has the target of `entry` already: the file stays as it is, with its edits. In a
/// sparse checkout it need not be there.
fn stays(work: &Path, entry: &IndexEntry) -> bool {
    entry.is_skip_worktree() || fs::symlink_metadata(work.join(&entry.path)).is_ok()
}

/// Switch the index and working tree from `from` (HEAD, `None` = unborn) to `to`.
/// Returns the carried local changes as `X\tpath` lines (git prints them on stdout).
pub(crate) fn two_way_switch<'a>(
    repo: &Repository,
    work: &Path,
    from: Option<&Oid>,
    to: impl Into<Goal<'a>>,
) -> CliResult<Vec<String>> {
    let from_tree = match from {
        Some(o) => Some(tree_oid_of(repo, o)?),
        None => None,
    };
    let goal = to.into();
    let to_tree = tree_oid_of(repo, goal.commit)?;
    let _lock = crate::index_lock::keep(repo)?;
    let records = FileRecords::load(repo)?;
    let mut index = read_index(repo)?;
    if index.entries.iter().any(|e| e.stage() != 0) {
        return Err(CliError::Msg(
            "you need to resolve your current index first".into(),
        ));
    }
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
    let has_intent = index.entries.iter().any(|e| {
        e.flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0)
    });
    let index_matched_from = !has_intent
        && from_tree.is_some()
        && index.cache_tree(repo.oid_kind()).is_some_and(|ct| {
            ct.is_valid() && ct.oid == from_tree && ct.entry_count as usize == index.entries.len()
        });

    // Subtree-pruning diff between H and T: skips every unchanged directory in O(changed).
    let pairs = crate::cmd::diffcore::tree_pairs(
        repo,
        from_tree.as_ref(),
        Some(&to_tree),
        true,
        false,
        &[],
    )?;

    // `only_old`: files of the old commit alone. What stands there, or above, is not tracked.
    let (mut conflicts, mut only_old) = (Vec::new(), Vec::new());
    let mut updates: Vec<(String, Option<TreeFile>)> = Vec::with_capacity(pairs.len());
    let mut gitlinks: Vec<(String, Option<TreeFile>)> = Vec::new();
    let mut replaced: Vec<String> = Vec::new();
    let mut index_matches_to = index_matched_from;
    let leaving = submodules_leaving(&pairs);

    for pair in &pairs {
        let p = pair.path();
        let hv = pair
            .old
            .as_ref()
            .and_then(|s| s.oid.map(|oid| TreeFile { oid, mode: s.mode }));
        let tv = pair
            .new
            .as_ref()
            .and_then(|s| s.oid.map(|oid| TreeFile { oid, mode: s.mode }));
        if hv == tv {
            continue;
        }
        let iv = index
            .entries
            .binary_search_by(|e| e.path.as_bytes().cmp(p.as_bytes()))
            .ok()
            .map(|i| &index.entries[i]);
        let index_matches = |want: Option<TreeFile>| match (iv, want) {
            (None, None) => true,
            (Some(e), Some(f)) => e.oid == f.oid && e.mode == f.mode,
            _ => false,
        };
        // Gitlinks: only the index entry moves. The submodule's own work
        // tree is left to `submodule update`, as in Git, so it is neither
        // read for local changes nor rewritten.
        let other_than_gitlink = |f: Option<TreeFile>| f.is_some_and(|f| f.mode != 0o160000);
        if !other_than_gitlink(hv) && !other_than_gitlink(tv) {
            if index_matches(tv) {
                continue;
            }
            if !index_matches(hv) {
                index_matches_to = false;
                conflicts.push(p.to_owned());
                continue;
            }
            gitlinks.push((p.to_owned(), tv));
            continue;
        }
        // A file takes the place of the submodule, and what is there is no change of the user.
        if hv.is_some_and(|f| f.mode == 0o160000) && index_matches(hv) {
            if crate::cmd::replay_room::non_directory_parent(work, p).is_none() {
                updates.push((p.to_owned(), tv));
                replaced.push(p.to_owned());
                continue;
            }
            index_matches_to = false;
            conflicts.push(p.to_owned());
            continue;
        }
        if !index_matches(hv) {
            if iv.is_none() && tv.is_none() {
                only_old.push(p.to_owned());
                continue;
            }
            if index_matches(tv) && iv.is_some_and(|e| stays(work, e)) {
                continue;
            }
            index_matches_to = false;
            conflicts.push(p.to_owned());
            continue;
        }
        let touched = |e| crate::cmd::marked::is_assumed_and_touched(repo, work, e, records);
        if iv.is_some_and(touched) || goal.is_stopped_by(repo, work, &eol_cfg, records, iv)? {
            index_matches_to = false;
            conflicts.push(p.to_owned());
            continue;
        }
        updates.push((p.to_owned(), tv));
    }

    let staged = |path: &str| {
        let at = |e: &IndexEntry| e.path.as_bytes().cmp(path.as_bytes());
        index.entries.binary_search_by(at).is_ok()
    };
    // Nothing is written outside of the sparse patterns, whatever stands there.
    let mut inserts = enter_outside(repo, work, [&mut updates, &mut gitlinks], &index.entries)?;
    let entered: HashSet<String> = inserts.iter().map(|e| e.path.clone()).collect();
    let gone: std::collections::HashSet<&str> = updates
        .iter()
        .filter(|(_, to)| to.is_none())
        .map(|(p, _)| p.as_str())
        .collect();
    let new = updates.iter().filter_map(|(p, to)| {
        let same = from.is_none() && is_as_wanted(repo, work, &eol_cfg, p, to.as_ref()?);
        (to.is_some() && !same).then_some(p)
    });
    let is_dir = |p: &str| {
        crate::cmd::submodule_state::in_directories(work, p)
            && fs::symlink_metadata(work.join(p)).is_ok_and(|m| m.is_dir())
    };
    let new_links = gitlinks.iter().filter(|(p, to)| to.is_some() && !is_dir(p));
    let new = new.chain(new_links.map(|(p, _)| p)).map(String::as_str);
    let new = new.filter(|p| !staged(p) && !makes_room(work, &leaving, p));
    let mut new: Vec<&str> = new.collect();
    new.sort_unstable();
    let edited = edited_below(repo, work, &index, &new, |path| gone.contains(path))?;
    if !edited.is_empty() {
        conflicts.extend(edited);
        conflicts.sort();
    }
    // As in git, what is staged below a new file goes with the directory, when the work tree
    // still has what was staged.
    let mut in_the_way = InTheWay::of(work, new.iter().copied(), false, |below, path| {
        gone.contains(path)
            || (below.is_some() && staged(path))
            || crate::cmd::merge_engine::is_tracked_by_other_case(work, path, &gone)
    });
    in_the_way.look_for_removed(repo, work, &index, records, &only_old);
    refuse(work, &conflicts, &in_the_way, &new)?;
    index_matches_to &= !leave_to_staged(work, [&mut updates, &mut gitlinks], &index.entries);
    look_above(work, &updates, staged)?;
    let is_made = |p: &str| staged(p) && fs::symlink_metadata(work.join(p)).is_err();
    look_above(work, &gitlinks, is_made)?;
    let mut removals: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut writes: Vec<(String, TreeFile)> = Vec::new();
    remove_submodules(work, &gitlinks, &updates, &mut removals);
    clear_replaced(work, &replaced, &mut inserts)?;
    for (p, tv) in updates {
        match tv {
            None => {
                let abs = work.join(&p);
                let _ = fs::remove_file(&abs);
                removals.insert(p);
                crate::cmd::start_directory::remove_empty_parents(work, &abs);
            }
            // A file becomes a submodule, which is a directory here.
            Some(f) if f.mode == 0o160000 => {
                let _ = fs::remove_file(work.join(&p));
                gitlinks.push((p, tv));
            }
            Some(f) => writes.push((p, f)),
        }
    }

    let mut room = Room::new(work, staged);
    for (p, _) in writes.iter().filter(|(p, _)| !staged(p)) {
        room.make(p, false);
    }
    for (p, _) in gitlinks.iter().filter(|(p, to)| to.is_some() && !staged(p)) {
        room.make(p, true);
        // Only an ignored file is left there.
        if fs::symlink_metadata(work.join(p)).is_ok_and(|m| !m.is_dir()) {
            fs::remove_file(work.join(p))?;
        }
    }

    // Fail closed BEFORE writing if any target path would traverse an existing symlink ancestor.
    for (p, _) in &writes {
        verify_no_symlink_ancestors(work, p)?;
    }

    let sparse = crate::cmd::sparse_checkout::is_sparse(repo);
    for (p, f) in writes {
        let abs = work.join(&p);
        ensure_safe_parent_dir(work, &p)?;
        let blob = repo.store().get_shared(&f.oid)?;
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
            return Err(CliError::Msg(format!("{p}: directory in the way")));
        }
        let _ = fs::remove_file(&abs);
        if f.mode == 0o120000 {
            write_link(repo, &abs, &blob.payload)?;
        } else {
            let out = eol_cfg.normalize_checkout(work, repo.git_dir(), &p, &blob.payload);
            fs::write(&abs, out.as_ref())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if f.mode == 0o100755 { 0o755 } else { 0o644 };
                fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
            }
        }
        let mode = match f.mode {
            0o120000 | 0o100755 | 0o100644 => f.mode,
            _ => file_mode(&fs::symlink_metadata(&abs)?),
        };
        let mut new_entry = entry_of_written(work, &p, f.oid, mode)?;
        if let Ok(pos) = index
            .entries
            .binary_search_by(|e| e.path.as_bytes().cmp(p.as_bytes()))
        {
            // The mark of `update-index --skip-worktree` stays, that of a sparse checkout is set
            // by its patterns.
            if !sparse && index.entries[pos].is_skip_worktree() {
                crate::cmd::sparse_checkout::set_skip_worktree(&mut new_entry, true);
            }
            index.entries[pos] = new_entry;
        } else {
            inserts.push(new_entry);
        }
    }
    move_gitlinks(repo, work, &gitlinks, &mut index, &mut inserts)?;
    if !removals.is_empty() {
        index.entries.retain(|e| !removals.contains(&e.path));
    }
    enter(&mut index.entries, inserts);

    let cwd_is_work = crate::util::cwd().ok().as_deref() == Some(work);
    let (mut carried, write_cache_tree) = if index_matches_to {
        // Index entries are guaranteed to equal `to_tree`. When `-q` is active,
        // carried-change summary lines are suppressed (matches stock git checkout -q).
        let carried = if crate::util::quiet() {
            Vec::new()
        } else {
            carried_worktree_only(repo, work, &eol_cfg, records, cwd_is_work, &index.entries)?
        };
        let ct = crate::write_tree::build_cache_tree_from_tree(repo, &to_tree, String::new())?;
        (carried, Some(ct))
    } else {
        let t = commit_files(repo, goal.commit)?;
        let (carried, has_staged_diff) = carried_changes_full(
            repo,
            work,
            &eol_cfg,
            records,
            cwd_is_work,
            &t,
            &index.entries,
        )?;
        let ct = if !has_staged_diff && !has_intent {
            Some(crate::write_tree::build_cache_tree_from_tree(
                repo,
                &to_tree,
                String::new(),
            )?)
        } else {
            None
        };
        (carried, ct)
    };

    // What stands in the place of a new file outside is not a change of it, as in git.
    let is_entered = |line: &str| line.get(2..).is_some_and(|path| entered.contains(path));
    carried.retain(|line| !is_entered(line));
    let out_index = Index {
        version: index.version,
        entries: index.entries,
        extensions: Vec::new(),
    };
    match write_cache_tree {
        // The same files: the index stays.
        _ if pairs.is_empty() && from.is_some() => {}
        Some(ct) => crate::util::write_index_with_cache_tree(repo, &out_index, &ct)?,
        None => write_index(repo, &out_index)?,
    }
    Ok(carried)
}

/// Put the entries `inserts` into the index. No name can be a file and a directory.
fn enter(entries: &mut Vec<IndexEntry>, inserts: Vec<IndexEntry>) {
    if inserts.is_empty() {
        return;
    }
    fn above(path: &str) -> impl Iterator<Item = &str> {
        path.match_indices('/').map(|(end, _)| &path[..end])
    }
    let new: HashSet<&str> = inserts.iter().map(|e| e.path.as_str()).collect();
    let dirs: HashSet<&str> = new.iter().flat_map(|path| above(path)).collect();
    entries.retain(|e| {
        !dirs.contains(e.path.as_str())
            && !new.contains(e.path.as_str())
            && !above(&e.path).any(|dir| new.contains(dir))
    });
    entries.extend(inserts);
    sort_entries(entries);
}

/// Clear the places of the submodules `paths` for the files that replace them. One among the
/// entries `outside` of the sparse patterns is not written.
fn clear_replaced(work: &Path, paths: &[String], outside: &mut [IndexEntry]) -> CliResult<()> {
    use crate::cmd::submodule_state::{give_place_to_file, leave_place_to_file};
    for path in paths {
        if let Some(e) = outside.iter_mut().find(|e| e.path == *path) {
            let is_left = leave_place_to_file(work, path);
            crate::cmd::sparse_checkout::set_skip_worktree(e, is_left);
        } else {
            give_place_to_file(work, path)?;
        }
    }
    Ok(())
}

/// Take the new files and submodules outside of the sparse patterns out of `changes`, and give
/// their entries. One with entries of the index below it that `changes` do not take away gets
/// none: they stay (measured, git 2.43.0 and 2.56.1; not with `reset --keep`).
fn enter_outside(
    repo: &Repository,
    work: &Path,
    mut changes: [&mut Vec<(String, Option<TreeFile>)>; 2],
    index: &[IndexEntry],
) -> CliResult<Vec<IndexEntry>> {
    if !crate::cmd::sparse_checkout::is_sparse(repo) {
        return Ok(Vec::new());
    }
    // A submodule also takes the place of a file that the index has, and a file that of one.
    let is_new = |path: &str, to: &TreeFile| {
        let at = index.partition_point(|e| e.path.as_str() < path);
        let known = index.get(at).filter(|e| e.path == path);
        known.is_none_or(|e| (to.mode == 0o160000) != (e.mode == 0o160000))
    };
    let all = || changes.iter().flat_map(|list| list.iter());
    let new = all()
        .filter_map(|(p, to)| Some((p, (*to)?)))
        .filter(|(p, to)| is_new(p, to))
        .map(|(p, to)| (p.clone(), to))
        .collect();
    let mut outside = crate::cmd::marked::new_outside(repo, work, std::iter::empty(), &new)?;
    let gone = all().filter(|(_, to)| to.is_none());
    let gone: HashSet<String> = gone.map(|(p, _)| p.clone()).collect();
    for list in &mut changes {
        list.retain(|(p, _)| !outside.contains_key(p));
    }
    outside.retain(|path, _| !has_entries_below(index, path, |p| !gone.contains(p)));
    Ok(outside.into_values().collect())
}

/// Take the new submodules out of `changes`, and the new files where nothing stands, that have
/// staged files below them: these stay, and the new ones get no entry (measured, git 2.43.0 and
/// 2.56.1; not with `reset --keep`). Whether there were any.
fn leave_to_staged(
    work: &Path,
    mut changes: [&mut Vec<(String, Option<TreeFile>)>; 2],
    index: &[IndexEntry],
) -> bool {
    let gone = changes.iter().flat_map(|list| list.iter());
    let gone = gone.filter(|(_, to)| to.is_none());
    let gone: HashSet<String> = gone.map(|(p, _)| p.clone()).collect();
    let mut any = false;
    for list in &mut changes {
        list.retain(|(p, to)| {
            let is_staged_below = to.is_some_and(|f| {
                let is_free = || fs::symlink_metadata(work.join(p)).is_err();
                has_entries_below(index, p, |q| !gone.contains(q))
                    && (f.mode == 0o160000 || is_free())
            });
            any |= is_staged_below;
            !is_staged_below
        });
    }
    any
}

/// Whether the index has an entry below `path` that `stays`.
pub(crate) fn has_entries_below(
    index: &[IndexEntry],
    path: &str,
    stays: impl Fn(&str) -> bool,
) -> bool {
    let dir = format!("{path}/");
    let next = index.partition_point(|e| e.path < dir);
    let mut below = index[next..]
        .iter()
        .take_while(|e| e.path.starts_with(&dir));
    below.any(|e| stays(&e.path))
}

/// Refuse a name that is none in the work tree, and to write below a symbolic link, before
/// anything is changed. A link above a new file gives way or is in the way as an untracked file;
/// one above a known file does not give way.
fn look_above(
    work: &Path,
    updates: &[(String, Option<TreeFile>)],
    known: impl Fn(&str) -> bool,
) -> CliResult<()> {
    for (path, to) in updates {
        if to.is_some() && known(path) {
            verify_no_symlink_ancestors(work, path)?;
        } else {
            refuse_unsafe_name(path, to.is_some())?;
        }
    }
    Ok(())
}

/// Refuse a path with a part that is no name of a file in the work tree.
fn refuse_unsafe_name(rel: &str, is_written: bool) -> CliResult<()> {
    let unsafe_part = |part: &str| {
        matches!(part, "" | "." | "..")
            || ((is_written || cfg!(windows)) && part.contains(['\\', '\0']))
            || part.eq_ignore_ascii_case(".git")
    };
    match rel.split('/').any(unsafe_part) {
        true => Err(CliError::Msg(format!("unsafe worktree path '{rel}'"))),
        false => Ok(()),
    }
}

/// Refuse to write a worktree path whose ancestor directory inside `work` is a symlink.
pub(crate) fn verify_no_symlink_ancestors(work: &Path, rel: &str) -> CliResult<()> {
    refuse_unsafe_name(rel, true)?;
    let mut cur = work.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(part);
        if let Ok(meta) = fs::symlink_metadata(&cur)
            && meta.file_type().is_symlink()
        {
            return Err(CliError::Msg(format!(
                "refusing to traverse symlink directory '{part}' for '{rel}'"
            )));
        }
    }
    Ok(())
}

/// Create parent directories for `rel` inside `work` without traversing symlinks.
pub(crate) fn ensure_safe_parent_dir(work: &Path, rel: &str) -> CliResult<()> {
    verify_no_symlink_ancestors(work, rel)?;
    let mut cur = work.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(CliError::Msg(format!(
                    "refusing to traverse symlink directory '{part}' for '{rel}'"
                )));
            }
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(CliError::Msg(format!(
                    "{rel}: non-directory component '{part}' in the way"
                )));
            }
            Err(_) => {
                fs::create_dir(&cur)?;
            }
        }
    }
    Ok(())
}

/// Working-tree file matches the index entry: by what the index says of it, else by content.
pub(crate) fn worktree_clean(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    records: FileRecords,
    p: &str,
    entry: Option<&IndexEntry>,
) -> CliResult<bool> {
    worktree_clean_at(repo, work, eol_cfg, records, false, p, entry)
}

fn worktree_clean_at(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    records: FileRecords,
    cwd_is_work: bool,
    p: &str,
    entry: Option<&IndexEntry>,
) -> CliResult<bool> {
    let Some(e) = entry else {
        let probe = if cwd_is_work {
            fs::symlink_metadata(Path::new(p))
        } else {
            fs::symlink_metadata(work.join(p))
        };
        return Ok(probe.is_err());
    };
    // A skip-worktree entry has no file by design (sparse checkout): there
    // is no local change to protect.
    let probe_skip = if cwd_is_work {
        fs::symlink_metadata(Path::new(p))
    } else {
        fs::symlink_metadata(work.join(p))
    };
    if e.is_skip_worktree() && probe_skip.is_err() {
        return Ok(true);
    }
    let meta = if cwd_is_work {
        fs::symlink_metadata(Path::new(p))
    } else {
        fs::symlink_metadata(work.join(p))
    };
    let meta = match meta {
        Ok(meta) => meta,
        // Outside a sparse checkout no file is there: no local change to protect.
        Err(err) => return Ok(e.is_skip_worktree() && crate::cmd::marked::is_absent(Err(err))),
    };
    let is_link = meta.file_type().is_symlink();
    if is_link && e.mode != 0o120000 {
        return Ok(false);
    }
    if e.mode == 0o120000 && !is_link && !stands_for_a_link(repo, e, &meta) {
        return Ok(false);
    }
    if !is_link && !meta.is_file() {
        return Ok(false);
    }
    if crate::cmd::merge_helpers::executable_bit_changed(repo, e, &meta) {
        return Ok(false);
    }
    if records.hold(e, &meta) {
        return Ok(true);
    }
    if FileRecords::has_other_size(e, &meta) {
        return Ok(false);
    }
    let abs = if cwd_is_work {
        std::path::PathBuf::from(p)
    } else {
        work.join(p)
    };
    if is_link {
        let bytes = crate::cmd::shared::read_link_git_bytes(&abs)?;
        Ok(RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())? == e.oid)
    } else {
        // A file that cannot be read is not known to be the same.
        let Ok(raw) = fs::read(&abs) else {
            return Ok(false);
        };
        Ok(eol_cfg.worktree_blob_oid(repo, work, p, Some(&e.oid), &raw)? == e.oid)
    }
}

/// Fast parallel check of carried working-tree modifications when index == target tree.
fn carried_worktree_only(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    records: FileRecords,
    cwd_is_work: bool,
    entries: &[IndexEntry],
) -> CliResult<Vec<String>> {
    if entries.len() < 256 {
        let mut out = Vec::new();
        for e in entries {
            if !worktree_clean_at(repo, work, eol_cfg, records, cwd_is_work, &e.path, Some(e))? {
                out.push(format!("M\t{}", e.path));
            }
        }
        return Ok(out);
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let chunk_len = entries.len().div_ceil(workers);
    let mut results: Vec<CliResult<Vec<String>>> = Vec::with_capacity(workers);
    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in entries.chunks(chunk_len) {
            handles.push(s.spawn(move || -> CliResult<Vec<String>> {
                let mut local = Vec::new();
                for e in chunk {
                    if !worktree_clean_at(
                        repo,
                        work,
                        eol_cfg,
                        records,
                        cwd_is_work,
                        &e.path,
                        Some(e),
                    )? {
                        local.push(format!("M\t{}", e.path));
                    }
                }
                Ok(local)
            }));
        }
        for h in handles {
            results.push(h.join().expect("checkout carried worker"));
        }
    });
    let mut out = Vec::new();
    for r in results {
        out.extend(r?);
    }
    Ok(out)
}

fn carried_changes_full(
    repo: &Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    records: FileRecords,
    cwd_is_work: bool,
    t: &HashMap<String, TreeFile>,
    entries: &[IndexEntry],
) -> CliResult<(Vec<String>, bool)> {
    let idx: HashMap<&str, &IndexEntry> = entries.iter().map(|e| (e.path.as_str(), e)).collect();
    let mut keys: BTreeSet<&str> = t.keys().map(String::as_str).collect();
    keys.extend(idx.keys().copied());
    let mut out = Vec::new();
    let mut has_staged_diff = false;
    let mut check_wt: Vec<(&str, &IndexEntry)> = Vec::new();
    for k in keys {
        match (t.get(k), idx.get(k)) {
            (Some(_), None) => {
                has_staged_diff = true;
                out.push(format!("D\t{k}"));
            }
            (None, Some(_)) => {
                has_staged_diff = true;
                out.push(format!("A\t{k}"));
            }
            (Some(f), Some(e)) => {
                if f.oid != e.oid {
                    has_staged_diff = true;
                    out.push(format!("M\t{k}"));
                } else {
                    check_wt.push((k, *e));
                }
            }
            (None, None) => {}
        }
    }
    if check_wt.len() >= 256 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        let chunk_len = check_wt.len().div_ceil(workers);
        let mut results: Vec<CliResult<Vec<String>>> = Vec::with_capacity(workers);
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for chunk in check_wt.chunks(chunk_len) {
                handles.push(s.spawn(move || -> CliResult<Vec<String>> {
                    let mut local = Vec::new();
                    for &(k, e) in chunk {
                        if !worktree_clean_at(
                            repo,
                            work,
                            eol_cfg,
                            records,
                            cwd_is_work,
                            k,
                            Some(e),
                        )? {
                            local.push(format!("M\t{k}"));
                        }
                    }
                    Ok(local)
                }));
            }
            for h in handles {
                results.push(h.join().expect("checkout carried worker"));
            }
        });
        for r in results {
            out.extend(r?);
        }
        out.sort_by(|a, b| a[2..].cmp(&b[2..]));
    } else {
        for (k, e) in check_wt {
            if !worktree_clean_at(repo, work, eol_cfg, records, cwd_is_work, k, Some(e))? {
                out.push(format!("M\t{k}"));
            }
        }
        if has_staged_diff {
            out.sort_by(|a, b| a[2..].cmp(&b[2..]));
        }
    }
    Ok((out, has_staged_diff))
}
