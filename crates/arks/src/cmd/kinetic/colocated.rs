//! Colocated Git ↔ Kinetic synchronization, modal-state guards, hooks, linked
//! worktree registration, and repository-local hideRefs configuration.
//!
//! Ensures stock `git` and `arks` Kinetic operations interoperate losslessly on
//! the same repository without index/HEAD drift, dangling refs, or leaked sidecar refs.

use crate::cmd::kinetic::user_staging::UserStaging;
use crate::cmd::kinetic::{current_at_op, flatten_tree_local};
use crate::cmd::shared::file_times;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use arks_config::{ConfigScope, ConfigSet};
use arks_index::{CE_EXTENDED, Index, IndexEntry, sort_entries};
use arks_kinetic::{ConflictManifest, RefState, RepoView, SparseProfile};
use arks_object::{Commit, ObjectKind, TreeMode};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const CE_SKIP_WORKTREE: u16 = 0x4000;

fn worktree_file_matches_oid(repo: &Repository, full: &Path, mode: TreeMode, oid: &Oid) -> bool {
    let bytes = if mode == TreeMode::Symlink {
        let Ok(target) = fs::read_link(full) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            target.as_os_str().as_bytes().to_vec()
        }
        #[cfg(not(unix))]
        {
            target.to_string_lossy().as_bytes().to_vec()
        }
    } else {
        let Ok(b) = fs::read(full) else {
            return false;
        };
        b
    };
    arks_hash::hash_object(repo.object_format(), "blob", &bytes)
        .map(|d| d.as_bytes() == oid.as_bytes())
        .unwrap_or(false)
}

/// Synchronize `.git/index` atomically to match `commit_oid`'s tree (stage 0 entries).
///
/// Preserves `160000` gitlinks without looking up submodule OIDs in the superproject
/// object store, and populates stat metadata from the working tree when present on disk.
pub fn sync_index_to_tree(repo: &Repository, commit_oid: &Oid) -> CliResult<()> {
    sync_index_to_tree_sparse(repo, commit_oid, None)
}

/// Synchronize `.git/index` to `commit_oid`'s tree, marking paths outside `profile`
/// with `CE_SKIP_WORKTREE` when a sparse profile is active.
pub fn sync_index_to_tree_sparse(
    repo: &Repository,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    if repo.is_bare() {
        return Ok(());
    }
    let wt = work_tree(repo).ok().filter(|p| p.is_dir());
    sync_index_to_tree_at(repo, wt.as_deref(), &repo.index_path(), commit_oid, profile)
}

/// Build and atomically write a Git index at `index_path` matching `commit_oid`'s tree.
pub fn sync_index_to_tree_at(
    repo: &Repository,
    wt: Option<&Path>,
    index_path: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    sync_index_to_tree_at_with_trust(repo, wt, index_path, commit_oid, profile, false)
}

pub fn sync_index_to_tree_at_with_trust(
    repo: &Repository,
    wt: Option<&Path>,
    index_path: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
    trust_fresh_worktree: bool,
) -> CliResult<()> {
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    sync_index_to_tree_oid_at_with_trust(
        repo,
        wt,
        index_path,
        &commit.tree,
        profile,
        trust_fresh_worktree,
    )
}

/// Build and atomically write a Git index at `index_path` matching `tree_oid`.
pub fn sync_index_to_tree_oid_at(
    repo: &Repository,
    wt: Option<&Path>,
    index_path: &Path,
    tree_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    sync_index_to_tree_oid_at_with_trust(repo, wt, index_path, tree_oid, profile, false)
}

pub fn sync_index_to_tree_oid_at_with_trust(
    repo: &Repository,
    wt: Option<&Path>,
    index_path: &Path,
    tree_oid: &Oid,
    profile: Option<&SparseProfile>,
    trust_fresh_worktree: bool,
) -> CliResult<()> {
    let oid_kind = repo.oid_kind();
    let flat = flatten_tree_local(repo, oid_kind, *tree_oid)?;

    let (_lock, existing_index) = if index_path == repo.index_path() {
        let (lock, index) = arks_kinetic::lock_and_read_index(index_path, oid_kind)?;
        (Some(lock), index)
    } else {
        (None, Index::read_path(index_path, oid_kind).ok())
    };
    let index_mtime_sec = fs::metadata(index_path)
        .ok()
        .map(|m| file_times(&m).2)
        .unwrap_or(0);
    let ctime = crate::cmd::shared::CtimeCheck::load(repo)?;

    let mut existing_skip_worktree: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut existing_by_path: std::collections::HashMap<&str, &IndexEntry> =
        std::collections::HashMap::new();
    if let Some(ref idx) = existing_index {
        existing_by_path.reserve(idx.entries.len());
        for entry in &idx.entries {
            if entry.stage() == 0 {
                existing_by_path.insert(entry.path.as_str(), entry);
            }
            if profile.is_none()
                && entry
                    .flags_extended
                    .is_some_and(|f| (f & CE_SKIP_WORKTREE) != 0)
            {
                existing_skip_worktree.insert(entry.path.clone());
            }
        }
    }

    if let Some(ref idx) = existing_index
        && profile.is_none()
        && idx.extensions.is_empty()
        && idx.entries.len() == flat.len()
        && index_mtime_sec != 0
    {
        let all_match = idx.entries.iter().all(|ex| {
            if ex.stage() != 0 {
                return false;
            }
            let Some(&(mode, oid)) = flat.get(&ex.path) else {
                return false;
            };
            let mode_u32 = match mode {
                TreeMode::Gitlink => 0o160000,
                TreeMode::Symlink => 0o120000,
                TreeMode::Executable => 0o100755,
                TreeMode::File | TreeMode::Tree => 0o100644,
            };
            if ex.mode != mode_u32 || ex.oid != oid {
                return false;
            }
            let is_skip = ex
                .flags_extended
                .is_some_and(|f| (f & CE_SKIP_WORKTREE) != 0);
            if mode == TreeMode::Gitlink || is_skip {
                true
            } else {
                ex.mtime_sec != 0 && ex.mtime_sec < index_mtime_sec
            }
        });
        if all_match {
            return Ok(());
        }
    }

    let mut entries = Vec::with_capacity(flat.len());
    let mut needs_v3 = false;

    for (rel, (mode, oid)) in flat {
        let mode_u32 = match mode {
            TreeMode::Gitlink => 0o160000,
            TreeMode::Symlink => 0o120000,
            TreeMode::Executable => 0o100755,
            TreeMode::File | TreeMode::Tree => 0o100644,
        };

        let skip_worktree = profile.is_some_and(|p| !p.matches_path(&rel))
            || (profile.is_none()
                && existing_skip_worktree.contains(&rel)
                && wt.is_some_and(|r| !r.join(&rel).exists()));

        let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec, dev, ino, uid, gid, size) =
            if mode == TreeMode::Gitlink || skip_worktree {
                // Never inspect submodule object payloads or missing sparse files.
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            } else if let Some(root) = wt {
                let full = root.join(&rel);
                if let Ok(meta) = fs::symlink_metadata(&full) {
                    let (cs, cn, ms, mn) = file_times(&meta);
                    let sz = meta.len().min(u32::MAX as u64) as u32;
                    #[cfg(unix)]
                    let (d, i, u, g) = {
                        use std::os::unix::fs::MetadataExt;
                        (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
                    };
                    #[cfg(not(unix))]
                    let (d, i, u, g) = (0u32, 0u32, 0u32, 0u32);

                    let cached_stat_clean = existing_by_path.get(rel.as_str()).is_some_and(|ex| {
                        ex.oid == oid
                            && ex.mode == mode_u32
                            && ex.mtime_sec != 0
                            && index_mtime_sec != 0
                            && ms < index_mtime_sec
                            && ctime.matches((ex.ctime_sec, ex.ctime_nsec), (cs, cn))
                            && ex.mtime_sec == ms
                            && ex.mtime_nsec == mn
                            && ex.dev == d
                            && ex.ino == i
                            && ex.uid == u
                            && ex.gid == g
                            && ex.size == sz
                    });

                    if trust_fresh_worktree
                        || cached_stat_clean
                        || worktree_file_matches_oid(repo, &full, mode, &oid)
                    {
                        (cs, cn, ms, mn, d, i, u, g, sz)
                    } else {
                        // File on disk differs from the tree blob (e.g. preserved dirty edit on
                        // `arks kinetic disable`): zero stat cache so `git diff`/`git status`
                        // always re-hashes instead of trusting a stale mtime/size on NTFS/macOS.
                        (0, 0, 0, 0, 0, 0, 0, 0, 0)
                    }
                } else {
                    (0, 0, 0, 0, 0, 0, 0, 0, 0)
                }
            } else {
                (0, 0, 0, 0, 0, 0, 0, 0, 0)
            };

        let mut flags = (rel.len().min(0x0fff)) as u16;
        let flags_extended = if skip_worktree {
            needs_v3 = true;
            flags |= CE_EXTENDED;
            Some(CE_SKIP_WORKTREE)
        } else {
            None
        };

        entries.push(IndexEntry {
            ctime_sec,
            ctime_nsec,
            mtime_sec,
            mtime_nsec,
            dev,
            ino,
            mode: mode_u32,
            uid,
            gid,
            size,
            oid,
            flags,
            flags_extended,
            path: rel,
        });
    }

    sort_entries(&mut entries);
    let version = if needs_v3 { 3 } else { 2 };
    if existing_index.as_ref().is_some_and(|ex| {
        ex.version == version && ex.extensions.is_empty() && ex.entries == entries
    }) {
        return Ok(());
    }

    let index = Index {
        version,
        entries,
        extensions: Vec::new(),
    };

    if index_path == repo.index_path() {
        write_index(repo, &index)?;
        arks_kinetic::note_index(index_path);
    } else {
        index.write_path(index_path, oid_kind)?;
    }
    Ok(())
}

/// Let no other Kinetic command that asks for it work in this work tree until the guard ends.
pub fn hold_work_tree(command: &str) -> CliResult<arks_kinetic::LaneLockGuard> {
    let repo = crate::util::open_repo()?;
    let work_tree = arks_kinetic::worktree_id_for_repo(&repo);
    arks_kinetic::acquire_worktree_lock(repo.common_dir(), &work_tree, command)
        .map_err(|e| CliError::Msg(e.to_string()))
}

/// Compare-and-swap update a Git ref to `target` using its currently observed target
/// (or `update_if_absent` when currently unborn).
pub fn cas_update_ref(repo: &mut Repository, refname: &str, target: &Oid) -> CliResult<()> {
    match repo.refs().read(refname) {
        Ok(cur) => repo.refs_mut().update_cas(refname, target, Some(&cur))?,
        Err(_) => repo.refs_mut().update_if_absent(refname, target)?,
    }
    Ok(())
}

/// Compare-and-swap symbolic ref update to `target` using its currently observed target.
pub fn cas_set_symbolic_ref(repo: &mut Repository, refname: &str, target: &str) -> CliResult<()> {
    match repo.refs().read(refname) {
        Ok(cur) => repo
            .refs_mut()
            .set_symbolic_cas(refname, target, Some(&cur))?,
        Err(_) => repo.refs_mut().set_symbolic_if_absent(refname, target)?,
    }
    Ok(())
}

/// Compare-and-swap delete a Git ref if present using its currently observed target.
pub fn cas_delete_ref_if_present(repo: &mut Repository, refname: &str) -> CliResult<bool> {
    if let Ok(cur) = repo.refs().read(refname) {
        repo.refs_mut().delete_cas(refname, Some(&cur))?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Synchronize colocated Git `HEAD` (and optional branch ref) together with `.git/index`.
///
/// - When `branch_to_advance` is `Some(ref_name)`: advances `ref_name` to `target_commit`,
///   preserves symbolic `HEAD` if it already targets `ref_name` (or attaches `HEAD` to
///   `ref_name` otherwise), and syncs `.git/index` to `target_commit`.
/// - When `branch_to_advance` is `None`: detaches `.git/HEAD` directly to `target_commit`
///   and syncs `.git/index` to `target_commit`.
pub fn sync_colocated_head_and_index(
    repo: &mut Repository,
    target_commit: &Oid,
    branch_to_advance: Option<&str>,
) -> CliResult<()> {
    let old_head_oid = repo.head_oid().ok();
    // Before a ref moves: a lock that stays ends the command here.
    let staging = UserStaging::capture_since_the_start(repo, old_head_oid.as_ref())?;
    let old_head_label = crate::reflog::head_label(repo);
    let old_head_sym = current_symbolic_head(repo);
    let sig = crate::cmd::kinetic::default_signature(repo);
    let new_hex = target_commit.to_hex();
    let short8 = &new_hex[..8.min(new_hex.len())];

    if let Some(ref_name) = branch_to_advance {
        let old_branch_oid = repo.refs().resolve(ref_name).ok();
        match old_branch_oid {
            Some(ref old) => repo.refs_mut().update(ref_name, target_commit, Some(old))?,
            None => repo.refs_mut().update_if_absent(ref_name, target_commit)?,
        }
        let already_sym = matches!(
            repo.head_target(),
            Ok(RefTarget::Symbolic(ref cur)) if cur == ref_name
        );
        if !already_sym {
            cas_set_symbolic_ref(repo, "HEAD", ref_name)?;
        }
        let short_ref = ref_name.strip_prefix("refs/heads/").unwrap_or(ref_name);
        if old_branch_oid.as_ref() != Some(target_commit) {
            let _ = crate::reflog::append_reflog_with_sig(
                repo,
                ref_name,
                old_branch_oid.as_ref(),
                target_commit,
                &sig,
                &format!("arks kinetic: update {short_ref} to {short8}"),
            );
        }
        if !already_sym {
            let _ = crate::reflog::append_reflog_with_sig(
                repo,
                "HEAD",
                old_head_oid.as_ref(),
                target_commit,
                &sig,
                &format!("arks kinetic: attaching HEAD from {old_head_label} to {short_ref}"),
            );
        } else if old_head_oid.as_ref() != Some(target_commit) {
            let _ = crate::reflog::append_reflog_with_sig(
                repo,
                "HEAD",
                old_head_oid.as_ref(),
                target_commit,
                &sig,
                &format!("arks kinetic: update {short8}"),
            );
        }
    } else {
        cas_update_ref(repo, "HEAD", target_commit)?;
        if old_head_sym.is_some() || old_head_oid.as_ref() != Some(target_commit) {
            let msg = if old_head_sym.is_some() {
                format!("arks kinetic: detaching HEAD from {old_head_label} to {short8}")
            } else {
                format!("arks kinetic: moving detached HEAD to {short8}")
            };
            let _ = crate::reflog::append_reflog_with_sig(
                repo,
                "HEAD",
                old_head_oid.as_ref(),
                target_commit,
                &sig,
                &msg,
            );
        }
    }
    sync_index_to_tree(repo, target_commit)?;
    staging.restore(repo, target_commit)?;
    Ok(())
}

/// Mirror the repository's live `HEAD` state into `view` before committing a journal op
/// so subsequent commands do not treat a colocated Kinetic `HEAD` sync as an external edit.
pub fn record_colocated_head_in_view(repo: &Repository, view: &mut RepoView) {
    view.head_ref = match repo.head_target() {
        Ok(RefTarget::Symbolic(sym)) => Some(sym),
        _ => None,
    };
    view.head_oid = repo.head_oid().ok().map(|o| o.to_hex());
    if let (Some(sym), Some(hex)) = (view.head_ref.clone(), view.head_oid.clone()) {
        view.refs.insert(sym, RefState::Resolved(hex));
    }
}

/// Return the symbolic branch ref name (`refs/heads/...`) if `HEAD` is symbolic and
/// currently resolves to `oid`.
pub fn checked_out_branch_if_at(repo: &Repository, oid: &Oid) -> Option<String> {
    match repo.head_target() {
        Ok(RefTarget::Symbolic(sym)) => {
            if repo.refs().resolve(&sym).ok().as_ref() == Some(oid) {
                Some(sym)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Return the symbolic ref name currently targeted by `HEAD`, if any.
pub fn current_symbolic_head(repo: &Repository) -> Option<String> {
    match repo.head_target() {
        Ok(RefTarget::Symbolic(sym)) => Some(sym),
        _ => None,
    }
}

/// Resolve the default trunk/target branch name to reattach to when `HEAD` is detached.
pub fn detect_reattach_branch_name(repo: &Repository) -> String {
    let wt = work_tree(repo)
        .ok()
        .unwrap_or_else(|| repo.common_dir().to_path_buf());
    if let Ok(Some(policy)) = arks_config::RepoPolicy::discover(&wt)
        && let Some(branch) = policy.trunk.branch
    {
        let short = branch
            .trim()
            .strip_prefix("refs/heads/")
            .unwrap_or(branch.trim())
            .to_string();
        if !short.is_empty() && repo.refs().resolve(&format!("refs/heads/{short}")).is_ok() {
            return short;
        }
    }
    for cand in ["main", "master"] {
        if repo.refs().resolve(&format!("refs/heads/{cand}")).is_ok() {
            return cand.to_string();
        }
    }
    if let Ok(heads) = repo.refs().list_refs("refs/heads/")
        && let Some((first, _)) = heads.first()
        && let Some(short) = first.strip_prefix("refs/heads/")
    {
        return short.to_string();
    }
    "main".to_string()
}

/// Advance any local `refs/heads/*` currently pointing at an old commit in `rewrites`
/// to its replacement commit, updating both Git refs and `view.refs`.
pub fn update_local_branches_pointing_at(
    repo: &mut Repository,
    view: &mut RepoView,
    rewrites: &[(Oid, Oid)],
) -> CliResult<Vec<String>> {
    if rewrites.is_empty() {
        return Ok(Vec::new());
    }
    let local_heads = repo.refs().list_refs("refs/heads/")?;
    let mut moved = Vec::new();
    for (ref_name, cur_oid) in local_heads {
        if let Some(&(_, new_oid)) = rewrites
            .iter()
            .find(|&&(old, new)| old == cur_oid && old != new)
        {
            repo.refs_mut()
                .update(&ref_name, &new_oid, Some(&cur_oid))?;
            view.refs
                .insert(ref_name.clone(), RefState::Resolved(new_oid.to_hex()));
            moved.push(ref_name);
        }
    }
    Ok(moved)
}

/// Fail closed if a classic modal Git state (merge, rebase, cherry-pick, revert, bisect)
/// or unmerged index stages (`1`/`2`/`3`) are active in `repo`.
///
/// Rebase detection follows Git's `wt-status.c` (`wt_status_get_state`), which
/// keys on the `rebase-apply` and `rebase-merge` directories.
pub fn guard_no_modal_git_state(repo: &Repository) -> CliResult<()> {
    let git_dir = repo.git_dir();
    let modal_checks: &[(&str, &str, &str, bool)] = &[
        ("MERGE_HEAD", "merge", "merge --abort", true),
        // A rebase is in progress while its state directory exists, as Git's own
        // status decides it. `REBASE_HEAD` alone is no sign: Git leaves that
        // pseudoref behind after a conflicted rebase has finished (#1020).
        ("rebase-merge", "rebase", "rebase --abort", false),
        ("rebase-apply", "rebase/am", "rebase --abort", false),
        (
            "CHERRY_PICK_HEAD",
            "cherry-pick",
            "cherry-pick --abort",
            true,
        ),
        ("REVERT_HEAD", "revert", "revert --abort", true),
        ("BISECT_START", "bisect", "bisect reset", false),
    ];
    for &(marker, op_name, hint, check_ref_store) in modal_checks {
        let present =
            git_dir.join(marker).exists() || (check_ref_store && repo.refs().read(marker).is_ok());
        if present {
            return Err(CliError::Msg(format!(
                "cannot run Kinetic command while a classic Git {op_name} is in progress (`{marker}` exists); finish or abort it first (for example `arks {hint}`)"
            )));
        }
    }

    let unmerged = list_classic_unmerged_paths(repo);
    if !unmerged.is_empty() {
        let preview = if unmerged.len() <= 5 {
            unmerged.join(", ")
        } else {
            format!(
                "{}, ... (+{} more)",
                unmerged[..5].join(", "),
                unmerged.len() - 5
            )
        };
        return Err(CliError::Msg(format!(
            "cannot run Kinetic command while the Git index has {} unmerged path(s) ({preview}); resolve and stage them or abort the in-progress Git operation first",
            unmerged.len()
        )));
    }
    Ok(())
}

/// Return sorted unique paths in `.git/index` carrying unmerged stages (`stage() != 0`),
/// leaving out the paths a lane applied with conflicts holds there (#982).
pub fn list_classic_unmerged_paths(repo: &Repository) -> Vec<String> {
    let Ok(index) = read_index(repo) else {
        return Vec::new();
    };
    let lane_paths = arks_kinetic::lanes::apply_conflict::recorded_conflict_paths(repo);
    let mut paths = BTreeSet::new();
    for entry in &index.entries {
        if entry.stage() != 0 && !lane_paths.contains(&entry.path) {
            paths.insert(entry.path.clone());
        }
    }
    paths.into_iter().collect()
}

/// Fail closed when `--at-op` is supplied on any state-mutating command.
pub fn reject_at_op_on_mutation(cmd: &str) -> CliResult<()> {
    if let Some(op) = current_at_op() {
        return Err(CliError::Usage(format!(
            "`--at-op {op}` is read-only and cannot be used with mutating command `{cmd}`"
        )));
    }
    Ok(())
}

/// Combined preflight guard for mutating Kinetic commands: rejects `--at-op` and
/// fails closed on active modal Git states or unmerged index entries BEFORE any
/// auto-snapshot runs.
pub fn preflight_mutation(cmd: &str) -> CliResult<()> {
    reject_at_op_on_mutation(cmd)?;
    let repo = open_repo()?;
    guard_no_modal_git_state(&repo)
}

/// Derive a per-worktree workspace ID so linked `git worktree` checkouts stay
/// isolated from the main working tree (`"default"`, `"<ws_id>"` for
/// `worktrees/arks-<ws_id>`, or `"wt:<worktree_name>"` for external worktrees).
pub fn workspace_id_for_repo(repo: &Repository) -> String {
    if repo.git_dir() == repo.common_dir() {
        return "default".to_string();
    }
    match repo.git_dir().file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => {
            if let Some(ws_id) = name.strip_prefix("arks-")
                && !ws_id.is_empty()
            {
                return ws_id.to_string();
            }
            format!("wt:{name}")
        }
        _ => "default".to_string(),
    }
}

/// Resolve the active working-copy commit OID `@` for `repo`'s worktree workspace.
pub fn current_wc_oid_for_repo(repo: &Repository, view: &RepoView) -> Option<Oid> {
    let ws = workspace_id_for_repo(repo);
    view.workspaces
        .get(&ws)
        .and_then(|w| Oid::from_hex(&w.commit_oid).ok())
        .or_else(|| {
            if ws == "default" {
                view.head_oid.as_deref().and_then(|h| Oid::from_hex(h).ok())
            } else {
                repo.head_oid().ok()
            }
        })
}

fn load_repo_config(repo: &Repository) -> ConfigSet {
    let mut cfg = ConfigSet::load(Some(repo.common_dir()));
    if repo.git_dir() != repo.common_dir() {
        let wt_cfg = repo.git_dir().join("config.worktree");
        if wt_cfg.is_file() {
            let _ = cfg.add_file(&wt_cfg, ConfigScope::Local);
        }
    }
    cfg
}

/// Return the configured `arks.history.trailer` mode (`auto`, `always`, `never`, with `off`/`false`/`no` as synonyms of `never`; default `"auto"`).
pub fn history_trailer_mode(repo: &Repository) -> String {
    let cfg = load_repo_config(repo);
    cfg.get("arks.history.trailer")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "auto".to_string())
}

/// Return whether Kinetic commits should emit the `Arks-Change-Id` trailer.
///
/// Honors `arks.history.trailer` (`never`/`off`/`false`/`no` => `false`; `auto`/`always`/unset => `true`)
/// and `.arks/policy.toml` (`kinetic.publish = false` => `false`).
pub fn should_emit_change_id_trailer(repo: &Repository) -> bool {
    let policy_root =
        crate::util::work_tree(repo).unwrap_or_else(|_| repo.common_dir().to_path_buf());
    if let Ok(Some(policy)) = arks_config::RepoPolicy::discover(&policy_root)
        && !policy.allows_kinetic_publish()
    {
        return false;
    }
    !trailer_mode_disables_trailer(&history_trailer_mode(repo))
}

/// Whether an `arks.history.trailer` value disables the trailer (`never`, or the `off`/`false`/`no`
/// synonyms).
fn trailer_mode_disables_trailer(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "never" | "off" | "false" | "no"
    )
}

/// Return the configured `arks.history.notes` mode (`auto`, `always`, `off`; default `"auto"`).
pub fn history_notes_mode(repo: &Repository) -> String {
    let cfg = load_repo_config(repo);
    cfg.get("arks.history.notes")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "auto".to_string())
}

/// Return whether Kinetic writes should mirror metadata to `refs/notes/arks/meta`.
///
/// Honors `arks.history.notes` (`off`/`false`/`none` => `false`; default `true`).
pub fn history_notes_enabled(repo: &Repository) -> bool {
    let mode = history_notes_mode(repo);
    !matches!(mode.as_str(), "off" | "false" | "none" | "0")
}

/// Return the configured `arks.history.sync` mode (`manual`, `push`, `both`, `off`; default `"manual"`).
pub fn history_sync_mode(repo: &Repository) -> String {
    let cfg = load_repo_config(repo);
    cfg.get("arks.history.sync")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "manual".to_string())
}

/// Return whether GitHub/GitLab PR bodies should embed `<!-- arks:meta {...} -->` lineage comments.
///
/// Honors `arks.history.githubPrMeta` (`off`/`false`/`none` => `false`; default `true`).
pub fn history_github_pr_meta_enabled(repo: &Repository) -> bool {
    let cfg = load_repo_config(repo);
    match cfg.get("arks.history.githubPrMeta") {
        Some(raw) => {
            let m = raw.trim().to_ascii_lowercase();
            !matches!(m.as_str(), "off" | "false" | "none" | "0")
        }
        None => true,
    }
}

/// Return `true` when repo-local Git config wires `notes.rewriteRef = refs/notes/arks/*`
/// together with `notes.rewrite.amend = true` and `notes.rewrite.rebase = true`.
pub fn is_notes_rewrite_configured(repo: &Repository) -> bool {
    let cfg = load_repo_config(repo);
    let has_ref = cfg.get_all("notes.rewriteRef").iter().any(|v| {
        let t = v.trim();
        t == "refs/notes/arks/*" || t == arks_kinetic::notes_history::HISTORY_NOTES_REF
    });
    let amend = cfg.get_bool("notes.rewrite.amend").unwrap_or(false);
    let rebase = cfg.get_bool("notes.rewrite.rebase").unwrap_or(false);
    has_ref && amend && rebase
}

/// Idempotently configure Git's native `notes.rewriteRef` and `notes.rewrite.{amend,rebase}`
/// settings in `$GIT_COMMON_DIR/config` per `git-notes(1)` so stock `git commit --amend`
/// and `git rebase` automatically carry `refs/notes/arks/*` onto rewritten commits.
pub fn configure_notes_rewrite_in_config(common_dir: &Path) -> CliResult<()> {
    let cfg_path = common_dir.join("config");
    let orig = if cfg_path.is_file() {
        fs::read_to_string(&cfg_path)?
    } else {
        String::new()
    };

    let step1 = ensure_config_kv(&orig, "notes", "rewriteRef", "refs/notes/arks/*");
    let step2 = replace_or_append_subsection_config_kv(&step1, "notes", "rewrite", "amend", "true");
    let updated =
        replace_or_append_subsection_config_kv(&step2, "notes", "rewrite", "rebase", "true");

    if updated == orig && cfg_path.is_file() {
        return Ok(());
    }
    arks_kinetic::atomic::write_atomic(&cfg_path, updated.as_bytes())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Idempotently enable automatic bidirectional notes sync (`arks.history.sync = both`)
/// and append `fetch = +refs/notes/arks/*:refs/notes/arks/*` under `[remote "<remote>"]`
/// in `$GIT_COMMON_DIR/config` without duplicating existing entries.
pub fn configure_notes_remote_fetch_spec(common_dir: &Path, remote: &str) -> CliResult<()> {
    let cfg_path = common_dir.join("config");
    let orig = if cfg_path.is_file() {
        fs::read_to_string(&cfg_path)?
    } else {
        String::new()
    };

    let step1 = replace_or_append_subsection_config_kv(&orig, "arks", "history", "sync", "both");
    let updated = ensure_subsection_config_kv(
        &step1,
        "remote",
        remote,
        "fetch",
        "+refs/notes/arks/*:refs/notes/arks/*",
    );

    if updated == orig && cfg_path.is_file() {
        return Ok(());
    }
    arks_kinetic::atomic::write_atomic(&cfg_path, updated.as_bytes())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Best-effort mirror of a commit's Kinetic envelope (and linked attestations) into
/// `refs/notes/arks/meta` whenever `arks.history.notes != off` and an envelope exists.
pub fn mirror_commit_history_note_best_effort(
    repo: &mut Repository,
    kstore: &arks_kinetic::KineticStore,
    commit_oid: &Oid,
) {
    if !history_notes_enabled(repo) {
        return;
    }
    if let Ok(Some(env)) = kstore.get_envelope(commit_oid) {
        let sig = crate::cmd::kinetic::default_signature(repo);
        let _ = arks_kinetic::notes_history::mirror_envelope_to_notes(repo, kstore, &env, sig);
    }
}

/// Execute a configured Git hook on a Kinetic boundary unless `arks.hooks = off`.
pub fn run_kinetic_hook(
    repo: &Repository,
    hook_name: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
) -> CliResult<()> {
    let cfg = load_repo_config(repo);
    if let Some(mode) = cfg.get("arks.hooks") {
        let m = mode.trim();
        if m.eq_ignore_ascii_case("off")
            || m.eq_ignore_ascii_case("false")
            || m.eq_ignore_ascii_case("none")
        {
            return Ok(());
        }
    }
    crate::cmd::hooks::run_sync_hook_with_args(repo, false, hook_name, args, stdin_data)
        .map_err(|_| CliError::Msg(format!("hook {hook_name} failed")))
}

/// Run the `commit-msg` hook (if configured and executable) on a proposed commit message,
/// returning the potentially hook-edited message. Honors `arks.hooks`.
pub fn run_commit_msg_hook(repo: &Repository, message: &str) -> CliResult<String> {
    let cfg = load_repo_config(repo);
    if let Some(mode) = cfg.get("arks.hooks") {
        let m = mode.trim();
        if m.eq_ignore_ascii_case("off")
            || m.eq_ignore_ascii_case("false")
            || m.eq_ignore_ascii_case("none")
        {
            return Ok(message.to_string());
        }
    }
    if !crate::cmd::hooks::has_executable_hook(repo, "commit-msg") {
        return Ok(message.to_string());
    }
    let msg_path = repo.git_dir().join("KINETIC_COMMIT_EDITMSG");
    fs::write(&msg_path, message.as_bytes())?;
    let path_str = msg_path.to_string_lossy().into_owned();
    let res = crate::cmd::hooks::run_sync_hook_with_args(
        repo,
        false,
        "commit-msg",
        &[path_str.as_str()],
        None,
    );
    let updated = if res.is_ok() {
        fs::read_to_string(&msg_path).unwrap_or_else(|_| message.to_string())
    } else {
        message.to_string()
    };
    let _ = fs::remove_file(&msg_path);
    res.map_err(|_| CliError::Msg("hook commit-msg failed".into()))?;
    Ok(updated)
}

/// Set or remove repo-local `transfer.hideRefs = refs/arks/` and
/// `log.excludeDecoration = refs/arks/` in `$GIT_COMMON_DIR/config`.
pub fn configure_kinetic_hide_refs(repo: &Repository, enable: bool) -> CliResult<()> {
    let cfg_path = repo.common_dir().join("config");
    let orig = if cfg_path.is_file() {
        fs::read_to_string(&cfg_path)?
    } else {
        String::new()
    };

    let updated = if enable {
        let with_transfer = ensure_config_kv(&orig, "transfer", "hideRefs", "refs/arks/");
        ensure_config_kv(&with_transfer, "log", "excludeDecoration", "refs/arks/")
    } else {
        let without_transfer = remove_config_kv(&orig, "transfer", "hideRefs", "refs/arks/");
        remove_config_kv(&without_transfer, "log", "excludeDecoration", "refs/arks/")
    };

    if updated == orig && cfg_path.is_file() {
        return Ok(());
    }
    arks_kinetic::atomic::write_atomic(&cfg_path, updated.as_bytes())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Apply the 5 repository-local Kinetic `.git/config` keys (`transfer.hideRefs`,
/// `log.excludeDecoration`, `notes.rewriteRef`, `notes.rewrite.amend`, `notes.rewrite.rebase`).
pub fn ensure_kinetic_repo_config(repo: &Repository) {
    if let Err(e) = configure_kinetic_hide_refs(repo, true) {
        eprintln!("warning: could not configure repository hideRefs for refs/arks/: {e}");
    }
    if let Err(e) = configure_notes_rewrite_in_config(repo.common_dir()) {
        eprintln!("warning: could not configure notes.rewriteRef for refs/notes/arks/*: {e}");
    }
}

/// Inspect repository remotes for mirror or wildcard push configurations that can
/// publish internal `refs/arks/*` refs when using stock `git push`.
pub fn collect_mirror_or_wildcard_push_warnings(repo: &Repository) -> Vec<String> {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let mut remotes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for entry in cfg.entries() {
        if let Some(rest) = entry.key.strip_prefix("remote.")
            && let Some((name, _)) = rest.rsplit_once('.')
        {
            remotes.insert(name.to_string());
        }
    }
    let mut warnings = Vec::new();
    for name in remotes {
        if cfg
            .get_bool(&format!("remote.{name}.mirror"))
            .unwrap_or(false)
        {
            warnings.push(format!(
                "remote `{name}` has `mirror = true`; stock `git push --mirror` publishes internal `refs/arks/*` refs (use `arks push --mirror` or negative refspecs)"
            ));
        }
        let specs = cfg.get_all(&format!("remote.{name}.push"));
        let excludes_arks = specs.iter().any(|s| {
            s.trim_start_matches('+').trim_start_matches('^') == "refs/arks/" && s.contains('^')
                || s.contains("^refs/arks")
        });
        if !excludes_arks {
            for spec in &specs {
                let lhs = spec
                    .split(':')
                    .next()
                    .unwrap_or(spec)
                    .trim_start_matches('+');
                if lhs == "refs/*" || lhs.starts_with("refs/*") {
                    warnings.push(format!(
                        "remote `{name}` has push refspec `{spec}` matching `refs/*`; stock `git push` publishes internal `refs/arks/*` refs"
                    ));
                }
            }
        }
    }
    warnings
}

/// Remove Kinetic `notes.rewriteRef` and `notes.rewrite.{amend,rebase}` entries
/// added by `ensure_kinetic_repo_config` from `$GIT_COMMON_DIR/config`.
pub fn remove_notes_rewrite_from_config(common_dir: &Path) -> CliResult<()> {
    let cfg_path = common_dir.join("config");
    if !cfg_path.is_file() {
        return Ok(());
    }
    let orig = fs::read_to_string(&cfg_path)?;
    let step1 = remove_config_kv(&orig, "notes", "rewriteRef", "refs/notes/arks/*");
    let step2 = remove_subsection_config_kv(&step1, "notes", "rewrite", "amend", "true");
    let updated = remove_subsection_config_kv(&step2, "notes", "rewrite", "rebase", "true");
    if updated == orig {
        return Ok(());
    }
    arks_kinetic::atomic::write_atomic(&cfg_path, updated.as_bytes())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Set or replace a repository-local single-valued key in `$GIT_COMMON_DIR/config`.
pub fn set_repo_config_kv(
    repo: &Repository,
    section: &str,
    key: &str,
    value: &str,
) -> CliResult<()> {
    let cfg_path = repo.common_dir().join("config");
    let orig = if cfg_path.is_file() {
        fs::read_to_string(&cfg_path)?
    } else {
        String::new()
    };
    let updated = replace_or_append_config_kv(&orig, section, key, value);
    if updated == orig && cfg_path.is_file() {
        return Ok(());
    }
    arks_kinetic::atomic::write_atomic(&cfg_path, updated.as_bytes())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

fn parse_plain_section_header(line: &str) -> Option<String> {
    match parse_section_header(line) {
        Some((sec, None)) => Some(sec),
        _ => None,
    }
}

fn parse_section_header(line: &str) -> Option<(String, Option<String>)> {
    let t = line.trim();
    if !t.starts_with('[') || !t.ends_with(']') {
        return None;
    }
    let inner = t[1..t.len() - 1].trim();
    if let Some(q_start) = inner.find('"') {
        let sec = inner[..q_start].trim();
        let rest = &inner[q_start + 1..];
        let q_end = rest.rfind('"')?;
        let sub = &rest[..q_end];
        if sec.is_empty() {
            return None;
        }
        let mut unescaped = String::with_capacity(sub.len());
        let mut chars = sub.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(next) = chars.next() {
                    unescaped.push(next);
                }
            } else {
                unescaped.push(c);
            }
        }
        Some((sec.to_ascii_lowercase(), Some(unescaped)))
    } else if inner.contains(char::is_whitespace) || inner.is_empty() {
        None
    } else {
        Some((inner.to_ascii_lowercase(), None))
    }
}

fn format_subsection_header(section: &str, subsection: &str) -> String {
    let escaped = subsection.replace('\\', "\\\\").replace('"', "\\\"");
    format!("[{section} \"{escaped}\"]")
}

fn line_matches_key(line: &str, key_lower: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('[') {
        return false;
    }
    let Some((k, _)) = t.split_once('=') else {
        return false;
    };
    k.trim().to_ascii_lowercase() == key_lower
}

fn line_matches_kv(line: &str, key_lower: &str, expected_val: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('[') {
        return false;
    }
    let Some((k, v)) = t.split_once('=') else {
        return false;
    };
    let k_norm = k.trim().to_ascii_lowercase();
    let v_norm = v.trim().trim_matches('"');
    k_norm == key_lower && v_norm == expected_val
}

fn section_end_index(lines: &[String], header_idx: usize) -> usize {
    let mut end = header_idx + 1;
    while end < lines.len() && !lines[end].trim().starts_with('[') {
        end += 1;
    }
    end
}

fn ensure_config_kv(text: &str, section: &str, key: &str, value: &str) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut current_sec: Option<String> = None;
    let mut section_header_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            current_sec = parse_plain_section_header(line);
            if current_sec.as_deref() == Some(sec_lower.as_str()) {
                section_header_idx = Some(idx);
            }
            continue;
        }
        if current_sec.as_deref() == Some(sec_lower.as_str())
            && line_matches_kv(line, &key_lower, value)
        {
            return text.to_string();
        }
    }

    let entry_line = format!("\t{key} = {value}");
    if let Some(h_idx) = section_header_idx {
        let insert_at = section_end_index(&lines, h_idx);
        lines.insert(insert_at, entry_line);
    } else {
        lines.push(format!("[{section}]"));
        lines.push(entry_line);
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn ensure_subsection_config_kv(
    text: &str,
    section: &str,
    subsection: &str,
    key: &str,
    value: &str,
) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut in_target = false;
    let mut section_header_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            in_target = matches!(
                parse_section_header(line),
                Some((ref s, Some(ref sub))) if s == &sec_lower && sub == subsection
            );
            if in_target {
                section_header_idx = Some(idx);
            }
            continue;
        }
        if in_target && line_matches_kv(line, &key_lower, value) {
            return text.to_string();
        }
    }

    let entry_line = format!("\t{key} = {value}");
    if let Some(h_idx) = section_header_idx {
        let insert_at = section_end_index(&lines, h_idx);
        lines.insert(insert_at, entry_line);
    } else {
        lines.push(format_subsection_header(section, subsection));
        lines.push(entry_line);
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn replace_or_append_subsection_config_kv(
    text: &str,
    section: &str,
    subsection: &str,
    key: &str,
    value: &str,
) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut in_target = false;
    let mut section_header_idx: Option<usize> = None;
    let mut last_key_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            in_target = matches!(
                parse_section_header(line),
                Some((ref s, Some(ref sub))) if s == &sec_lower && sub == subsection
            );
            if in_target {
                section_header_idx = Some(idx);
            }
            continue;
        }
        if in_target && line_matches_key(line, &key_lower) {
            last_key_idx = Some(idx);
        }
    }

    let entry_line = format!("\t{key} = {value}");
    if let Some(k_idx) = last_key_idx {
        if line_matches_kv(&lines[k_idx], &key_lower, value) {
            return text.to_string();
        }
        lines[k_idx] = entry_line;
    } else if let Some(h_idx) = section_header_idx {
        let insert_at = section_end_index(&lines, h_idx);
        lines.insert(insert_at, entry_line);
    } else {
        lines.push(format_subsection_header(section, subsection));
        lines.push(entry_line);
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn replace_or_append_config_kv(text: &str, section: &str, key: &str, value: &str) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut current_sec: Option<String> = None;
    let mut section_header_idx: Option<usize> = None;
    let mut last_key_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            current_sec = parse_plain_section_header(line);
            if current_sec.as_deref() == Some(sec_lower.as_str()) {
                section_header_idx = Some(idx);
            }
            continue;
        }
        if current_sec.as_deref() == Some(sec_lower.as_str()) && line_matches_key(line, &key_lower)
        {
            last_key_idx = Some(idx);
        }
    }

    let entry_line = format!("\t{key} = {value}");
    if let Some(k_idx) = last_key_idx {
        if line_matches_kv(&lines[k_idx], &key_lower, value) {
            return text.to_string();
        }
        lines[k_idx] = entry_line;
    } else if let Some(h_idx) = section_header_idx {
        let insert_at = section_end_index(&lines, h_idx);
        lines.insert(insert_at, entry_line);
    } else {
        lines.push(format!("[{section}]"));
        lines.push(entry_line);
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn remove_config_kv(text: &str, section: &str, key: &str, value: &str) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let raw_lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut current_sec: Option<String> = None;
    let mut section_start: Option<usize> = None;
    let mut removed_in_section = false;
    let mut remaining_keys_in_section = 0usize;

    let flush_empty_section =
        |kept: &mut Vec<String>, start: Option<usize>, removed: bool, remaining: usize| {
            if let Some(s_idx) = start
                && removed
                && remaining == 0
                && s_idx < kept.len()
            {
                kept.truncate(s_idx);
            }
        };

    for line in raw_lines {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            flush_empty_section(
                &mut kept,
                section_start,
                removed_in_section,
                remaining_keys_in_section,
            );
            current_sec = parse_plain_section_header(line);
            if current_sec.as_deref() == Some(sec_lower.as_str()) {
                section_start = Some(kept.len());
                removed_in_section = false;
                remaining_keys_in_section = 0;
            } else {
                section_start = None;
                removed_in_section = false;
                remaining_keys_in_section = 0;
            }
            kept.push(line.to_string());
            continue;
        }
        if current_sec.as_deref() == Some(sec_lower.as_str()) {
            if line_matches_kv(line, &key_lower, value) {
                removed_in_section = true;
                continue;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
                remaining_keys_in_section += 1;
            }
        }
        kept.push(line.to_string());
    }
    flush_empty_section(
        &mut kept,
        section_start,
        removed_in_section,
        remaining_keys_in_section,
    );

    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn remove_subsection_config_kv(
    text: &str,
    section: &str,
    subsection: &str,
    key: &str,
    value: &str,
) -> String {
    let sec_lower = section.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let raw_lines: Vec<&str> = text.lines().collect();
    let mut kept: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut in_target = false;
    let mut section_start: Option<usize> = None;
    let mut removed_in_section = false;
    let mut remaining_keys_in_section = 0usize;

    let flush_empty_section =
        |kept: &mut Vec<String>, start: Option<usize>, removed: bool, remaining: usize| {
            if let Some(s_idx) = start
                && removed
                && remaining == 0
                && s_idx < kept.len()
            {
                kept.truncate(s_idx);
            }
        };

    for line in raw_lines {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            flush_empty_section(
                &mut kept,
                section_start,
                removed_in_section,
                remaining_keys_in_section,
            );
            in_target = matches!(
                parse_section_header(line),
                Some((ref s, Some(ref sub))) if s == &sec_lower && sub == subsection
            );
            if in_target {
                section_start = Some(kept.len());
                removed_in_section = false;
                remaining_keys_in_section = 0;
            } else {
                section_start = None;
                removed_in_section = false;
                remaining_keys_in_section = 0;
            }
            kept.push(line.to_string());
            continue;
        }
        if in_target {
            if line_matches_kv(line, &key_lower, value) {
                removed_in_section = true;
                continue;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
                remaining_keys_in_section += 1;
            }
        }
        kept.push(line.to_string());
    }
    flush_empty_section(
        &mut kept,
        section_start,
        removed_in_section,
        remaining_keys_in_section,
    );

    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn strip_unc_verbatim<'a>(raw: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = raw.strip_prefix(prefix)?;
    if rest.len() >= 4
        && rest.as_bytes()[..3].eq_ignore_ascii_case(b"UNC")
        && matches!(rest.as_bytes()[3], b'\\' | b'/')
    {
        Some(&rest[4..])
    } else {
        None
    }
}

/// Format a path using forward slashes (`/`) for Git `gitdir` files and
/// cross-platform worktree reporting per `gitrepository-layout(5)`.
///
/// Strips Windows extended-length verbatim prefixes (`\\?\` and `\\?\UNC\`).
pub fn normalize_git_path(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let normalized = if let Some(rest) =
        strip_unc_verbatim(&raw, r"\\?\").or_else(|| strip_unc_verbatim(&raw, "//?/"))
    {
        format!("//{rest}")
    } else if let Some(stripped) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        stripped.to_string()
    } else {
        raw.into_owned()
    };
    normalized.replace('\\', "/")
}

fn canonicalize_abs(p: &Path) -> PathBuf {
    let resolved = fs::canonicalize(p).unwrap_or_else(|_| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(p))
                .unwrap_or_else(|_| p.to_path_buf())
        }
    });
    strip_verbatim(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(pref) => out.push(pref.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    out.components().next_back(),
                    None | Some(Component::RootDir) | Some(Component::Prefix(_))
                ) {
                    out.pop();
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

pub fn resolve_lexical_abs(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let lex = normalize_lexical(&abs);
    let mut existing = lex.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        match existing.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => existing = parent,
            _ => break,
        }
    }
    let mut base = if existing.exists() {
        canonicalize_abs(existing)
    } else {
        strip_verbatim(lex)
    };
    for seg in tail.into_iter().rev() {
        base.push(seg);
    }
    normalize_lexical(&base)
}

/// Strictly validate a named workspace ID BEFORE touching the filesystem.
///
/// Enforces `1..=64` ASCII `[A-Za-z0-9_-]` and explicitly rejects reserved
/// `"default"`, traversal (`..`, `/`, `\`), dots (`.`), colons (`:`),
/// whitespace, newlines, and control characters.
pub fn validate_workspace_id(ws_id: &str) -> CliResult<()> {
    if ws_id.eq_ignore_ascii_case("default") {
        return Err(CliError::Usage(
            "invalid workspace id `default`: `default` is reserved for the main repository workspace"
                .into(),
        ));
    }
    if ws_id.is_empty()
        || ws_id.len() > 64
        || !ws_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(CliError::Usage(format!(
            "invalid workspace id `{ws_id}`: expected 1..=64 ASCII characters matching [A-Za-z0-9_-] (cannot be `default` or contain `.`, `:`, `/`, `\\`, or whitespace)"
        )));
    }
    Ok(())
}

fn worktree_has_tracked_under(repo: &Repository, rel_posix: &str) -> bool {
    let prefix = format!("{rel_posix}/");
    if let Ok(head_oid) = repo.head_oid()
        && let Ok(raw) = repo.get_object(&head_oid)
        && let Ok(commit) = Commit::decode(&raw.payload)
        && let Ok(flat) = flatten_tree_local(repo, repo.oid_kind(), commit.tree)
        && flat
            .keys()
            .any(|p| p == rel_posix || p.starts_with(&prefix))
    {
        return true;
    }
    if let Ok(index) = read_index(repo)
        && index
            .entries
            .iter()
            .any(|e| e.path == rel_posix || e.path.starts_with(&prefix))
    {
        return true;
    }
    false
}

fn main_worktree_base(repo: &Repository) -> Option<PathBuf> {
    let common_abs = canonicalize_abs(repo.common_dir());
    if common_abs
        .file_name()
        .is_some_and(|n| n == std::ffi::OsStr::new(".git"))
        && let Some(main_wt) = common_abs.parent()
    {
        return Some(main_wt.to_path_buf());
    }
    work_tree(repo).ok().map(|wt| canonicalize_abs(&wt))
}

/// Resolve the target directory for `arks ws spawn <id>` when `--dir` is omitted.
///
/// Precedence: Git config `workspace.root` / `arks.workspace.root`, then `.arks/policy.toml`
/// `[workspace].root`, else sibling `<parent>/.arks-workspaces/<repo>/wt-<id>`.
pub fn resolve_default_workspace_dir(repo: &Repository, ws_id: &str) -> CliResult<PathBuf> {
    let cfg = ConfigSet::load(Some(repo.common_dir()));
    let cfg_root = cfg
        .get("workspace.root")
        .or_else(|| cfg.get("arks.workspace.root"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let policy_root = if cfg_root.is_none() {
        main_worktree_base(repo)
            .and_then(|base| arks_config::RepoPolicy::discover(&base).ok().flatten())
            .and_then(|p| p.workspace.root)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    if let Some(raw_root) = cfg_root.or(policy_root) {
        let candidate = PathBuf::from(&raw_root);
        let resolved_root = if candidate.is_absolute() {
            candidate
        } else if let Some(base) = main_worktree_base(repo) {
            base.join(candidate)
        } else {
            return Err(CliError::Usage(format!(
                "relative workspace.root `{raw_root}` requires a working tree"
            )));
        };
        return Ok(resolved_root.join(ws_id));
    }

    Ok(default_external_workspace_root(
        repo,
        &format!("wt-{ws_id}"),
    ))
}

/// Validate that a materialized workspace directory lives outside `.git` and does not
/// enclose any working tree; inside the main worktree, only git-ignored directories with
/// no tracked files are permitted (`#773`).
pub fn validate_external_workspace_dir(repo: &Repository, target_dir: &Path) -> CliResult<()> {
    if target_dir.as_os_str().is_empty() {
        return Err(CliError::Usage(
            "workspace directory path must not be empty".into(),
        ));
    }
    let target_abs = resolve_lexical_abs(target_dir);
    if target_abs.exists() && !target_abs.is_dir() {
        return Err(CliError::Usage(format!(
            "workspace directory `{}` already exists and is not a directory",
            target_dir.display()
        )));
    }

    let common_abs = canonicalize_abs(repo.common_dir());
    let git_abs = canonicalize_abs(repo.git_dir());
    for (label, path) in [
        ("git common directory", common_abs.clone()),
        ("git directory", git_abs),
    ] {
        if target_abs.starts_with(&path) || path.starts_with(&target_abs) {
            return Err(CliError::Usage(format!(
                "invalid workspace directory `{}`: must be outside the repository {label} (`{}`)",
                target_dir.display(),
                path.display()
            )));
        }
    }

    let mut worktrees: Vec<(&str, PathBuf)> = Vec::new();
    if common_abs
        .file_name()
        .is_some_and(|n| n == std::ffi::OsStr::new(".git"))
        && let Some(main_wt) = common_abs.parent()
    {
        worktrees.push(("main worktree", main_wt.to_path_buf()));
    }
    if let Ok(cur_wt) = work_tree(repo) {
        worktrees.push(("worktree", canonicalize_abs(&cur_wt)));
    }

    for (label, wt_path) in worktrees {
        if target_abs == wt_path || wt_path.starts_with(&target_abs) {
            return Err(CliError::Usage(format!(
                "invalid workspace directory `{}`: must not be or enclose the repository {label} (`{}`)",
                target_dir.display(),
                wt_path.display()
            )));
        }
        if let Ok(rel) = target_abs.strip_prefix(&wt_path) {
            let rel_posix = normalize_git_path(rel).trim_matches('/').to_string();
            if rel_posix.is_empty() || rel_posix == ".git" || rel_posix.starts_with(".git/") {
                return Err(CliError::Usage(format!(
                    "invalid workspace directory `{}`: must be outside `.git`",
                    target_dir.display()
                )));
            }
            let ignored = arks_kinetic::is_path_gitignored(repo, &wt_path, &rel_posix, true);
            let has_tracked = worktree_has_tracked_under(repo, &rel_posix);
            if !ignored || has_tracked {
                let reason = if has_tracked {
                    "contains tracked repository paths"
                } else {
                    "must be git-ignored or outside the repository"
                };
                return Err(CliError::Usage(format!(
                    "invalid workspace directory `{}`: {reason} ({label} `{}`)",
                    target_dir.display(),
                    wt_path.display()
                )));
            }
        }
    }
    Ok(())
}

fn validate_linked_worktree_ws_id(ws_id: &str) -> CliResult<()> {
    validate_workspace_id(ws_id)
}

/// Live Git linked-worktree metadata resolved from `$GIT_COMMON_DIR/worktrees/arks-<ws_id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedWorktreeInfo {
    pub admin_dir: PathBuf,
    pub worktree_path: PathBuf,
    pub head_oid: Option<String>,
    pub branch: Option<String>,
}

/// Return the standard linked-worktree admin directory `$GIT_COMMON_DIR/worktrees/arks-<ws_id>`.
pub fn linked_worktree_admin_dir(repo: &Repository, ws_id: &str) -> PathBuf {
    repo.common_dir()
        .join("worktrees")
        .join(format!("arks-{ws_id}"))
}

/// Inspect `$GIT_COMMON_DIR/worktrees/arks-<ws_id>` and return live linked-worktree
/// metadata if the worktree is registered and its `<ws>/.git` pointer exists on disk.
pub fn linked_worktree_info_for_workspace(
    repo: &Repository,
    ws_id: &str,
) -> Option<LinkedWorktreeInfo> {
    if validate_linked_worktree_ws_id(ws_id).is_err() {
        return None;
    }
    let admin = linked_worktree_admin_dir(repo, ws_id);
    let gitdir_file = admin.join("gitdir");
    let commondir_file = admin.join("commondir");
    let head_file = admin.join("HEAD");
    if !admin.is_dir()
        || !gitdir_file.is_file()
        || !commondir_file.is_file()
        || !head_file.is_file()
    {
        return None;
    }
    let gitdir_raw = fs::read_to_string(&gitdir_file).ok()?;
    let gitdir_target = gitdir_raw.trim();
    if gitdir_target.is_empty() {
        return None;
    }
    let target_path = PathBuf::from(gitdir_target);
    let gitfile_path = if target_path.is_absolute() {
        target_path
    } else {
        admin.join(target_path)
    };
    if !gitfile_path.is_file() {
        return None;
    }
    let worktree_path = gitfile_path.parent()?.to_path_buf();
    if !worktree_path.is_dir() {
        return None;
    }
    let head_raw = fs::read_to_string(&head_file).ok()?;
    let head_trimmed = head_raw.trim();
    let (head_oid, branch) = if let Some(sym_rest) = head_trimmed.strip_prefix("ref:") {
        let sym = sym_rest.trim();
        let resolved = repo.refs().resolve(sym).ok().map(|o| o.to_hex());
        (resolved, Some(sym.to_string()))
    } else {
        (Oid::from_hex(head_trimmed).ok().map(|o| o.to_hex()), None)
    };
    Some(LinkedWorktreeInfo {
        admin_dir: admin,
        worktree_path: canonicalize_abs(&worktree_path),
        head_oid,
        branch,
    })
}

/// Register a standard Git linked worktree under `$GIT_COMMON_DIR/worktrees/arks-<ws_id>`
/// and write `<wt_dir>/.git` plus populated `HEAD` and `index` so stock `git`, `arks`,
/// and IDEs work natively inside the workspace.
pub fn register_linked_worktree_for_workspace(
    repo: &Repository,
    ws_id: &str,
    wt_dir: &Path,
    commit_oid: &Oid,
) -> CliResult<()> {
    register_linked_worktree_for_workspace_with_profile(repo, ws_id, wt_dir, commit_oid, None)
}

/// Register a standard Git linked worktree with optional sparse profile skip-worktree bits.
pub fn register_fresh_linked_worktree_for_workspace_with_profile(
    repo: &Repository,
    ws_id: &str,
    wt_dir: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    register_linked_worktree_inner(repo, ws_id, wt_dir, commit_oid, profile, true)
}

pub fn register_linked_worktree_for_workspace_with_profile(
    repo: &Repository,
    ws_id: &str,
    wt_dir: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    register_linked_worktree_inner(repo, ws_id, wt_dir, commit_oid, profile, false)
}

fn register_linked_worktree_inner(
    repo: &Repository,
    ws_id: &str,
    wt_dir: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
    trust_fresh_worktree: bool,
) -> CliResult<()> {
    validate_linked_worktree_ws_id(ws_id)?;
    validate_external_workspace_dir(repo, wt_dir)?;
    let admin = linked_worktree_admin_dir(repo, ws_id);
    fs::create_dir_all(&admin)?;
    fs::create_dir_all(wt_dir)?;

    fs::write(admin.join("commondir"), b"../..\n")?;
    fs::write(admin.join("HEAD"), format!("{}\n", commit_oid.to_hex()))?;

    let admin_abs = canonicalize_abs(&admin);
    let gitfile = wt_dir.join(".git");
    fs::write(
        &gitfile,
        format!("gitdir: {}\n", normalize_git_path(&admin_abs)),
    )?;

    let gitfile_abs = canonicalize_abs(&gitfile);
    fs::write(
        admin.join("gitdir"),
        format!("{}\n", normalize_git_path(&gitfile_abs)),
    )?;

    sync_index_to_tree_at_with_trust(
        repo,
        Some(wt_dir),
        &admin.join("index"),
        commit_oid,
        profile,
        trust_fresh_worktree,
    )?;
    Ok(())
}

/// Remove linked worktree admin metadata under `$GIT_COMMON_DIR/worktrees/arks-<ws_id>`.
pub fn unregister_linked_worktree_for_workspace(repo: &Repository, ws_id: &str) -> CliResult<()> {
    validate_linked_worktree_ws_id(ws_id)?;
    let admin = linked_worktree_admin_dir(repo, ws_id);
    if admin.exists() {
        let _ = fs::remove_dir_all(&admin);
    }
    let worktrees_dir = repo.common_dir().join("worktrees");
    if worktrees_dir.is_dir() {
        let _ = fs::remove_dir(&worktrees_dir);
    }
    Ok(())
}

/// Compute a workspace root directory strictly OUTSIDE `.git/` for CoW/Physical
/// workspaces and sandboxes.
pub fn default_external_workspace_root(repo: &Repository, sub: &str) -> PathBuf {
    // Prefer sibling of the main repository directory (derived from common_dir when standard).
    let common_abs = strip_verbatim(
        fs::canonicalize(repo.common_dir()).unwrap_or_else(|_| repo.common_dir().to_path_buf()),
    );
    if common_abs
        .file_name()
        .is_some_and(|n| n == std::ffi::OsStr::new(".git"))
        && let Some(repo_root) = common_abs.parent()
        && let (Some(parent), Some(repo_name)) = (repo_root.parent(), repo_root.file_name())
    {
        return parent.join(".arks-workspaces").join(repo_name).join(sub);
    }
    if let Ok(wt) = work_tree(repo) {
        let wt_abs = strip_verbatim(fs::canonicalize(&wt).unwrap_or(wt));
        if let (Some(parent), Some(repo_name)) = (wt_abs.parent(), wt_abs.file_name()) {
            return parent.join(".arks-workspaces").join(repo_name).join(sub);
        }
    }
    let fallback_name = common_abs
        .parent()
        .and_then(|p| p.file_name())
        .or_else(|| common_abs.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_string());
    std::env::temp_dir()
        .join("arks-workspaces")
        .join(fallback_name)
        .join(sub)
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let raw = p.to_string_lossy();
    if let Some(rest) = strip_unc_verbatim(&raw, r"\\?\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        p
    }
}

/// Return true if `bytes` contains standard Git / K-Merge conflict markers
/// (`<<<<<<<`, `=======`, `>>>>>>>`). Binary blobs containing NUL return false.
pub fn blob_has_conflict_markers(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let mut has_open = false;
    let mut has_sep = false;
    let mut has_close = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line == b"<<<<<<<" || line.starts_with(b"<<<<<<< ") {
            has_open = true;
        } else if has_open && line == b"=======" {
            has_sep = true;
        } else if has_sep && (line == b">>>>>>>" || line.starts_with(b">>>>>>> ")) {
            has_close = true;
            break;
        }
    }
    has_open && has_sep && has_close
}

/// Filter `manifest` down to paths that remain unresolved in `tree_oid`.
///
/// A conflicted path is retained when its blob still carries conflict markers, or when
/// `old_tree_oid` is provided and the path's tree entry is unchanged from the conflicted
/// commit (preserving binary/mode/delete conflicts across message-only amends).
/// Returns `None` if all conflicted paths have been cleanly resolved.
pub fn retain_unresolved_conflict_manifest(
    repo: &Repository,
    tree_oid: &Oid,
    old_tree_oid: Option<&Oid>,
    manifest: &ConflictManifest,
) -> CliResult<Option<ConflictManifest>> {
    if old_tree_oid == Some(tree_oid) && !manifest.is_empty() {
        return Ok(Some(manifest.clone()));
    }
    let flat = flatten_tree_local(repo, repo.oid_kind(), *tree_oid)?;
    let old_flat = match old_tree_oid {
        Some(oid) => flatten_tree_local(repo, repo.oid_kind(), *oid).ok(),
        None => None,
    };
    let mut remaining = Vec::new();
    for pc in &manifest.paths {
        let cur_entry = flat.get(&pc.path).copied();
        let unchanged = old_flat
            .as_ref()
            .is_some_and(|of| of.get(&pc.path).copied() == cur_entry);
        let has_markers = match cur_entry {
            Some((mode, oid)) if mode != TreeMode::Gitlink => {
                repo.get_object(&oid).ok().is_some_and(|obj| {
                    obj.kind == ObjectKind::Blob && blob_has_conflict_markers(&obj.payload)
                })
            }
            _ => false,
        };
        if has_markers || unchanged {
            remaining.push(pc.clone());
        }
    }
    if remaining.is_empty() {
        Ok(None)
    } else {
        Ok(Some(ConflictManifest {
            root_tree_expr: manifest.root_tree_expr.clone(),
            paths: remaining,
        }))
    }
}

/// Create a Kinetic commit, honoring `commit.gpgsign` when configured in repo/global config.
///
/// When `commit.gpgsign` is enabled, signs the exact encoded commit payload (including any
/// `Arks-Change-Id` trailer) via `crate::cmd::sign::sign_commit` and stores the resulting
/// `gpgsig` armor through `KineticStore::create_kinetic_commit_signed`.
pub fn create_kinetic_commit_honoring_gpgsign(
    repo: &mut Repository,
    kstore: &arks_kinetic::KineticStore,
    spec: arks_kinetic::KineticCommitSpec,
    prior_had_gpgsig: Option<(&Oid, bool)>,
) -> CliResult<(Oid, arks_kinetic::KineticEnvelope)> {
    let (want_sign, key_override) = crate::cmd::sign::want_sign_commit(&[], repo)?;
    let gpgsig = if want_sign {
        let final_message = if spec.emit_change_id_trailer {
            arks_kinetic::upsert_change_id_trailer(&spec.message, spec.change_uid)
        } else {
            spec.message.clone()
        };
        let mut commit = Commit {
            tree: spec.tree_oid,
            parents: spec.parents.clone(),
            author: spec.author.clone(),
            committer: spec.committer.clone(),
            gpgsig: None,
            message: final_message,
        };
        crate::cmd::sign::sign_commit(repo, &mut commit, key_override.as_deref())?;
        commit.gpgsig
    } else {
        if let Some((old_oid, true)) = prior_had_gpgsig {
            let hex = old_oid.to_hex();
            eprintln!(
                "note: rewritten commit {} dropped its previous gpgsig (enable `commit.gpgsign = true` to re-sign automatically)",
                &hex[..8.min(hex.len())]
            );
        }
        None
    };

    kstore
        .create_kinetic_commit_signed(repo, spec, gpgsig)
        .map_err(|e| CliError::Msg(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn init_minimal_repo(root: &Path) -> Repository {
        let git_dir = root.join(".git");
        fs::create_dir_all(git_dir.join("objects")).expect("mkdir objects");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("mkdir refs/heads");
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("write HEAD");
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .expect("write config");
        Repository::open(&git_dir).expect("open minimal repo")
    }

    #[test]
    fn validate_workspace_id_enforces_strict_charset_and_rejects_reserved() {
        assert!(validate_workspace_id("agent-w1").is_ok());
        assert!(validate_workspace_id("A_z-09").is_ok());
        assert!(validate_workspace_id(&"a".repeat(64)).is_ok());

        for bad in [
            "",
            "default",
            "DEFAULT",
            "Default",
            ".",
            "..",
            "../escape",
            "a/b",
            r"a\b",
            "a.b",
            "a:b",
            "with space",
            "with\nnewline",
            "with\ttab",
            "with\0nul",
            "café",
            &"x".repeat(65),
        ] {
            assert!(
                validate_workspace_id(bad).is_err(),
                "expected `{bad:?}` to be rejected"
            );
        }
    }

    #[test]
    fn normalize_git_path_and_strip_verbatim_handle_windows_drive_and_unc() {
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\C:\work\repo")),
            PathBuf::from(r"C:\work\repo")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\UNC\filesrv\share\repo")),
            PathBuf::from(r"\\filesrv\share\repo")
        );
        assert_eq!(
            strip_verbatim(PathBuf::from(r"\\?\unc\filesrv\share\repo")),
            PathBuf::from(r"\\filesrv\share\repo")
        );
        assert_eq!(
            normalize_git_path(Path::new(r"\\?\C:\work\repo")),
            "C:/work/repo"
        );
        assert_eq!(
            normalize_git_path(Path::new(r"\\?\UNC\filesrv\share\repo")),
            "//filesrv/share/repo"
        );
        assert_eq!(
            normalize_git_path(Path::new("//?/UNC/filesrv/share/repo")),
            "//filesrv/share/repo"
        );
    }

    #[test]
    fn linked_worktree_info_resolves_relative_gitdir_against_admin_dir() {
        let dir = TempDir::new().expect("tempdir");
        let main_root = dir.path().join("main-repo");
        fs::create_dir_all(&main_root).expect("mkdir main");
        let repo = init_minimal_repo(&main_root);

        let wt_dir = dir.path().join("rel-wt");
        fs::create_dir_all(&wt_dir).expect("mkdir wt");
        let admin = linked_worktree_admin_dir(&repo, "rel-w1");
        fs::create_dir_all(&admin).expect("mkdir admin");
        fs::write(admin.join("commondir"), b"../..\n").expect("write commondir");
        let head_hex = "1111111111111111111111111111111111111111";
        fs::write(admin.join("HEAD"), format!("{head_hex}\n")).expect("write HEAD");
        fs::write(
            wt_dir.join(".git"),
            "gitdir: ../main-repo/.git/worktrees/arks-rel-w1\n",
        )
        .expect("write wt .git");
        // Relative gitdir from `.git/worktrees/arks-rel-w1` to `../../../../rel-wt/.git`.
        fs::write(admin.join("gitdir"), "../../../../rel-wt/.git\n")
            .expect("write relative gitdir");

        let info = linked_worktree_info_for_workspace(&repo, "rel-w1")
            .expect("must resolve relative gitdir against admin dir");
        assert_eq!(info.worktree_path, canonicalize_abs(&wt_dir));
        assert_eq!(info.head_oid.as_deref(), Some(head_hex));
    }

    #[test]
    fn validate_external_workspace_dir_rejects_git_and_main_worktree_overlap() {
        let dir = TempDir::new().expect("tempdir");
        let main_root = dir.path().join("main-repo");
        fs::create_dir_all(&main_root).expect("mkdir main");
        let repo = init_minimal_repo(&main_root);

        assert!(validate_external_workspace_dir(&repo, &main_root.join(".git/sub")).is_err());
        assert!(validate_external_workspace_dir(&repo, &main_root.join("nested-wt")).is_err());
        assert!(validate_external_workspace_dir(&repo, &main_root).is_err());
        assert!(validate_external_workspace_dir(&repo, dir.path()).is_err());
        assert!(validate_external_workspace_dir(&repo, &dir.path().join("outside-wt")).is_ok());

        // Git-ignored path inside the main worktree is allowed (#773).
        fs::write(main_root.join(".gitignore"), ".claude/\n").expect("write gitignore");
        assert!(
            validate_external_workspace_dir(&repo, &main_root.join(".claude/worktrees/d1")).is_ok()
        );
    }
}
