//! Replay helpers shared by `pull --rebase`, `am` and the sequencer refusal
//! checks (the cherry-pick / revert and rebase front ends live in `pick.rs`
//! and `rebase.rs`).
//!
//! Cite: <https://git-scm.com/docs/git-cherry-pick/2.39.0>
//! Cite: <https://git-scm.com/docs/git-rebase/2.39.0>
//! Ranges: `A..B` = first-parent commits reachable from B not from A (oldest first).
//!
//! M19 Cx-1: SEQ-001/002/003 + REF-018 — refuse concurrent sequencer / pseudoref
//! mutation when merge/rebase/cherry-pick state is already present (fail-closed;
//! no invented async multi-sequencer dialect). Catalog:
//! `.spec/sot/multi-agent-git-concurrency-scenarios.sot.md`.

use crate::cmd::shared::{
    committer_signature, flatten_tree, head_blob_map, index_stat_matches, resolve_rev,
};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use crate::write_tree::write_tree_from_index;
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, Signature};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
pub(crate) struct PathDelta {
    pub(crate) path: String,
    /// Blob in the base tree; absent when the path does not exist there.
    pub(crate) base: Option<Oid>,
    /// Blob in the tip tree; absent when the path is deleted.
    pub(crate) tip: Option<Oid>,
}

/// Non-interactive rebase of `HEAD` onto `upstream_rev` (clean apply only).
pub(crate) fn rebase_onto(upstream_rev: &str) -> CliResult<()> {
    let repo = open_repo()?;
    refuse_exclusive_sequencer_state(&repo, SequencerOp::Rebase)?;
    require_branch(&repo)?;
    let head = repo.head_oid()?;
    let upstream = resolve_rev(&repo, upstream_rev)?;
    let _ = read_commit(&repo, &upstream)?;
    if head == upstream {
        println!("Already up to date.");
        return Ok(());
    }
    let commits = replay_list(&repo, head, upstream)?;
    // A path that upstream adds and HEAD does not track must be free, before
    // anything moves: the checkout below would write over an untracked file.
    let head_map = tree_map(&repo, &head)?;
    // Ignored files give way, as in Git.
    let work = work_tree(&repo)?;
    let mut ignore = crate::cmd::ignore::Ignore::new(&work);
    let mut in_place_of_directory: Vec<PathBuf> = Vec::new();
    let mut added: Vec<PathDelta> = crate::cmd::switch_tree::commit_files(&repo, &upstream)?
        .into_iter()
        .filter(|(path, _)| !head_map.contains_key(path))
        .filter(|(path, f)| !checkout_makes_room(&work, &head_map, path, f.mode))
        .filter(|(path, _)| {
            let parent = non_directory_parent(&work, path);
            let ignored = is_ignored_file(&work, &mut ignore, parent.unwrap_or(path));
            if let Some(parent) = parent.filter(|_| ignored) {
                in_place_of_directory.push(work.join(parent));
            }
            !ignored
        })
        .map(|(path, f)| PathDelta {
            path,
            base: None,
            tip: Some(f.oid),
        })
        .collect();
    added.sort_by(|a, b| a.path.cmp(&b.path));
    refuse_untracked_overwrites(&repo, &head_map, &added)?;
    let make_room = || {
        for file in &in_place_of_directory {
            let _ = fs::remove_file(file);
        }
    };
    if commits.is_empty() {
        drop(repo);
        make_room();
        reset_hard(&upstream)?;
        println!("Fast-forward");
        return Ok(());
    }
    let _ = ensure_clean(&repo)?;
    ensure_replay_applies(&repo, upstream, &commits)?;
    if crate::cmd::hooks::run_sync_hook_with_args(&repo, false, "pre-rebase", &[upstream_rev], None)
        .is_err()
    {
        return Err(CliError::fatal("The pre-rebase hook refused to rebase."));
    }
    drop(repo);
    make_room();
    reset_hard(&upstream)?;
    crate::cmd::hooks::run_post_checkout_best_effort(&open_repo()?, &head, &upstream);
    let mut rewritten: Vec<(Oid, Oid)> = Vec::new();
    for oid in &commits {
        cherry_pick_oid(oid, false)?;
        if let Ok(new) = open_repo()?.head_oid() {
            rewritten.push((*oid, new));
        }
    }
    crate::cmd::hooks::run_post_rewrite_best_effort(&open_repo()?, "rebase", &rewritten);
    println!("Successfully rebased.");
    Ok(())
}

pub(crate) fn cherry_pick_oid(oid: &Oid, no_commit: bool) -> CliResult<()> {
    let repo = open_repo()?;
    let head_map = ensure_clean(&repo)?;
    let commit = read_commit(&repo, oid)?;
    if commit.parents.len() > 1 {
        return Err(CliError::NotImplemented(
            "cherry-pick of a merge commit is not claimed".into(),
        ));
    }
    let deltas = deltas_for_commit(&repo, &commit)?;
    let tip_files = crate::cmd::switch_tree::commit_files(&repo, oid)?;
    let base_files = match commit.parents.first() {
        Some(p) => crate::cmd::switch_tree::commit_files(&repo, p)?,
        None => HashMap::new(),
    };
    let mut mode_overrides: HashMap<String, u32> = HashMap::new();
    let mut mode_changed = false;
    for (path, tf) in &tip_files {
        let prev_mode = base_files.get(path).map(|f| f.mode);
        if prev_mode != Some(tf.mode) || deltas.iter().any(|d| &d.path == path) {
            mode_overrides.insert(path.clone(), tf.mode);
            if prev_mode.is_some() && prev_mode != Some(tf.mode) {
                mode_changed = true;
            }
        }
    }
    let mut message = ensure_nl(commit.message.clone());
    if !no_commit {
        crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
            &repo,
            false,
            &mut message,
            "message",
            None,
            &[],
        )?;
    }
    let author = commit.author.clone();
    let committer = committer_signature()?;
    drop(repo);
    apply_checked_opts(
        &head_map,
        &deltas,
        &mode_overrides,
        mode_changed,
        message,
        author,
        committer,
        Some(*oid),
        no_commit,
        None,
    )?;
    if !no_commit {
        crate::cmd::hooks::run_post_commit_hook_best_effort(&open_repo()?, false, &[]);
    }
    Ok(())
}

/// Apply deltas onto `HEAD` and commit them. `before_commit` runs between
/// updating the work tree and writing the commit (`pre-applypatch` of `am`);
/// an error from it leaves the change applied and uncommitted.
pub(crate) fn apply_checked_before_commit(
    head_map: &HashMap<String, Oid>,
    deltas: &[PathDelta],
    message: String,
    author: Signature,
    committer: Signature,
    before_commit: Option<&dyn Fn() -> CliResult<()>>,
) -> CliResult<Oid> {
    let empty_modes = HashMap::new();
    apply_checked_opts(
        head_map,
        deltas,
        &empty_modes,
        false,
        message,
        author,
        committer,
        None,
        false,
        before_commit,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_checked_opts(
    head_map: &HashMap<String, Oid>,
    deltas: &[PathDelta],
    mode_overrides: &HashMap<String, u32>,
    mode_changed: bool,
    message: String,
    author: Signature,
    committer: Signature,
    picked: Option<Oid>,
    no_commit: bool,
    before_commit: Option<&dyn Fn() -> CliResult<()>>,
) -> CliResult<Oid> {
    let mut clean: Vec<&PathDelta> = Vec::new();
    let mut conflicts: Vec<&PathDelta> = Vec::new();
    for delta in deltas {
        let have = head_map.get(&delta.path).copied();
        if have == delta.base {
            clean.push(delta);
        } else {
            conflicts.push(delta);
        }
    }
    if !conflicts.is_empty() {
        let Some(picked_oid) = picked else {
            return Err(CliError::Msg(format!(
                "conflict on '{}': clean path apply refused",
                conflicts[0].path
            )));
        };
        write_cherry_pick_conflict(
            head_map,
            &clean,
            &conflicts,
            mode_overrides,
            &picked_oid,
            &message,
        )?;
        return Err(CliError::Msg(format!(
            "cherry-pick: conflicts on {}; fix conflicts then `arks cherry-pick --continue` or `--abort`",
            conflicts
                .iter()
                .map(|d| d.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let repo = open_repo()?;
    refuse_untracked_overwrites(&repo, head_map, deltas)?;
    drop(repo);
    let result = apply_deltas(head_map, deltas);
    if &result == head_map && !mode_changed {
        return Err(CliError::Msg("nothing to commit (tree unchanged)".into()));
    }
    if no_commit {
        materialize_tree_only_with_modes(&result, mode_overrides)?;
        return Ok(picked.unwrap_or_else(|| {
            result.values().next().copied().unwrap_or_else(|| {
                Oid::from_hex("0000000000000000000000000000000000000000").unwrap()
            })
        }));
    }
    if let Some(step) = before_commit {
        materialize_tree_only_with_modes(&result, mode_overrides)?;
        step()?;
    }
    commit_tree_with_modes(&result, mode_overrides, message, author, committer)
}

fn write_cherry_pick_conflict(
    head_map: &HashMap<String, Oid>,
    clean: &[&PathDelta],
    conflicts: &[&PathDelta],
    mode_overrides: &HashMap<String, u32>,
    picked: &Oid,
    message: &str,
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let work = work_tree(&repo)?;
    let prior_modes: HashMap<String, u32> = read_index(&repo)
        .map(|idx| {
            idx.entries
                .into_iter()
                .filter(|e| e.stage() == 0)
                .map(|e| (e.path, e.mode))
                .collect()
        })
        .unwrap_or_default();
    // Preserve ORIG_HEAD / sequencer head once.
    if let Ok(head) = repo.head_oid() {
        let _ = fs::write(
            repo.git_dir().join("ORIG_HEAD"),
            format!("{}\n", head.to_hex()),
        );
        let seq = sequencer_dir(&repo);
        fs::create_dir_all(&seq)?;
        if !seq.join("head").is_file() {
            fs::write(seq.join("head"), format!("{}\n", head.to_hex()))?;
        }
        fs::write(seq.join("message"), message)?;
    }
    fs::write(
        repo.git_dir().join("CHERRY_PICK_HEAD"),
        format!("{}\n", picked.to_hex()),
    )?;

    let mut result = head_map.clone();
    for d in clean {
        match d.tip {
            Some(oid) => {
                result.insert(d.path.clone(), oid);
            }
            None => {
                result.remove(&d.path);
            }
        }
    }

    let mut entries: Vec<IndexEntry> = Vec::new();
    // Stage-0 for non-conflict paths (post-apply result ∪ unchanged).
    let conflict_paths: HashSet<&str> = conflicts.iter().map(|d| d.path.as_str()).collect();
    for (path, oid) in &result {
        if conflict_paths.contains(path.as_str()) {
            continue;
        }
        let mode = mode_overrides
            .get(path)
            .copied()
            .or_else(|| prior_modes.get(path).copied())
            .unwrap_or(0o100644);
        let blob = repo.get_object(oid)?;
        entries.push(IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size: u32::try_from(blob.payload.len()).unwrap_or(u32::MAX),
            oid: *oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.clone(),
        });
        let abs = work.join(path);
        crate::cmd::switch_tree::ensure_safe_parent_dir(&work, path)?;
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = fs::remove_file(&abs);
        }
        if mode == 0o120000 {
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let target = std::ffi::OsStr::from_bytes(&blob.payload);
                std::os::unix::fs::symlink(target, &abs)?;
            }
            #[cfg(not(unix))]
            fs::write(&abs, &blob.payload)?;
        } else {
            fs::write(&abs, &blob.payload)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
                fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
            }
        }
    }
    for d in conflicts {
        // Stage 1 = base (expected), 2 = ours (HEAD), 3 = theirs (tip).
        if let Some(base) = d.base {
            entries.push(stage_entry(&d.path, base, 1));
        }
        if let Some(ours) = head_map.get(&d.path).copied() {
            entries.push(stage_entry(&d.path, ours, 2));
        }
        if let Some(theirs) = d.tip {
            entries.push(stage_entry(&d.path, theirs, 3));
        }
        write_conflict_markers(&repo, &work, &d.path, head_map.get(&d.path).copied(), d.tip)?;
    }
    sort_entries(&mut entries);
    write_index(
        &repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )?;
    let _ = &mut repo;
    Ok(())
}

fn stage_entry(path: &str, oid: Oid, stage: u16) -> IndexEntry {
    let flags = ((stage & 3) << 12) | ((path.len().min(0x0fff)) as u16);
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: 0o100644,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags,
        flags_extended: None,
        path: path.to_owned(),
    }
}

fn write_conflict_markers(
    repo: &Repository,
    work: &Path,
    path: &str,
    ours: Option<Oid>,
    theirs: Option<Oid>,
) -> CliResult<()> {
    let mut body = String::new();
    body.push_str("<<<<<<< ours\n");
    if let Some(oid) = ours {
        let obj = repo.get_object(&oid)?;
        body.push_str(&String::from_utf8_lossy(&obj.payload));
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    body.push_str("=======\n");
    if let Some(oid) = theirs {
        let obj = repo.get_object(&oid)?;
        body.push_str(&String::from_utf8_lossy(&obj.payload));
        if !body.ends_with('\n') {
            body.push('\n');
        }
    }
    body.push_str(">>>>>>> theirs\n");
    crate::cmd::switch_tree::ensure_safe_parent_dir(work, path)?;
    let abs = work.join(path);
    if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
        let _ = fs::remove_file(&abs);
    }
    fs::write(abs, body)?;
    Ok(())
}

fn materialize_tree_only_with_modes(
    files: &HashMap<String, Oid>,
    mode_overrides: &HashMap<String, u32>,
) -> CliResult<()> {
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let prior = read_index(&repo).unwrap_or(Index {
        version: 2,
        entries: Vec::new(),
        extensions: Vec::new(),
    });
    let mut prior_map: HashMap<String, IndexEntry> = HashMap::new();
    for e in prior.entries.into_iter().filter(|e| e.stage() == 0) {
        prior_map.insert(e.path.clone(), e);
    }
    let mut paths: Vec<&String> = files.keys().collect();
    paths.sort();
    let kept: HashSet<&String> = paths.iter().copied().collect();
    // Remove deleted entries BEFORE writing so replaced symlinks are unlinked first.
    for path in prior_map.keys() {
        if kept.contains(path) {
            continue;
        }
        let p = work.join(path);
        if fs::symlink_metadata(&p)
            .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
        {
            let _ = fs::remove_file(&p);
        }
    }
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let oid = files[path];
        let mode = mode_overrides
            .get(path)
            .copied()
            .or_else(|| prior_map.get(path).map(|e| e.mode))
            .unwrap_or(0o100644);
        let abs = work.join(path);
        if let Some(prev) = prior_map.get(path)
            && prev.oid == oid
            && prev.mode == mode
            && fs::symlink_metadata(&abs).is_ok_and(|m| {
                if mode == 0o120000 {
                    m.file_type().is_symlink() || !cfg!(unix)
                } else {
                    m.is_file()
                }
            })
        {
            let mut e = prev.clone();
            e.path = path.clone();
            entries.push(e);
            continue;
        }
        let blob = repo.get_object(&oid)?;
        if blob.kind != ObjectKind::Blob {
            return Err(CliError::Msg(format!("path '{path}' is not a blob")));
        }
        crate::cmd::switch_tree::ensure_safe_parent_dir(&work, path)?;
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
            return Err(CliError::Msg(format!("{path}: directory in the way")));
        }
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = fs::remove_file(&abs);
        }
        if mode == 0o120000 {
            let _ = fs::remove_file(&abs);
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let target = std::ffi::OsStr::from_bytes(&blob.payload);
                std::os::unix::fs::symlink(target, &abs)?;
            }
            #[cfg(not(unix))]
            fs::write(&abs, &blob.payload)?;
        } else {
            fs::write(&abs, &blob.payload)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
                fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
            }
        }
        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec, mut size) =
            stamp_path(&abs, blob.payload.len());
        if mode == 0o120000 {
            size = u32::try_from(blob.payload.len()).unwrap_or(u32::MAX);
        }
        entries.push(IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.clone(),
        });
    }
    write_index(
        &repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )?;
    Ok(())
}

fn stamp_path(path: &Path, len: usize) -> (u32, u32, u32, u32, u32) {
    let size = u32::try_from(len).unwrap_or(u32::MAX);
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) =
                crate::cmd::shared::file_times(&meta);
            let size = meta.len().min(u32::MAX as u64) as u32;
            (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec, size)
        }
        Err(_) => (0, 0, 0, 0, size),
    }
}

fn sequencer_dir(repo: &Repository) -> PathBuf {
    repo.git_dir().join("sequencer")
}

#[derive(Clone, Copy)]
pub(crate) enum SequencerOp {
    Rebase,
    CherryPick,
}

/// Fail-closed when another sequencer / pseudoref critical section is live.
/// Cite: gitrepository-layout (MERGE_HEAD, CHERRY_PICK_HEAD, rebase-merge).
/// Catalog: SEQ-001, SEQ-002, SEQ-003, REF-018 (M19 Cx-1); SEQ-006 (Cx-2 interactive todo).
pub(crate) fn refuse_exclusive_sequencer_state(
    repo: &Repository,
    op: SequencerOp,
) -> CliResult<()> {
    // SEQ-004 (M20 Cx-6): rerere shared rr-cache writes under lock.
    let rr_lock = repo.common_dir().join("rr-cache.lock");
    if rr_lock.is_file() {
        return Err(CliError::Msg(format!(
            "{} (SEQ-004 — concurrent rerere rr-cache writes refuse; serialize conflict resolution)",
            rr_lock.display()
        )));
    }
    let git = repo.git_dir();
    let merge = git.join("MERGE_HEAD").is_file();
    let cherry =
        git.join("CHERRY_PICK_HEAD").is_file() || sequencer_dir(repo).join("todo").is_file();
    let rebase = git.join("rebase-merge").is_dir() || git.join("rebase-apply").is_dir();
    let interactive_todo = git.join("rebase-merge").join("git-rebase-todo").is_file()
        || git.join("rebase-merge").join("interactive").is_file();

    if merge {
        return Err(CliError::Msg(
            "merge in progress (MERGE_HEAD); refuse concurrent sequencer (SEQ-002 / REF-018)"
                .into(),
        ));
    }
    match op {
        SequencerOp::Rebase if rebase => {
            let cite = if interactive_todo {
                "SEQ-001 / SEQ-006"
            } else {
                "SEQ-001"
            };
            Err(CliError::Msg(format!(
                "rebase in progress (rebase-merge/rebase-apply); refuse concurrent rebase ({cite})"
            )))
        }
        SequencerOp::Rebase if cherry => {
            Err(CliError::Msg(
                "cherry-pick in progress; refuse concurrent rebase (SEQ-003 / REF-018)".into(),
            ))
        }
        SequencerOp::CherryPick if cherry => {
            Err(CliError::Msg(
                "cherry-pick in progress (CHERRY_PICK_HEAD/sequencer); refuse concurrent cherry-pick (SEQ-003)"
                    .into(),
            ))
        }
        SequencerOp::CherryPick if rebase => {
            Err(CliError::Msg(
                "rebase in progress; refuse concurrent cherry-pick (SEQ-001 / REF-018)".into(),
            ))
        }
        _ => Ok(()),
    }
}

pub(crate) fn ensure_applicable(
    head: &HashMap<String, Oid>,
    deltas: &[PathDelta],
) -> CliResult<()> {
    for delta in deltas {
        let have = head.get(&delta.path).copied();
        if have != delta.base {
            return Err(CliError::Msg(format!(
                "conflict on '{}': clean path apply refused",
                delta.path
            )));
        }
    }
    Ok(())
}

pub(crate) fn apply_deltas(
    head: &HashMap<String, Oid>,
    deltas: &[PathDelta],
) -> HashMap<String, Oid> {
    let mut out = head.clone();
    for delta in deltas {
        match delta.tip {
            Some(oid) => {
                out.insert(delta.path.clone(), oid);
            }
            None => {
                out.remove(&delta.path);
            }
        }
    }
    out
}

/// The first parent of `rel` in the work tree that is not a directory.
fn non_directory_parent<'a>(work: &Path, rel: &'a str) -> Option<&'a str> {
    for (i, _) in rel.match_indices('/') {
        match fs::symlink_metadata(work.join(&rel[..i])) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Some(&rel[..i]),
            Err(_) => return None,
        }
    }
    None
}

/// What lies at `path`, which `head` does not track, is no untracked file: a
/// directory for a submodule, or something that `head` tracks and that the
/// checkout of a tree without it removes first.
fn checkout_makes_room(work: &Path, head: &HashMap<String, Oid>, path: &str, mode: u32) -> bool {
    if let Some(parent) = non_directory_parent(work, path) {
        return head.contains_key(parent);
    }
    let Ok(meta) = fs::symlink_metadata(work.join(path)) else {
        return false;
    };
    if mode == 0o160000 && meta.is_dir() {
        return true;
    }
    // The same file under another case, on a file system that ignores case.
    on_disk_path(work, path).is_some_and(|p| p != path && head.contains_key(&p))
}

/// A file or link at `rel` that the exclude rules name.
fn is_ignored_file(work: &Path, ignore: &mut crate::cmd::ignore::Ignore, rel: &str) -> bool {
    fs::symlink_metadata(work.join(rel)).is_ok_and(|m| !m.is_dir())
        && ignore
            .matching_with_parents(rel, false)
            .is_some_and(|m| m.excluded)
}

/// `rel` as its directories list it; `None` when a part is not listed.
fn on_disk_path(work: &Path, rel: &str) -> Option<String> {
    let mut dir = work.to_path_buf();
    let mut out: Vec<String> = Vec::new();
    for part in rel.split('/') {
        let names: Vec<String> = fs::read_dir(&dir)
            .ok()?
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let name = names.iter().find(|n| *n == part).or_else(|| {
            let lower = part.to_lowercase();
            names.iter().find(|n| n.to_lowercase() == lower)
        })?;
        dir.push(name);
        out.push(name.clone());
    }
    Some(out.join("/"))
}

pub(crate) fn refuse_untracked_overwrites(
    repo: &Repository,
    head: &HashMap<String, Oid>,
    deltas: &[PathDelta],
) -> CliResult<()> {
    let work = work_tree(repo)?;
    // A path the index already tracks is not untracked: `am --continue`
    // commits a patch whose new files were staged while it was stopped.
    let staged: std::collections::HashSet<String> = read_index(repo)
        .map(|i| i.entries.into_iter().map(|e| e.path).collect())
        .unwrap_or_default();
    for delta in deltas {
        if delta.tip.is_none() || head.contains_key(&delta.path) || staged.contains(&delta.path) {
            continue;
        }
        if let Some(parent) = non_directory_parent(&work, &delta.path)
            && !head.contains_key(parent)
            && !staged.contains(parent)
        {
            return Err(CliError::Msg(format!(
                "untracked path '{parent}' would be overwritten"
            )));
        }
        let path = work.join(&delta.path);
        if fs::symlink_metadata(&path).is_ok() {
            return Err(CliError::Msg(format!(
                "untracked path '{}' would be overwritten",
                delta.path
            )));
        }
    }
    Ok(())
}

pub(crate) fn commit_tree(
    files: &HashMap<String, Oid>,
    message: String,
    author: Signature,
    committer: Signature,
) -> CliResult<Oid> {
    let empty_modes = HashMap::new();
    commit_tree_with_modes(files, &empty_modes, message, author, committer)
}

fn commit_tree_with_modes(
    files: &HashMap<String, Oid>,
    mode_overrides: &HashMap<String, u32>,
    message: String,
    author: Signature,
    committer: Signature,
) -> CliResult<Oid> {
    let mut repo = open_repo()?;
    let parent = repo.head_oid().ok();
    let entries = index_entries_with_modes(&repo, files, mode_overrides)?;
    let format = repo.object_format();
    let tree = write_tree_from_index(repo.store_mut(), &entries, format)?;
    let message = ensure_nl(message);
    let subject = message.lines().next().unwrap_or("").to_owned();
    let commit = Commit {
        tree,
        parents: parent.iter().copied().collect(),
        author,
        committer,
        gpgsig: None,
        message,
    };
    let obj = RawObject::new(ObjectKind::Commit, commit.encode()?);
    let format = repo.object_format();
    let oid = repo.store_mut().put(format, &obj)?;
    // M16 Sy-5: allow detached HEAD updates (same as git cherry-pick / commit).
    match repo.head_target()? {
        RefTarget::Symbolic(branch) => {
            repo.refs_mut().update(&branch, &oid, parent.as_ref())?;
            let _ = crate::reflog::append_head_and_branch(
                &repo,
                &branch,
                parent.as_ref(),
                &oid,
                &format!("commit: {subject}"),
            );
        }
        RefTarget::Direct(_) => {
            repo.refs_mut().update("HEAD", &oid, parent.as_ref())?;
            let _ = crate::reflog::append_reflog(
                &repo,
                "HEAD",
                parent.as_ref(),
                &oid,
                &format!("commit: {subject}"),
            );
        }
    }
    // Incremental worktree/index update from the flat result map — avoids a full
    // tree walk on every cherry-pick/rebase step (M17 Pf3-2).
    drop(repo);
    materialize_tree_only_with_modes(files, mode_overrides)?;
    let repo = open_repo()?;
    // git sequencer commit summary (`[branch abbrev] subject`, Author/Date, stat).
    if !crate::util::quiet() {
        crate::cmd::core::print_commit_summary(&repo, &oid)?;
    }
    Ok(oid)
}

fn index_entries_with_modes(
    repo: &Repository,
    files: &HashMap<String, Oid>,
    mode_overrides: &HashMap<String, u32>,
) -> CliResult<Vec<IndexEntry>> {
    // Pf4-2: tree write only needs path+oid+mode; size is stamped in materialize_tree_only.
    // Preserving existing modes from the index avoids zero-object-IO regressions while keeping
    // tracked 120000 symlinks and 100755 executables intact across am/cherry-pick/rebase.
    let prior_modes: HashMap<String, u32> = read_index(repo)
        .map(|idx| {
            idx.entries
                .into_iter()
                .filter(|e| e.stage() == 0)
                .map(|e| (e.path, e.mode))
                .collect()
        })
        .unwrap_or_default();
    let mut paths: Vec<&String> = files.keys().collect();
    paths.sort();
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let oid = files[path];
        let mode = mode_overrides
            .get(path)
            .copied()
            .or_else(|| prior_modes.get(path).copied())
            .unwrap_or(0o100644);
        entries.push(IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.clone(),
        });
    }
    Ok(entries)
}

pub(crate) fn ensure_clean(repo: &Repository) -> CliResult<HashMap<String, Oid>> {
    let head_map = if repo.head_oid().is_ok() {
        head_blob_map(repo)?
    } else {
        HashMap::new()
    };
    let index = read_index(repo)?;
    let mut index_map = HashMap::new();
    for entry in index.entries.iter().filter(|e| e.stage() == 0) {
        if index_map.insert(entry.path.clone(), entry.oid).is_some() {
            return Err(CliError::Msg(format!(
                "duplicate index path '{}'",
                entry.path
            )));
        }
    }
    // Allow conflicted index only when CHERRY_PICK_HEAD is absent (normal clean check).
    if index.entries.iter().any(|e| e.stage() != 0) {
        return Err(CliError::Msg(
            "index has unmerged entries; clean apply refused".into(),
        ));
    }
    if index_map != head_map {
        return Err(CliError::Msg(
            "index does not match HEAD; clean apply refused".into(),
        ));
    }
    if repo.head_oid().is_ok() {
        let work = work_tree(repo)?;
        let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
        let by_path: HashMap<&str, &IndexEntry> = index
            .entries
            .iter()
            .filter(|e| e.stage() == 0)
            .map(|e| (e.path.as_str(), e))
            .collect();
        for (path, oid) in &head_map {
            let abs = work.join(path);
            let meta = fs::symlink_metadata(&abs)
                .map_err(|_| CliError::Msg(format!("worktree missing tracked path '{path}'")))?;
            let is_link = meta.file_type().is_symlink();
            if let Some(entry) = by_path.get(path.as_str()) {
                if is_link && entry.mode != 0o120000 {
                    return Err(CliError::Msg(format!(
                        "worktree path '{path}' is dirty; clean apply refused"
                    )));
                }
                if cfg!(unix) && entry.mode == 0o120000 && !is_link {
                    return Err(CliError::Msg(format!(
                        "worktree path '{path}' is dirty; clean apply refused"
                    )));
                }
                if entry.oid == *oid && index_stat_matches(entry, &meta) {
                    continue;
                }
            }
            let blob = repo.get_object(oid)?;
            let bytes = if is_link {
                crate::cmd::shared::read_link_git_bytes(&abs)?
            } else {
                fs::read(&abs)
                    .map_err(|_| CliError::Msg(format!("worktree missing tracked path '{path}'")))?
            };
            // Compare in the canonical (check-in) form, so a file checked
            // out with CRLF under `core.autocrlf` is not taken for a change.
            let canonical = if is_link {
                std::borrow::Cow::Borrowed(bytes.as_slice())
            } else {
                eol_cfg.normalize_checkin_for_entry(repo, &work, path, Some(oid), &bytes)
            };
            if canonical.as_ref() != blob.payload.as_slice() {
                return Err(CliError::Msg(format!(
                    "worktree path '{path}' is dirty; clean apply refused"
                )));
            }
        }
    }
    Ok(head_map)
}

pub(crate) fn require_branch(repo: &Repository) -> CliResult<String> {
    match repo.head_target()? {
        RefTarget::Symbolic(name) => Ok(name),
        RefTarget::Direct(_) => Err(CliError::NotImplemented(
            "history edit on detached HEAD is not claimed".into(),
        )),
    }
}

pub(crate) fn reset_hard(oid: &Oid) -> CliResult<()> {
    let mut repo = open_repo()?;
    let target_ref = match repo.head_target()? {
        RefTarget::Symbolic(name) => name,
        RefTarget::Direct(_) => "HEAD".to_string(),
    };
    let old = repo.head_oid().ok();
    repo.refs_mut().update(&target_ref, oid, old.as_ref())?;
    let work = work_tree(&repo)?;
    arks_remote::checkout_commit(&repo, &work, oid)?;
    Ok(())
}

pub(crate) fn read_commit(repo: &Repository, oid: &Oid) -> CliResult<Commit> {
    let obj = repo.get_object(oid)?;
    if obj.kind != ObjectKind::Commit {
        return Err(CliError::Msg(format!("{} is not a commit", oid.to_hex())));
    }
    Ok(Commit::decode(&obj.payload)?)
}

pub(crate) fn resolve_commit(repo: &Repository, rev: &str) -> CliResult<Oid> {
    let oid = resolve_rev(repo, rev)?;
    let _ = read_commit(repo, &oid)?;
    Ok(oid)
}

pub(crate) fn changed_paths(
    base: &HashMap<String, Oid>,
    tip: &HashMap<String, Oid>,
) -> Vec<PathDelta> {
    let mut names: Vec<String> = base.keys().cloned().collect();
    for key in tip.keys() {
        if !base.contains_key(key) {
            names.push(key.clone());
        }
    }
    names.sort();
    let mut out = Vec::new();
    for name in names {
        let base_oid = base.get(&name).copied();
        let tip_oid = tip.get(&name).copied();
        if base_oid != tip_oid {
            out.push(PathDelta {
                path: name,
                base: base_oid,
                tip: tip_oid,
            });
        }
    }
    out
}

pub(crate) fn deltas_for_commit(repo: &Repository, commit: &Commit) -> CliResult<Vec<PathDelta>> {
    let mut tip = HashMap::new();
    flatten_tree(repo, &commit.tree, "", &mut tip)?;
    let base = match commit.parents.first() {
        Some(parent) => tree_map(repo, parent)?,
        None => HashMap::new(),
    };
    Ok(changed_paths(&base, &tip))
}

/// First-parent commits reachable from `head` and not from `upstream`, oldest first.
pub(crate) fn replay_list(repo: &Repository, head: Oid, upstream: Oid) -> CliResult<Vec<Oid>> {
    let stop = first_parent_set(repo, upstream)?;
    let mut newest = Vec::new();
    let mut oid = head;
    loop {
        if stop.contains(&oid) {
            break;
        }
        let commit = read_commit(repo, &oid)?;
        if commit.parents.len() > 1 {
            return Err(CliError::NotImplemented(
                "rebase of merge commits is not claimed".into(),
            ));
        }
        newest.push(oid);
        match commit.parents.first() {
            Some(parent) => oid = *parent,
            None => break,
        }
    }
    newest.reverse();
    Ok(newest)
}

pub(crate) fn ensure_replay_applies(
    repo: &Repository,
    upstream: Oid,
    commits: &[Oid],
) -> CliResult<()> {
    let mut head_map = tree_map(repo, &upstream)?;
    for oid in commits {
        let commit = read_commit(repo, oid)?;
        if commit.parents.len() > 1 {
            return Err(CliError::NotImplemented(
                "rebase of merge commits is not claimed".into(),
            ));
        }
        let deltas = deltas_for_commit(repo, &commit)?;
        ensure_applicable(&head_map, &deltas)?;
        head_map = apply_deltas(&head_map, &deltas);
    }
    Ok(())
}

pub(crate) fn put_blob(repo: &mut Repository, bytes: &[u8]) -> CliResult<Oid> {
    let obj = RawObject::new(ObjectKind::Blob, bytes.to_vec());
    let format = repo.object_format();
    Ok(repo.store_mut().put(format, &obj)?)
}

pub(crate) fn ensure_nl(mut message: String) -> String {
    if !message.ends_with('\n') {
        message.push('\n');
    }
    message
}

pub(crate) fn tree_map(repo: &Repository, commit_oid: &Oid) -> CliResult<HashMap<String, Oid>> {
    Ok(arks_repo::commit_tree_map(repo, commit_oid)?)
}

pub(crate) fn first_parent_set(repo: &Repository, tip: Oid) -> CliResult<HashSet<Oid>> {
    Ok(arks_repo::first_parent_set(repo, tip)?)
}
