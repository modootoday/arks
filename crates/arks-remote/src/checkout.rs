//! Baseline worktree + index checkout from a commit tree (shared by clone and Wave Pa).
//!
//! Claimed subset: blob/tree materialization; symlink as file bytes with symlink mode;
//! gitlinks refused. Primary: git-checkout(1) path restoration / switch tree write.
//!
//! M17 Pf3-2: skip rewriting worktree blobs whose index OID already matches (same
//! class of up-to-date short-circuit stock Git uses on switch/checkout).
//! Pf4-3: collect blob write jobs then parallel get+write (Mutex store).
//! Pf5: pack-cache `get_shared` (Arc) + cheap fresh-write stamps; 1-CPU-safe workers.

use crate::error::RemoteError;
use crate::smudge_rules::{attribute_filter_name, without_smudge_command};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

mod room;

/// Write `commit`'s tree into `work` and replace the index to match.
pub fn checkout_commit(repo: &Repository, work: &Path, commit: &Oid) -> Result<(), RemoteError> {
    checkout_commit_except(repo, work, commit, &HashMap::new())
}

/// The same, but the files of `leave` are not looked at and not written, and their entries go
/// into the index as they are.
pub fn checkout_commit_except(
    repo: &Repository,
    work: &Path,
    commit: &Oid,
    leave: &HashMap<String, IndexEntry>,
) -> Result<(), RemoteError> {
    let obj = repo
        .store()
        .get_shared(commit)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if obj.kind != ObjectKind::Commit {
        return Err(RemoteError::Protocol(format!(
            "object {} is not a commit",
            commit.to_hex()
        )));
    }
    let parsed = Commit::decode(&obj.payload).map_err(|e| RemoteError::Msg(e.to_string()))?;
    checkout_tree_except(repo, work, &parsed.tree, leave)
}

/// Collect missing object OIDs needed to materialize `commit`'s HEAD tree.
///
/// Historical name retained; for `tree:0` this may include nested trees.
/// Prefer [`missing_checkout_oids`] at new call sites.
pub fn missing_blob_oids(repo: &Repository, commit: &Oid) -> Result<Vec<Oid>, RemoteError> {
    missing_checkout_oids(repo, commit)
}

/// Collect missing tree + blob OIDs needed to materialize `commit`'s HEAD tree.
///
/// Used by partial-clone checkout backfill for `blob:none` and `tree:0`.
/// When a nested tree is absent, its OID is listed and recursion stops there
/// until a later demand-fetch round.
pub fn missing_checkout_oids(repo: &Repository, commit: &Oid) -> Result<Vec<Oid>, RemoteError> {
    let obj = repo
        .store()
        .get_shared(commit)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if obj.kind != ObjectKind::Commit {
        return Err(RemoteError::Protocol(format!(
            "object {} is not a commit",
            commit.to_hex()
        )));
    }
    let parsed = Commit::decode(&obj.payload).map_err(|e| RemoteError::Msg(e.to_string()))?;
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    collect_missing_checkout_oids(repo, &parsed.tree, &mut missing, &mut seen)?;
    Ok(missing)
}

fn collect_missing_checkout_oids(
    repo: &Repository,
    tree_oid: &Oid,
    missing: &mut Vec<Oid>,
    seen: &mut HashSet<Oid>,
) -> Result<(), RemoteError> {
    if !seen.insert(*tree_oid) {
        return Ok(());
    }
    let present = repo
        .store()
        .exists(tree_oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if !present {
        missing.push(*tree_oid);
        return Ok(());
    }
    let obj = repo
        .store()
        .get_shared(tree_oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if obj.kind != ObjectKind::Tree {
        return Err(RemoteError::Protocol(format!(
            "object {} is not a tree",
            tree_oid.to_hex()
        )));
    }
    let tree =
        Tree::decode(&obj.payload, OidKind::Sha1).map_err(|e| RemoteError::Msg(e.to_string()))?;
    for entry in tree.entries {
        match entry.mode {
            TreeMode::Tree => collect_missing_checkout_oids(repo, &entry.oid, missing, seen)?,
            TreeMode::File | TreeMode::Executable | TreeMode::Symlink => {
                if !seen.insert(entry.oid) {
                    continue;
                }
                let blob_present = repo
                    .store()
                    .exists(&entry.oid)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
                if !blob_present {
                    missing.push(entry.oid);
                }
            }
            TreeMode::Gitlink => {}
        }
    }
    Ok(())
}

/// The text of `.gitattributes` at the top of `tree`, when it has one.
fn root_gitattributes(repo: &Repository, tree: &Oid) -> Option<String> {
    let obj = repo.get_object(tree).ok()?;
    let kind = match tree.to_hex().len() {
        64 => OidKind::Sha256,
        _ => OidKind::Sha1,
    };
    let tree = Tree::decode(&obj.payload, kind).ok()?;
    let entry = tree.entries.iter().find(|e| {
        e.name == ".gitattributes" && matches!(e.mode, TreeMode::File | TreeMode::Executable)
    })?;
    let blob = repo.get_object(&entry.oid).ok()?;
    String::from_utf8(blob.payload.clone()).ok()
}

/// Write a tree into `work` and replace the index to match.
pub fn checkout_tree(repo: &Repository, work: &Path, tree: &Oid) -> Result<(), RemoteError> {
    checkout_tree_except(repo, work, tree, &HashMap::new())
}

fn checkout_tree_except(
    repo: &Repository,
    work: &Path,
    tree: &Oid,
    leave: &HashMap<String, IndexEntry>,
) -> Result<(), RemoteError> {
    let mut policy = CheckoutPolicy::load(repo, work);
    // The attributes that apply are the ones being checked out: on a clone
    // the work tree has no `.gitattributes` yet, and on a switch it still
    // has the old one (gitattributes(5), checkout direction).
    if let Some(text) = root_gitattributes(repo, tree) {
        policy.replace_root_attributes(&text);
    }
    let prior = load_stage0_index(repo)?;
    let mut jobs = Vec::new();
    let mut kept = HashSet::new();
    let mut symlink_paths_ci = HashSet::new();
    let mut dir_prefixes_ci = HashSet::new();
    let mut gitlink_rels = Vec::new();
    collect_jobs(
        repo,
        work,
        tree,
        "",
        &prior,
        policy.symlinks,
        &mut jobs,
        &mut kept,
        &mut symlink_paths_ci,
        &mut dir_prefixes_ci,
        &mut gitlink_rels,
    )?;
    for job in &mut jobs {
        if let CheckoutJob::Write { rel, .. } = job
            && let Some(entry) = leave.get(rel)
        {
            *job = CheckoutJob::Keep(entry.clone());
        }
    }
    for link_ci in &symlink_paths_ci {
        if dir_prefixes_ci.contains(link_ci) {
            return Err(RemoteError::Protocol(format!(
                "unsafe tree: symlink collides with directory prefix '{link_ci}'"
            )));
        }
    }
    // Drop previously tracked paths that did not reappear (hard-reset style) BEFORE
    // creating new directories so replaced symlinks are unlinked first.
    for path in prior.keys() {
        if kept.contains(path.as_str()) {
            continue;
        }
        let p = join_rel(work, path)?;
        if fs::symlink_metadata(&p)
            .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
        {
            let _ = fs::remove_file(&p);
        }
    }
    let mut made_dirs = HashSet::new();
    for rel in &gitlink_rels {
        ensure_safe_dir(work, rel, true, &mut made_dirs)?;
    }
    for job in &jobs {
        if let CheckoutJob::Write { rel, .. } = job {
            ensure_safe_dir(work, rel, false, &mut made_dirs)?;
        }
    }
    let mut entries = materialize_jobs(repo, work, &policy, jobs)?;
    sort_entries(&mut entries);
    let index = Index {
        version: 2,
        entries,
        extensions: Vec::new(),
    };
    index
        .write_path_checked(&repo.index_path(), repo.oid_kind(), None, &|e| {
            policy.has_filter(work, &e.path)
        })
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    Ok(())
}

fn load_stage0_index(repo: &Repository) -> Result<HashMap<String, IndexEntry>, RemoteError> {
    let path = repo.index_path();
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let index =
        Index::read_path(&path, OidKind::Sha1).map_err(|e| RemoteError::Msg(e.to_string()))?;
    let mut map = HashMap::with_capacity(index.entries.len());
    for e in index.entries.into_iter().filter(|e| e.stage() == 0) {
        map.insert(e.path.clone(), e);
    }
    Ok(map)
}

enum CheckoutJob {
    Keep(IndexEntry),
    Write {
        rel: String,
        path: PathBuf,
        oid: Oid,
        mode: u32,
    },
}

fn record_dir_prefixes(rel: &str, out: &mut HashSet<String>) {
    let mut cur = String::new();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        if !cur.is_empty() {
            cur.push('/');
        }
        cur.push_str(&part.to_ascii_lowercase());
        out.insert(cur.clone());
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_jobs(
    repo: &Repository,
    work: &Path,
    tree_oid: &Oid,
    prefix: &str,
    prior: &HashMap<String, IndexEntry>,
    symlinks_enabled: bool,
    jobs: &mut Vec<CheckoutJob>,
    kept: &mut HashSet<String>,
    symlink_paths_ci: &mut HashSet<String>,
    dir_prefixes_ci: &mut HashSet<String>,
    gitlink_rels: &mut Vec<String>,
) -> Result<(), RemoteError> {
    let obj = repo
        .store()
        .get_shared(tree_oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    if obj.kind != ObjectKind::Tree {
        return Err(RemoteError::Protocol(format!(
            "object {} is not a tree",
            tree_oid.to_hex()
        )));
    }
    let tree =
        Tree::decode(&obj.payload, OidKind::Sha1).map_err(|e| RemoteError::Msg(e.to_string()))?;
    for entry in tree.entries {
        if entry.name.contains('/')
            || entry.name.contains('\\')
            || entry.name.contains('\0')
            || entry.name == "."
            || entry.name == ".."
            || entry.name.eq_ignore_ascii_case(".git")
            || entry.name.is_empty()
        {
            return Err(RemoteError::Protocol(format!(
                "unsafe tree name '{}'",
                entry.name
            )));
        }
        let rel = if prefix.is_empty() {
            entry.name.clone()
        } else {
            let mut rel = String::with_capacity(prefix.len() + 1 + entry.name.len());
            rel.push_str(prefix);
            rel.push('/');
            rel.push_str(&entry.name);
            rel
        };
        match entry.mode {
            TreeMode::Tree => {
                dir_prefixes_ci.insert(rel.to_ascii_lowercase());
                collect_jobs(
                    repo,
                    work,
                    &entry.oid,
                    &rel,
                    prior,
                    symlinks_enabled,
                    jobs,
                    kept,
                    symlink_paths_ci,
                    dir_prefixes_ci,
                    gitlink_rels,
                )?;
            }
            TreeMode::Gitlink => {
                // Superproject checkout stages the gitlink; does not recurse into
                // the submodule (git-checkout without --recurse-submodules).
                let _ = join_rel(work, &rel)?;
                record_dir_prefixes(&rel, dir_prefixes_ci);
                gitlink_rels.push(rel.clone());
                kept.insert(rel.clone());
                jobs.push(CheckoutJob::Keep(IndexEntry {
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
                    oid: entry.oid,
                    flags: (rel.len().min(0x0fff)) as u16,
                    flags_extended: None,
                    path: rel,
                }));
            }
            TreeMode::File | TreeMode::Executable | TreeMode::Symlink => {
                let path = join_rel(work, &rel)?;
                record_dir_prefixes(&rel, dir_prefixes_ci);
                let mode = match entry.mode {
                    TreeMode::Executable => 0o100755,
                    TreeMode::Symlink => {
                        symlink_paths_ci.insert(rel.to_ascii_lowercase());
                        0o120000
                    }
                    _ => 0o100644,
                };
                let prior_e = prior.get(&rel);
                let up_to_date = prior_e.is_some_and(|e| {
                    e.oid == entry.oid
                        && e.mode == mode
                        && index_stat_matches_worktree(e, &path, symlinks_enabled)
                });
                kept.insert(rel.clone());
                if up_to_date {
                    let mut e = prior_e.cloned().unwrap();
                    e.mode = mode;
                    e.flags = (rel.len().min(0x0fff)) as u16;
                    e.path = rel;
                    jobs.push(CheckoutJob::Keep(e));
                } else {
                    jobs.push(CheckoutJob::Write {
                        rel,
                        path,
                        oid: entry.oid,
                        mode,
                    });
                }
            }
        }
    }
    Ok(())
}

fn materialize_jobs(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    jobs: Vec<CheckoutJob>,
) -> Result<Vec<IndexEntry>, RemoteError> {
    let mut entries = Vec::with_capacity(jobs.len());
    let mut writes: Vec<(usize, String, PathBuf, Oid, u32)> = Vec::new();
    for (i, job) in jobs.into_iter().enumerate() {
        match job {
            CheckoutJob::Keep(e) => {
                entries.push((i, e));
            }
            CheckoutJob::Write {
                rel,
                path,
                oid,
                mode,
            } => {
                writes.push((i, rel, path, oid, mode));
            }
        }
    }
    // One stamp for the whole batch (clone hot path); avoids SystemTime::now per blob.
    let stamp = stamp_now();
    // Smart-HTTP clone: resolve every blob Arc under one pack-cache read lock,
    // then fs::write without per-blob RwLock (J-CLONE-LOCAL 220× lock tax).
    let oids: Vec<Oid> = writes.iter().map(|(_, _, _, oid, _)| *oid).collect();
    let cached = repo.store().lookup_pack_cached(&oids);
    let cpus = thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or(1);
    let written = if let Some(blobs) = cached {
        let prepared: Vec<(usize, String, PathBuf, Oid, u32, Arc<RawObject>)> = writes
            .into_iter()
            .zip(blobs)
            .map(|((i, rel, path, oid, mode), blob)| (i, rel, path, oid, mode, blob))
            .collect();
        materialize_cached(repo, work, policy, prepared, stamp, cpus)?
    } else {
        materialize_uncached(repo, work, policy, writes, stamp, cpus)?
    };
    entries.extend(written);
    entries.sort_by_key(|(i, _)| *i);
    Ok(entries.into_iter().map(|(_, e)| e).collect())
}

/// Worker count for checkout writes.
///
/// Threshold stays 8 (jobs < 8 → serial). Docker Desktop often advertises ≥8
/// host CPUs; 8-way thrash regressed J-CLONE-LOCAL. Cap at 2 matched the
/// LOCAL 0.5778 tip while keeping PATH ≤0.5× (cap 3 did not buy LOCAL ms).
fn checkout_workers(cpus: usize, jobs: usize) -> usize {
    if jobs < 8 || cpus <= 1 {
        return 1;
    }
    if cpus >= 8 {
        return 2.min(jobs);
    }
    cpus.clamp(2, 8).min(jobs)
}

fn materialize_cached(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    prepared: Vec<(usize, String, PathBuf, Oid, u32, Arc<RawObject>)>,
    stamp: (u32, u32),
    cpus: usize,
) -> Result<Vec<(usize, IndexEntry)>, RemoteError> {
    let workers = checkout_workers(cpus, prepared.len());
    if workers <= 1 {
        let mut out = Vec::with_capacity(prepared.len());
        for (i, rel, path, oid, mode, blob) in prepared {
            out.push((
                i,
                write_cached_blob(repo, work, policy, &rel, &path, &oid, mode, &blob, stamp)?,
            ));
        }
        return Ok(out);
    }
    let chunk = prepared.len().div_ceil(workers);
    let mut out = Vec::with_capacity(prepared.len());
    let mut worker_err: Option<RemoteError> = None;
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for piece in prepared.chunks(chunk) {
            handles.push(
                scope.spawn(move || -> Result<Vec<(usize, IndexEntry)>, RemoteError> {
                    let mut local = Vec::with_capacity(piece.len());
                    for (i, rel, path, oid, mode, blob) in piece {
                        local.push((
                            *i,
                            write_cached_blob(
                                repo, work, policy, rel, path, oid, *mode, blob, stamp,
                            )?,
                        ));
                    }
                    Ok(local)
                }),
            );
        }
        for h in handles {
            match h.join() {
                Ok(Ok(local)) => out.extend(local),
                Ok(Err(e)) => {
                    worker_err = Some(e);
                    break;
                }
                Err(_) => {
                    worker_err = Some(RemoteError::Msg("checkout: worker panicked".into()));
                    break;
                }
            }
        }
    });
    if let Some(e) = worker_err {
        return Err(e);
    }
    Ok(out)
}

fn materialize_uncached(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    writes: Vec<(usize, String, PathBuf, Oid, u32)>,
    stamp: (u32, u32),
    cpus: usize,
) -> Result<Vec<(usize, IndexEntry)>, RemoteError> {
    let workers = checkout_workers(cpus, writes.len());
    if workers <= 1 {
        let mut out = Vec::with_capacity(writes.len());
        for (i, rel, path, oid, mode) in writes {
            out.push((
                i,
                write_one_blob(repo, work, policy, &rel, &path, &oid, mode, stamp)?,
            ));
        }
        return Ok(out);
    }
    let chunk = writes.len().div_ceil(workers);
    let mut out = Vec::with_capacity(writes.len());
    let mut worker_err: Option<RemoteError> = None;
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for piece in writes.chunks(chunk) {
            handles.push(
                scope.spawn(move || -> Result<Vec<(usize, IndexEntry)>, RemoteError> {
                    let mut local = Vec::with_capacity(piece.len());
                    for (i, rel, path, oid, mode) in piece {
                        local.push((
                            *i,
                            write_one_blob(repo, work, policy, rel, path, oid, *mode, stamp)?,
                        ));
                    }
                    Ok(local)
                }),
            );
        }
        for h in handles {
            match h.join() {
                Ok(Ok(local)) => out.extend(local),
                Ok(Err(e)) => {
                    worker_err = Some(e);
                    break;
                }
                Err(_) => {
                    worker_err = Some(RemoteError::Msg("checkout: worker panicked".into()));
                    break;
                }
            }
        }
    });
    if let Some(e) = worker_err {
        return Err(e);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)] // checkout write job fields + smudge/eol context
fn write_cached_blob(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    rel: &str,
    path: &Path,
    oid: &Oid,
    mode: u32,
    blob: &RawObject,
    stamp: (u32, u32),
) -> Result<IndexEntry, RemoteError> {
    if blob.kind != ObjectKind::Blob {
        return Err(RemoteError::Protocol(format!("path {rel} is not a blob")));
    }
    verify_no_symlink_ancestors(work, rel)?;
    let size = if mode == 0o120000 {
        if let Ok(meta) = fs::symlink_metadata(path) {
            let res = if meta.file_type().is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            };
            res.map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
        if policy.symlinks {
            let target = String::from_utf8_lossy(&blob.payload).into_owned();
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target, path)
                    .map_err(|e| RemoteError::Msg(e.to_string()))?;
            }
            #[cfg(windows)]
            {
                match std::os::windows::fs::symlink_file(&target, path) {
                    Ok(()) => {}
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            || e.raw_os_error() == Some(1314) =>
                    {
                        fs::write(path, &blob.payload)
                            .map_err(|w| RemoteError::Msg(w.to_string()))?;
                    }
                    Err(e) => return Err(RemoteError::Msg(e.to_string())),
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                fs::write(path, &blob.payload).map_err(|e| RemoteError::Msg(e.to_string()))?;
            }
        } else {
            fs::write(path, &blob.payload).map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
        u32::try_from(blob.payload.len()).unwrap_or(u32::MAX)
    } else {
        room::for_a_file(path)?;
        let payload = apply_smudge(repo, work, rel, &blob.payload)?;
        let payload = policy.expand_ident(work, rel, oid, payload);
        let out = policy.normalize_checkout(work, rel, &payload);
        fs::write(path, out.as_ref()).map_err(|e| RemoteError::Msg(e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = if mode == 0o100755 { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(perm))
                .map_err(|e| RemoteError::Msg(e.to_string()))?;
        }
        u32::try_from(out.len()).unwrap_or(u32::MAX)
    };
    let (sec, nsec) = stamp;
    Ok(IndexEntry {
        ctime_sec: sec,
        ctime_nsec: nsec,
        mtime_sec: sec,
        mtime_nsec: nsec,
        dev: 0,
        ino: 0,
        mode,
        uid: 0,
        gid: 0,
        size,
        oid: *oid,
        flags: (rel.len().min(0x0fff)) as u16,
        flags_extended: None,
        path: rel.to_owned(),
    })
}

#[allow(clippy::too_many_arguments)]
fn write_one_blob(
    repo: &Repository,
    work: &Path,
    policy: &CheckoutPolicy,
    rel: &str,
    path: &Path,
    oid: &Oid,
    mode: u32,
    stamp: (u32, u32),
) -> Result<IndexEntry, RemoteError> {
    // Arc share from pack cache — avoid deep-copying every blob on parallel clone.
    let blob = repo
        .store()
        .get_shared(oid)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    write_cached_blob(repo, work, policy, rel, path, oid, mode, &blob, stamp)
}

/// Apply smudge to blob bytes for worktree materialize via stock `filter.*.smudge` only.
/// In-process Git LFS productization is trimmed (not stock git); use external git-lfs filters.
pub fn smudge_worktree_blob(
    repo: &Repository,
    work: &Path,
    rel: &str,
    payload: &[u8],
) -> Result<Vec<u8>, RemoteError> {
    apply_smudge(repo, work, rel, payload)
}

/// Smudge on checkout — honor configured `filter.*.smudge` (git attributes), not arks LFS.
fn apply_smudge(
    repo: &Repository,
    work: &Path,
    rel: &str,
    payload: &[u8],
) -> Result<Vec<u8>, RemoteError> {
    let Some(name) = attribute_filter_name(work, rel) else {
        return Ok(payload.to_vec());
    };
    let cfg = fs::read_to_string(repo.git_dir().join("config")).unwrap_or_default();
    let key = format!("filter.{name}.smudge");
    let required = load_checkout_config(repo)
        .get(&format!("filter.{name}.required"))
        .cloned();
    let required = crate::filter_required(&name, required.as_deref())?;
    let Some(cmd) = config_value(&cfg, &key).filter(|cmd| !cmd.trim().is_empty()) else {
        let mut own = HashMap::new();
        read_config_file_into(&repo.git_dir().join("config"), &mut own, 0);
        return without_smudge_command(&own, rel, &name, payload);
    };
    let failure = match run_filter_command(&cmd, work, rel, payload, &key) {
        Ok(content) => return Ok(content),
        Err(e) => e,
    };
    // As in Git: the filter is reported, and its input stays as it is.
    eprintln!("error: {failure}");
    eprintln!("error: external filter '{cmd}' failed");
    if required {
        return Err(RemoteError::Msg(format!(
            "fatal: {rel}: smudge filter {name} failed"
        )));
    }
    Ok(payload.to_vec())
}

fn config_value(text: &str, key: &str) -> Option<String> {
    let key = key.to_ascii_lowercase();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .to_ascii_lowercase()
                .replace('"', "");
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let full = if section.contains(' ') {
            let mut bits = section.split_whitespace();
            let head = bits.next().unwrap_or("");
            let name = bits.next().unwrap_or("");
            format!("{head}.{name}.{}", k.trim().to_ascii_lowercase())
        } else {
            format!("{section}.{}", k.trim().to_ascii_lowercase())
        };
        if full == key {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn run_filter_command(
    cmd: &str,
    work: &Path,
    rel: &str,
    payload: &[u8],
    key: &str,
) -> Result<Vec<u8>, RemoteError> {
    let mut argv: Vec<String> = cmd.split_whitespace().map(|s| s.to_string()).collect();
    if argv.is_empty() {
        return Ok(payload.to_vec());
    }
    for a in &mut argv {
        *a = a.replace("%f", rel);
    }
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(work)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| RemoteError::Msg(format!("{key}: {e}")))?;
    let out = crate::feed::feed_and_wait(&mut child, payload)
        .map_err(|e| RemoteError::Msg(format!("{key}: {e}")))?;
    if !out.status.success() {
        return Err(RemoteError::Msg(format!(
            "{key} exited {}",
            out.status.code().unwrap_or(-1)
        )));
    }
    Ok(out.stdout)
}

fn verify_no_symlink_ancestors(work: &Path, rel: &str) -> Result<(), RemoteError> {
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
            return Err(RemoteError::Protocol(format!(
                "refusing to write through symlink ancestor '{part}' for '{rel}'"
            )));
        }
    }
    Ok(())
}

fn ensure_safe_dir(
    work: &Path,
    rel: &str,
    include_leaf: bool,
    made: &mut HashSet<PathBuf>,
) -> Result<(), RemoteError> {
    let comps: Vec<&str> = rel.split('/').collect();
    let dir_count = if include_leaf {
        comps.len()
    } else {
        comps.len().saturating_sub(1)
    };
    let mut cur = work.to_path_buf();
    for part in &comps[..dir_count] {
        cur.push(part);
        if made.contains(&cur) {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(RemoteError::Protocol(format!(
                    "refusing to traverse symlink directory '{part}' for '{rel}'"
                )));
            }
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(RemoteError::Msg(format!(
                    "cannot create directory '{}': non-directory in the way",
                    cur.display()
                )));
            }
            Err(_) => {
                fs::create_dir(&cur).map_err(|e| RemoteError::Msg(e.to_string()))?;
            }
        }
        made.insert(cur.clone());
    }
    Ok(())
}

fn join_rel(work: &Path, rel: &str) -> Result<PathBuf, RemoteError> {
    let mut path = work.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.contains('\\')
            || part.contains('\0')
            || part.eq_ignore_ascii_case(".git")
        {
            return Err(RemoteError::Protocol(format!("unsafe path {rel}")));
        }
        path.push(part);
    }
    Ok(path)
}

/// Return true when cached index stat still matches the worktree file (git
/// `ce_match_stat` lite). Zeroed mtime means "untrusted / force rewrite".
fn index_stat_matches_worktree(e: &IndexEntry, path: &Path, symlinks_enabled: bool) -> bool {
    if e.mtime_sec == 0 && e.mtime_nsec == 0 {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let is_link = meta.file_type().is_symlink();
    if e.mode == 0o120000 {
        if symlinks_enabled && !is_link {
            return false;
        }
        if !symlinks_enabled && is_link {
            return false;
        }
    } else if is_link || !meta.file_type().is_file() {
        return false;
    }
    if !(is_link && e.mode == 0o120000) && meta.len() != u64::from(e.size) {
        return false;
    }
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let dur = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    dur.as_secs() as u32 == e.mtime_sec && dur.subsec_nanos() == e.mtime_nsec
}

/// Fresh-write clock sample without a post-write `stat` (clone hot path).
fn stamp_now() -> (u32, u32) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (dur.as_secs() as u32, dur.subsec_nanos())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrValue {
    Set,
    Unset,
    Unspecified,
    Value(String),
}

struct AttrLine {
    base: String,
    pattern: String,
    assigns: Vec<(String, AttrValue)>,
}

struct CheckoutPolicy {
    symlinks: bool,
    autocrlf: Option<String>,
    core_eol: Option<String>,
    base_lines: Vec<AttrLine>,
    /// How many of `base_lines` come from the global attributes file; the
    /// rest are the top-level `.gitattributes`.
    global_len: usize,
    info_lines: Vec<AttrLine>,
    macros: BTreeMap<String, Vec<(String, AttrValue)>>,
}

impl CheckoutPolicy {
    fn load(repo: &Repository, work: &Path) -> Self {
        let cfg = load_checkout_config(repo);
        let symlinks = cfg
            .get("core.symlinks")
            .and_then(|v| parse_bool_str(v))
            .unwrap_or(true);
        let autocrlf = cfg.get("core.autocrlf").map(|s| s.to_ascii_lowercase());
        let core_eol = cfg.get("core.eol").map(|s| s.to_ascii_lowercase());
        let global_attr = cfg
            .get("core.attributesfile")
            .map(|s| expand_home_path(s))
            .or_else(|| {
                std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|v| !v.is_empty())
                    .map(|x| PathBuf::from(x).join("git").join("attributes"))
                    .or_else(|| {
                        home_dir_path().map(|h| h.join(".config").join("git").join("attributes"))
                    })
            });

        let mut macros = BTreeMap::new();
        macros.insert(
            "binary".into(),
            vec![
                ("diff".into(), AttrValue::Unset),
                ("merge".into(), AttrValue::Unset),
                ("text".into(), AttrValue::Unset),
            ],
        );
        let mut base_lines = Vec::new();
        if let Some(g) = &global_attr {
            add_attr_file(g, "", false, &mut base_lines, &mut macros);
        }
        let global_len = base_lines.len();
        add_attr_file(
            &work.join(".gitattributes"),
            "",
            true,
            &mut base_lines,
            &mut macros,
        );
        let mut info_lines = Vec::new();
        add_attr_file(
            &repo.common_dir().join("info").join("attributes"),
            "",
            true,
            &mut info_lines,
            &mut macros,
        );

        Self {
            symlinks,
            autocrlf,
            core_eol,
            base_lines,
            global_len,
            info_lines,
            macros,
        }
    }

    /// Use `text` as the top-level `.gitattributes` in place of the file
    /// the work tree had when the policy was loaded.
    fn replace_root_attributes(&mut self, text: &str) {
        let info = self.base_lines.split_off(self.global_len);
        drop(info);
        add_attr_text(text, "", true, &mut self.base_lines, &mut self.macros);
    }

    /// `ident`: `$Id$` in a text blob becomes `$Id: <blob object name> $`
    /// in the work tree (gitattributes(5)).
    fn expand_ident(&self, work: &Path, rel: &str, oid: &Oid, payload: Vec<u8>) -> Vec<u8> {
        const KEYWORD: &[u8] = b"$Id$";
        if !payload.windows(KEYWORD.len()).any(|w| w == KEYWORD)
            || is_binary_bytes(&payload)
            || !matches!(
                self.attrs_for_path(work, rel).get("ident"),
                Some(AttrValue::Set)
            )
        {
            return payload;
        }
        let expanded = format!("$Id: {} $", oid.to_hex()).into_bytes();
        let mut out = Vec::with_capacity(payload.len() + 64);
        let mut i = 0;
        while i < payload.len() {
            if payload[i..].starts_with(KEYWORD) {
                out.extend_from_slice(&expanded);
                i += KEYWORD.len();
            } else {
                out.push(payload[i]);
                i += 1;
            }
        }
        out
    }

    fn normalize_checkout<'a>(&self, work: &Path, rel: &str, payload: &'a [u8]) -> Cow<'a, [u8]> {
        if !payload.contains(&b'\n') {
            return Cow::Borrowed(payload);
        }
        let attrs = self.attrs_for_path(work, rel);
        if matches!(attrs.get("text"), Some(AttrValue::Unset)) {
            return Cow::Borrowed(payload);
        }
        let text_auto = matches!(
            attrs.get("text"),
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("auto")
        );
        if text_auto && (is_binary_bytes(payload) || payload.contains(&b'\r')) {
            return Cow::Borrowed(payload);
        }
        let want_crlf = match attrs.get("eol") {
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("crlf") => true,
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("lf") => false,
            _ => {
                let text_enabled = matches!(attrs.get("text"), Some(AttrValue::Set)) || text_auto;
                if text_enabled {
                    matches!(self.autocrlf.as_deref(), Some("true"))
                        || matches!(self.core_eol.as_deref(), Some("crlf"))
                        || (cfg!(windows) && !matches!(self.core_eol.as_deref(), Some("lf")))
                } else if matches!(self.autocrlf.as_deref(), Some("true")) {
                    !is_binary_bytes(payload) && !payload.contains(&b'\r')
                } else {
                    false
                }
            }
        };
        if !want_crlf {
            return Cow::Borrowed(payload);
        }
        let mut out = Vec::with_capacity(payload.len() + 16);
        let mut prev = 0u8;
        for &b in payload {
            if b == b'\n' && prev != b'\r' {
                out.push(b'\r');
            }
            out.push(b);
            prev = b;
        }
        Cow::Owned(out)
    }

    /// Whether a filter or another encoding stands between the file and its
    /// blob. Such a file cannot be compared here; its entry stays as it is.
    fn has_filter(&self, work: &Path, rel: &str) -> bool {
        let attrs = self.attrs_for_path(work, rel);
        ["filter", "working-tree-encoding"]
            .iter()
            .any(|name| matches!(attrs.get(*name), Some(AttrValue::Value(v)) if !v.is_empty()))
    }

    fn attrs_for_path(&self, work: &Path, rel: &str) -> BTreeMap<String, AttrValue> {
        let mut out = BTreeMap::new();
        let mut apply = |line: &AttrLine| {
            if attr_line_matches(line, rel) {
                for (k, v) in &line.assigns {
                    if let (Some(expansion), AttrValue::Set) = (self.macros.get(k), v) {
                        for (mk, mv) in expansion {
                            out.insert(mk.clone(), mv.clone());
                        }
                    }
                    out.insert(k.clone(), v.clone());
                }
            }
        };
        for line in &self.base_lines {
            apply(line);
        }
        if rel.contains('/') {
            let comps: Vec<&str> = rel.split('/').collect();
            let mut dir = String::new();
            let mut dummy_macros = BTreeMap::new();
            for c in &comps[..comps.len().saturating_sub(1)] {
                dir = if dir.is_empty() {
                    (*c).to_string()
                } else {
                    format!("{dir}/{c}")
                };
                let path = work.join(&dir).join(".gitattributes");
                if path.is_file() {
                    let mut sub_lines = Vec::new();
                    add_attr_file(&path, &dir, false, &mut sub_lines, &mut dummy_macros);
                    for line in &sub_lines {
                        apply(line);
                    }
                }
            }
        }
        for line in &self.info_lines {
            apply(line);
        }
        out
    }
}

fn is_binary_bytes(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

fn parse_attr_assign(tok: &str) -> (String, AttrValue) {
    if let Some(k) = tok.strip_prefix('-') {
        (k.to_string(), AttrValue::Unset)
    } else if let Some(k) = tok.strip_prefix('!') {
        (k.to_string(), AttrValue::Unspecified)
    } else if let Some((k, v)) = tok.split_once('=') {
        (k.to_string(), AttrValue::Value(v.to_string()))
    } else {
        (tok.to_string(), AttrValue::Set)
    }
}

fn add_attr_file(
    path: &Path,
    base: &str,
    macros_ok: bool,
    lines: &mut Vec<AttrLine>,
    macros: &mut BTreeMap<String, Vec<(String, AttrValue)>>,
) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    add_attr_text(&text, base, macros_ok, lines, macros);
}

fn add_attr_text(
    text: &str,
    base: &str,
    macros_ok: bool,
    lines: &mut Vec<AttrLine>,
    macros: &mut BTreeMap<String, Vec<(String, AttrValue)>>,
) {
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut toks = line.split_whitespace();
        let Some(pat) = toks.next() else { continue };
        let assigns: Vec<(String, AttrValue)> = toks.map(parse_attr_assign).collect();
        if let Some(name) = pat.strip_prefix("[attr]") {
            if macros_ok {
                macros.insert(name.to_string(), assigns);
            }
            continue;
        }
        lines.push(AttrLine {
            base: base.to_string(),
            pattern: pat.to_string(),
            assigns,
        });
    }
}

fn attr_line_matches(line: &AttrLine, rel: &str) -> bool {
    let sub = if line.base.is_empty() {
        rel
    } else {
        match rel.strip_prefix(&format!("{}/", line.base)) {
            Some(s) => s,
            None => return false,
        }
    };
    let pat = line.pattern.strip_prefix('/').unwrap_or(&line.pattern);
    if line.pattern.contains('/') {
        wildmatch(pat.as_bytes(), sub.as_bytes())
    } else {
        let base = sub.rsplit('/').next().unwrap_or(sub);
        wildmatch(pat.as_bytes(), base.as_bytes())
    }
}

fn wildmatch(p: &[u8], t: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    while pi < p.len() {
        match p[pi] {
            b'*' => {
                if p.get(pi + 1) == Some(&b'*') {
                    let after = pi + 2;
                    if (pi == 0 || p[pi - 1] == b'/') && p.get(after) == Some(&b'/') {
                        let rest = &p[after + 1..];
                        if wildmatch(rest, &t[ti..]) {
                            return true;
                        }
                        let mut k = ti;
                        while k < t.len() {
                            if t[k] == b'/' && wildmatch(rest, &t[k + 1..]) {
                                return true;
                            }
                            k += 1;
                        }
                        return false;
                    }
                    let rest = &p[after..];
                    return (ti..=t.len()).any(|k| wildmatch(rest, &t[k..]));
                }
                let rest = &p[pi + 1..];
                let mut k = ti;
                loop {
                    if wildmatch(rest, &t[k..]) {
                        return true;
                    }
                    if k >= t.len() || t[k] == b'/' {
                        return false;
                    }
                    k += 1;
                }
            }
            b'?' => {
                if ti >= t.len() || t[ti] == b'/' {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
            b'[' => {
                if ti >= t.len() || t[ti] == b'/' {
                    return false;
                }
                let c = t[ti];
                let mut j = pi + 1;
                let neg = matches!(p.get(j), Some(b'!') | Some(b'^'));
                if neg {
                    j += 1;
                }
                let mut hit = false;
                let mut first = true;
                while j < p.len() && (first || p[j] != b']') {
                    first = false;
                    let mut lo = p[j];
                    if lo == b'\\' && j + 1 < p.len() {
                        j += 1;
                        lo = p[j];
                    }
                    if j + 2 < p.len() && p[j + 1] == b'-' && p[j + 2] != b']' {
                        if (lo..=p[j + 2]).contains(&c) {
                            hit = true;
                        }
                        j += 3;
                    } else {
                        if lo == c {
                            hit = true;
                        }
                        j += 1;
                    }
                }
                if j >= p.len() || hit == neg {
                    return false;
                }
                pi = j + 1;
                ti += 1;
            }
            b'\\' if pi + 1 < p.len() => {
                if ti >= t.len() || t[ti] != p[pi + 1] {
                    return false;
                }
                pi += 2;
                ti += 1;
            }
            c => {
                if ti >= t.len() || t[ti] != c {
                    return false;
                }
                pi += 1;
                ti += 1;
            }
        }
    }
    ti == t.len()
}

fn parse_bool_str(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        _ => None,
    }
}

fn home_dir_path() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn expand_home_path(v: &str) -> PathBuf {
    if v == "~" {
        return home_dir_path().unwrap_or_else(|| PathBuf::from(v));
    }
    if let Some(rest) = v.strip_prefix("~/")
        && let Some(h) = home_dir_path()
    {
        return h.join(rest);
    }
    PathBuf::from(v)
}

fn system_config_paths() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("GIT_CONFIG_SYSTEM") {
        return vec![PathBuf::from(p)];
    }
    if cfg!(unix) {
        vec![PathBuf::from("/etc/gitconfig")]
    } else {
        let mut out = Vec::new();
        if let Some(pf) = std::env::var_os("PROGRAMFILES") {
            let base = PathBuf::from(pf).join("Git");
            out.push(base.join("etc").join("gitconfig"));
            out.push(base.join("mingw64").join("etc").join("gitconfig"));
        }
        if let Some(pf86) = std::env::var_os("PROGRAMFILES(X86)") {
            let p = PathBuf::from(pf86)
                .join("Git")
                .join("etc")
                .join("gitconfig");
            if !out.contains(&p) {
                out.push(p);
            }
        }
        if let Some(pd) = std::env::var_os("PROGRAMDATA") {
            out.push(PathBuf::from(pd).join("Git").join("config"));
        }
        out
    }
}

fn global_config_paths() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return vec![PathBuf::from(p)];
    }
    let mut out = Vec::new();
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir_path().map(|h| h.join(".config")));
    if let Some(x) = xdg {
        out.push(x.join("git").join("config"));
    }
    if let Some(h) = home_dir_path() {
        out.push(h.join(".gitconfig"));
    }
    out
}

fn load_checkout_config(repo: &Repository) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let nosys = std::env::var_os("GIT_CONFIG_NOSYSTEM")
        .is_some_and(|v| parse_bool_str(&v.to_string_lossy()).unwrap_or(true));
    if !nosys {
        for p in system_config_paths() {
            read_config_file_into(&p, &mut map, 0);
        }
    }
    for p in global_config_paths() {
        read_config_file_into(&p, &mut map, 0);
    }
    let common = repo.common_dir();
    read_config_file_into(&common.join("config"), &mut map, 0);
    let is_linked = match (fs::canonicalize(repo.git_dir()), fs::canonicalize(common)) {
        (Ok(a), Ok(b)) => a != b,
        _ => repo.git_dir() != common,
    };
    let wt_cfg_enabled = map
        .get("extensions.worktreeconfig")
        .and_then(|v| parse_bool_str(v))
        .unwrap_or(false);
    let wt_cfg = repo.git_dir().join("config.worktree");
    if wt_cfg.is_file() && (is_linked || wt_cfg_enabled) {
        read_config_file_into(&wt_cfg, &mut map, 0);
    }
    if let Ok(count_s) = std::env::var("GIT_CONFIG_COUNT")
        && let Ok(count) = count_s.trim().parse::<usize>()
    {
        for i in 0..count {
            if let Ok(k) = std::env::var(format!("GIT_CONFIG_KEY_{i}")) {
                let v = std::env::var(format!("GIT_CONFIG_VALUE_{i}")).unwrap_or_default();
                map.insert(k.to_ascii_lowercase(), v);
            }
        }
    }
    if let Ok(params) = std::env::var("GIT_CONFIG_PARAMETERS") {
        for (k, v) in parse_env_config_parameters(&params) {
            map.insert(k.to_ascii_lowercase(), v.unwrap_or_else(|| "true".into()));
        }
    }
    map
}

fn read_config_file_into(path: &Path, map: &mut HashMap<String, String>, depth: usize) {
    if depth >= 10 {
        return;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(inner) = rest.split(']').next() {
                let inner = inner.trim();
                section = if let Some((head, sub)) = inner.split_once(char::is_whitespace) {
                    let sub = sub.trim().trim_matches('"');
                    format!("{}.{sub}", head.to_ascii_lowercase())
                } else {
                    inner.to_ascii_lowercase()
                };
            }
            continue;
        }
        let (k, v) = match line.split_once('=') {
            Some((k, v)) => (k.trim(), unquote_cfg_val(v)),
            None => {
                let k = line.split(['#', ';']).next().unwrap_or("").trim();
                if k.is_empty() {
                    continue;
                }
                (k, "true".to_string())
            }
        };
        let full = if section.is_empty() {
            k.to_ascii_lowercase()
        } else {
            format!("{section}.{}", k.to_ascii_lowercase())
        };
        if full == "include.path" {
            let inc = expand_home_path(&v);
            let inc = if inc.is_relative() {
                path.parent().unwrap_or(Path::new(".")).join(inc)
            } else {
                inc
            };
            read_config_file_into(&inc, map, depth + 1);
        } else {
            map.insert(full, v);
        }
    }
}

fn unquote_cfg_val(src: &str) -> String {
    let mut out = String::new();
    let mut in_quote = false;
    let mut pending_ws = String::new();
    let mut started = false;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                in_quote = !in_quote;
                started = true;
            }
            '\\' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                started = true;
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('\n') => {}
                    Some(other) => out.push(other),
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_whitespace() && !in_quote => {
                if started {
                    pending_ws.push(c);
                }
            }
            c => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                out.push(c);
                started = true;
            }
        }
    }
    out
}

fn parse_env_config_parameters(s: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut have = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_q = !in_q;
                have = true;
            }
            '\\' if !in_q => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    have = true;
                }
            }
            c if c.is_whitespace() && !in_q => {
                if have {
                    words.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => {
                cur.push(c);
                have = true;
            }
        }
    }
    if have {
        words.push(cur);
    }
    for w in words {
        match w.split_once('=') {
            Some((k, v)) => out.push((k.to_string(), Some(v.to_string()))),
            None => out.push((w, None)),
        }
    }
    out
}

#[cfg(test)]
mod adversarial_tests {
    use super::*;
    use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
    use arks_store::{ObjectFormat, ObjectStore};
    use tempfile::TempDir;

    fn init_repo() -> (TempDir, PathBuf, Repository) {
        let tmp = TempDir::new().unwrap();
        let work = tmp.path().join("work");
        let gd = work.join(".git");
        fs::create_dir_all(gd.join("objects")).unwrap();
        fs::create_dir_all(gd.join("refs/heads")).unwrap();
        fs::write(gd.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            gd.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let repo = Repository::open(&gd).unwrap();
        (tmp, work, repo)
    }

    fn put_blob(repo: &mut Repository, data: &[u8]) -> Oid {
        repo.store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, data))
            .unwrap()
    }

    fn put_tree(repo: &mut Repository, mut entries: Vec<TreeEntry>) -> Oid {
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let bytes = Tree { entries }.encode().unwrap();
        repo.store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Tree, bytes))
            .unwrap()
    }

    #[test]
    fn refuses_symlink_directory_prefix_collision_in_same_tree() {
        let (tmp, work, mut repo) = init_repo();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();

        let link_blob = put_blob(&mut repo, outside.to_string_lossy().as_bytes());
        let file_blob = put_blob(&mut repo, b"pwned\n");
        let sub_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "escape.txt".into(),
                oid: file_blob,
            }],
        );
        // Case-insensitive collision between symlink `Sub` and tree `sub`.
        let root_tree = put_tree(
            &mut repo,
            vec![
                TreeEntry {
                    mode: TreeMode::Symlink,
                    name: "Sub".into(),
                    oid: link_blob,
                },
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "sub".into(),
                    oid: sub_tree,
                },
            ],
        );

        let err = checkout_tree(&repo, &work, &root_tree).unwrap_err();
        assert!(
            err.to_string().contains("symlink collides with directory"),
            "{err}"
        );
        assert!(!outside.join("escape.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_writing_through_existing_symlink_ancestor_and_resets_exec_mode() {
        use std::os::unix::fs::PermissionsExt;

        let (tmp, work, mut repo) = init_repo();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, work.join("sub")).unwrap();

        let file_blob = put_blob(&mut repo, b"pwned\n");
        let sub_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "escape.txt".into(),
                oid: file_blob,
            }],
        );
        let root_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: "sub".into(),
                oid: sub_tree,
            }],
        );

        let err = checkout_tree(&repo, &work, &root_tree).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");
        assert!(!outside.join("escape.txt").exists());

        // Verify 100755 -> 100644 permission downgrade resets execute bit on disk.
        let _ = fs::remove_file(work.join("sub"));
        let script_blob = put_blob(&mut repo, b"#!/bin/sh\necho ok\n");
        let exec_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Executable,
                name: "run.sh".into(),
                oid: script_blob,
            }],
        );
        checkout_tree(&repo, &work, &exec_tree).unwrap();
        let m1 = fs::metadata(work.join("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111;
        assert_ne!(m1, 0, "expected +x on 100755");

        let plain_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "run.sh".into(),
                oid: script_blob,
            }],
        );
        checkout_tree(&repo, &work, &plain_tree).unwrap();
        let m2 = fs::metadata(work.join("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111;
        assert_eq!(m2, 0, "expected -x after downgrade to 100644");
    }
}
