//! Colocated Git ↔ Kinetic synchronization, modal-state guards, hooks, linked
//! worktree registration, and repository-local hideRefs configuration.
//!
//! Ensures stock `git` and `arks` Kinetic operations interoperate losslessly on
//! the same repository without index/HEAD drift, dangling refs, or leaked sidecar refs.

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
use arks_repo::{GitDirKind, Repository};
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
    if repo.kind() == GitDirKind::Bare {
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
    let raw = repo.get_object(commit_oid)?;
    let commit = Commit::decode(&raw.payload)?;
    let oid_kind = repo.oid_kind();
    let flat = flatten_tree_local(repo, oid_kind, commit.tree)?;

    let existing_index = Index::read_path(index_path, oid_kind).ok();
    let index_mtime_sec = fs::metadata(index_path)
        .ok()
        .map(|m| file_times(&m).2)
        .unwrap_or(0);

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
                            && ex.ctime_sec == cs
                            && ex.ctime_nsec == cn
                            && ex.mtime_sec == ms
                            && ex.mtime_nsec == mn
                            && ex.dev == d
                            && ex.ino == i
                            && ex.uid == u
                            && ex.gid == g
                            && ex.size == sz
                    });

                    if cached_stat_clean || worktree_file_matches_oid(repo, &full, mode, &oid) {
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
    } else {
        index.write_path(index_path, oid_kind)?;
    }
    Ok(())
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
    if let Some(ref_name) = branch_to_advance {
        repo.refs_mut().update(ref_name, target_commit, None)?;
        let already_sym = matches!(
            repo.head_target(),
            Ok(RefTarget::Symbolic(ref cur)) if cur == ref_name
        );
        if !already_sym {
            repo.refs_mut().set_symbolic("HEAD", ref_name)?;
        }
    } else {
        repo.refs_mut().update("HEAD", target_commit, None)?;
    }
    sync_index_to_tree(repo, target_commit)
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
            repo.refs_mut().update(&ref_name, &new_oid, None)?;
            view.refs
                .insert(ref_name.clone(), RefState::Resolved(new_oid.to_hex()));
            moved.push(ref_name);
        }
    }
    Ok(moved)
}

/// Fail closed if a classic modal Git state (merge, rebase, cherry-pick, revert, bisect)
/// or unmerged index stages (`1`/`2`/`3`) are active in `repo`.
pub fn guard_no_modal_git_state(repo: &Repository) -> CliResult<()> {
    let git_dir = repo.git_dir();
    let modal_checks: &[(&str, &str, &str, bool)] = &[
        ("MERGE_HEAD", "merge", "merge --abort", true),
        ("REBASE_HEAD", "rebase", "rebase --abort", true),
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

/// Return sorted unique paths in `.git/index` carrying unmerged stages (`stage() != 0`).
pub fn list_classic_unmerged_paths(repo: &Repository) -> Vec<String> {
    let Ok(index) = read_index(repo) else {
        return Vec::new();
    };
    let mut paths = BTreeSet::new();
    for entry in &index.entries {
        if entry.stage() != 0 {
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
/// isolated from the main working tree (`"default"` vs `"wt:<worktree_name>"`).
pub fn workspace_id_for_repo(repo: &Repository) -> String {
    if repo.git_dir() == repo.common_dir() {
        return "default".to_string();
    }
    match repo.git_dir().file_name().and_then(|n| n.to_str()) {
        Some(name) if !name.is_empty() => format!("wt:{name}"),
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

/// Return the configured `arks.history.trailer` mode (`auto`, `always`, `never`; default `"auto"`).
pub fn history_trailer_mode(repo: &Repository) -> String {
    let cfg = load_repo_config(repo);
    cfg.get("arks.history.trailer")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "auto".to_string())
}

/// Return whether Kinetic commits should emit the `Arks-Change-Id` trailer.
///
/// Honors `arks.history.trailer` (`never` => `false`; `auto`/`always`/unset => `true`).
pub fn should_emit_change_id_trailer(repo: &Repository) -> bool {
    !history_trailer_mode(repo).eq_ignore_ascii_case("never")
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
    res?;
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
            if let Some(s_idx) = start {
                if removed && remaining == 0 && s_idx < kept.len() {
                    kept.truncate(s_idx);
                }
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
pub fn register_linked_worktree_for_workspace_with_profile(
    repo: &Repository,
    ws_id: &str,
    wt_dir: &Path,
    commit_oid: &Oid,
    profile: Option<&SparseProfile>,
) -> CliResult<()> {
    let common = repo.common_dir();
    let admin = common.join("worktrees").join(format!("arks-{ws_id}"));
    fs::create_dir_all(&admin)?;
    fs::create_dir_all(wt_dir)?;

    fs::write(admin.join("commondir"), b"../..\n")?;
    fs::write(admin.join("HEAD"), format!("{}\n", commit_oid.to_hex()))?;

    let admin_abs = strip_verbatim(fs::canonicalize(&admin).unwrap_or_else(|_| admin.clone()));
    let gitfile = wt_dir.join(".git");
    fs::write(&gitfile, format!("gitdir: {}\n", admin_abs.display()))?;

    let gitfile_abs = strip_verbatim(fs::canonicalize(&gitfile).unwrap_or(gitfile));
    fs::write(admin.join("gitdir"), format!("{}\n", gitfile_abs.display()))?;

    sync_index_to_tree_at(
        repo,
        Some(wt_dir),
        &admin.join("index"),
        commit_oid,
        profile,
    )?;
    Ok(())
}

/// Remove linked worktree admin metadata under `$GIT_COMMON_DIR/worktrees/arks-<ws_id>`.
pub fn unregister_linked_worktree_for_workspace(repo: &Repository, ws_id: &str) -> CliResult<()> {
    let admin = repo
        .common_dir()
        .join("worktrees")
        .join(format!("arks-{ws_id}"));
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
    {
        if let Some(repo_root) = common_abs.parent() {
            if let (Some(parent), Some(repo_name)) = (repo_root.parent(), repo_root.file_name()) {
                return parent.join(".arks-workspaces").join(repo_name).join(sub);
            }
        }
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
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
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
