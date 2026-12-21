//! `arks ws spawn|exec|list|remove` and `arks clone --profile <name>`:
//! 3-Tier Virtual Workspaces (Tier 1A In-Memory, Tier 1B CoW + Sparse Profiles,
//! Tier 2 optional `arks-vfs`, Tier 3 Merkle `dirstate-v2`).
//!
//! OD-1: `arks ws spawn` enables Kinetic mode by default.

use crate::cmd::kinetic::{
    colocated, default_actor, default_signature, load_view_and_dag, resolve_single_rev,
    wants_help_flag,
    ws_submodules::{self, SubmoduleSpawnMode, SubmoduleSpawnOutcome},
};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_hash::ObjectFormat;
use arks_kinetic::{
    DirstateV2, InMemoryWorkspace, KineticStore, SparseProfile, WorkspaceRecord, WorkspaceTier,
    WorkspaceView, list_workspace_records, load_workspace_record, materialize_sparse_cone,
    remove_workspace_record, save_workspace_record, spawn_in_memory_workspace,
};
use arks_object::TreeMode;
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const WORKSPACE_HELP: &str = "\
Usage: arks workspace <spawn|exec|list|remove|scan|mount|unmount|vfs-probe> [<args>]
       arks ws <spawn|exec|list|remove|scan|mount|unmount|vfs-probe> [<args>]

Manage isolated parallel workspaces sharing one `.git` object store
(also `arks kinetic workspace` / `arks kinetic ws`).
Materialized tiers (`--cow`, `--physical`, `--colocate`) always register
a stock-Git linked worktree (`colocated: true`, visible in `git worktree list`).

Subcommands:
  spawn     <id> [--colocate] [--in-memory|--cow|--vfs|--physical] [--from <rev>] [--profile <name>] [--dir <path>] [--share-cache[=<paths>]] [--recurse-submodules] [--submodules <none|init|share>] [--json]
  exec      <id> [--read <p> | --write <p> --content <s> | --delete <p> | --diff | --commit -m <msg> [--allow-empty-message] [--no-verify|-n]] [--json]
  list     [--json]
  remove    <id> [--keep-files] [--force|-f] [--json] (alias: rm)
  scan      <id> [--dirty <dir1,dir2>] [--json]
  mount     <id> <mountpoint> [--backend auto|fuse|nfs] [--probe-only] [--json]
  unmount   <mountpoint> [--json]              (alias: umount)
  vfs-probe [--path <dir>] [--json]
            (clones a transient probe file; see `arks ws vfs-probe -h`)

Configuration:
  `workspace.root` / `arks.workspace.root` (Git config) or `[workspace] root` (`.arks/policy.toml`)
  sets the default parent directory when `--dir` is omitted; git-ignored paths inside
  the main worktree containing no tracked files are allowed. `--share-cache` binds shared
  cache symlinks (excluded from `lane`/`sandbox` commits and registered in `info/exclude`).";

pub fn cmd_ws(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{WORKSPACE_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{WORKSPACE_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "spawn" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks workspace spawn <id> [--colocate] [--in-memory|--cow|--vfs|--physical] [--from <rev>] [--profile <name>] [--dir <path>] [--share-cache[=<paths>]] [--recurse-submodules] [--submodules <none|init|share>] [--json]\n\n\
                     Spawn a new isolated workspace (auto-enables Kinetic mode if not already active).\n\
                     `--cow`, `--physical`, and `--colocate` always register a stock-Git linked worktree (`colocated: true`, visible in `git worktree list`).\n\
                     `--recurse-submodules` (`--submodules=init`) or `--submodules=share` populates initialized submodules (`--submodules=share` reuses primary `.git/modules` objects via `alternates`); override default via `.arks/policy.toml` `[workspace] submodules`.\n\
                     When `--dir` is omitted, resolves `workspace.root` / `arks.workspace.root` -> `[workspace] root` in `.arks/policy.toml` -> sibling `.arks-workspaces`; `--dir` inside the main worktree is permitted when git-ignored with no tracked files."
                );
                return Ok(());
            }
            cmd_ws_spawn(rest)
        }
        "exec" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks workspace exec <id> [--read <p> | --write <p> --content <s> | --delete <p> | --diff | --commit -m <msg> [--allow-empty-message] [--no-verify|-n]] [--json]\n\n\
                     Read, write, diff, or commit files inside a spawned workspace.\n\
                     `--commit` runs the `pre-commit`, `prepare-commit-msg`, `commit-msg`, and `post-commit` hooks as `arks lane commit` does (`--no-verify` skips them) and refuses an empty `-m` message unless `--allow-empty-message` is given."
                );
                return Ok(());
            }
            cmd_ws_exec(rest)
        }
        "list" | "ls" => {
            if wants_help_flag(rest) {
                println!("Usage: arks workspace list [--json]");
                return Ok(());
            }
            cmd_ws_list(rest)
        }
        "remove" | "rm" => {
            if wants_help_flag(rest) {
                println!("Usage: arks workspace remove <id> [--keep-files] [--json]");
                return Ok(());
            }
            cmd_ws_remove(rest)
        }
        "scan" => {
            if wants_help_flag(rest) {
                println!("Usage: arks workspace scan <id> [--dirty <dir1,dir2>] [--json]");
                return Ok(());
            }
            cmd_ws_scan(rest)
        }
        "mount" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks workspace mount <id> <mountpoint> [--backend auto|fuse|nfs] [--probe-only] [--json]\n\n\
                     Mount a Tier 2 virtual workspace projection via Linux /dev/fuse or zero-install loopback NFSv3 (requires `--features vfs`)."
                );
                return Ok(());
            }
            cmd_ws_mount(rest)
        }
        "unmount" | "umount" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks workspace unmount <mountpoint> [--json]\n\n\
                     Unmount a Tier 2 virtual workspace mountpoint (requires `--features vfs`)."
                );
                return Ok(());
            }
            cmd_ws_unmount(rest)
        }
        "vfs-probe" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks workspace vfs-probe [--path <dir>] [--json]\n\n\
                     Report honest host OS CoW, VFS mount, and native FS-watcher capabilities.\n\
                     `cow_reflink_supported` comes from a real clone of a temporary file from the\n\
                     current worktree (or the current directory outside a repository) into the\n\
                     directory `ws spawn --cow` uses by default, or into `--path <dir>`; a missing\n\
                     directory is probed at its nearest existing ancestor.\n\n\
                     The probe changes no tracked content, index, ref, or object. Its two temporary\n\
                     files (one per directory) are unnamed on Linux, so nothing appears there; where\n\
                     the filesystem lacks O_TMPFILE they are named instead and removed afterwards,\n\
                     and can be left behind if the process is killed mid-probe. On Windows they are\n\
                     named and deleted by the OS when closed, even if the process is killed. On\n\
                     macOS they are named, removed afterwards, and can be left behind if the process\n\
                     is killed mid-probe.\n\
                     When the probe cannot run, the field is false and a `warning:` line on stderr\n\
                     gives the reason."
                );
                return Ok(());
            }
            cmd_ws_vfs_probe(rest)
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks workspace` subcommand `{other}` (expected spawn|exec|list|remove|scan|mount|unmount|vfs-probe)"
        ))),
    }
}

/// Refuse a materialized workspace target that exists and is not empty (#984), as
/// `git worktree add <path>` does (`fatal: '<path>' already exists`). A directory that
/// cannot be listed counts as not empty, so nothing is written into it.
///
/// Cite: <https://git-scm.com/docs/git-worktree>.
fn refuse_non_empty_target_dir(target_dir: &Path) -> CliResult<()> {
    if !target_dir.exists() {
        return Ok(());
    }
    let is_empty = fs::read_dir(target_dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false);
    if is_empty {
        return Ok(());
    }
    Err(CliError::Msg(format!(
        "workspace directory `{}` already exists and is not empty; choose a new or empty directory (nothing was written)",
        target_dir.display()
    )))
}

fn cmd_ws_spawn(args: &[String]) -> CliResult<()> {
    let mut ws_id: Option<String> = None;
    let mut tier_override: Option<WorkspaceTier> = None;
    let mut colocate = false;
    let mut from_expr: Option<String> = None;
    let mut profile_name: Option<String> = None;
    let mut dir_override: Option<PathBuf> = None;
    let mut share_cache_cfg: Option<arks_kinetic::cow_ws::ShareCacheConfig> = None;
    let mut sub_mode_cli: Option<SubmoduleSpawnMode> = None;
    let mut recurse_submodules = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--colocate" => {
                colocate = true;
                i += 1;
            }
            "--in-memory" | "--mem" => {
                tier_override = Some(WorkspaceTier::InMemory);
                i += 1;
            }
            "--cow" => {
                tier_override = Some(WorkspaceTier::Cow);
                i += 1;
            }
            "--vfs" => {
                tier_override = Some(WorkspaceTier::Vfs);
                i += 1;
            }
            "--physical" => {
                tier_override = Some(WorkspaceTier::Physical);
                i += 1;
            }
            "--from" => {
                if i + 1 >= args.len() {
                    return Err(CliError::Usage(
                        "option `--from` requires a revision value".into(),
                    ));
                }
                from_expr = Some(args[i + 1].clone());
                i += 2;
            }
            "--share-cache" => {
                share_cache_cfg = Some(arks_kinetic::cow_ws::ShareCacheConfig::default_enabled());
                i += 1;
            }
            other if other.starts_with("--share-cache=") => {
                let raw = other.trim_start_matches("--share-cache=");
                let paths: Vec<String> = raw.split(',').map(|s| s.trim().to_string()).collect();
                if paths.is_empty() || paths.iter().any(|p| p.is_empty()) {
                    return Err(CliError::Usage(format!(
                        "invalid `--share-cache` path list `{raw}`"
                    )));
                }
                let cfg = arks_kinetic::cow_ws::ShareCacheConfig::with_paths(paths)
                    .map_err(|e| CliError::Usage(e.to_string()))?;
                share_cache_cfg = Some(cfg);
                i += 1;
            }
            "--profile" => {
                if i + 1 >= args.len() {
                    return Err(CliError::Usage(
                        "option `--profile` requires a profile name".into(),
                    ));
                }
                profile_name = Some(args[i + 1].clone());
                i += 2;
            }
            "--dir" => {
                if i + 1 >= args.len() {
                    return Err(CliError::Usage(
                        "option `--dir` requires a directory path".into(),
                    ));
                }
                dir_override = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--recurse-submodules" => {
                recurse_submodules = true;
                i += 1;
            }
            "--submodules" => {
                if i + 1 >= args.len() {
                    return Err(CliError::Usage(
                        "option `--submodules` requires `none`, `init`, or `share`".into(),
                    ));
                }
                sub_mode_cli = Some(SubmoduleSpawnMode::parse(&args[i + 1])?);
                i += 2;
            }
            other if other.starts_with("--submodules=") => {
                let raw = other.trim_start_matches("--submodules=");
                sub_mode_cli = Some(SubmoduleSpawnMode::parse(raw)?);
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if other.starts_with("--from=") => {
                from_expr = Some(other.trim_start_matches("--from=").to_string());
                i += 1;
            }
            other if other.starts_with("--profile=") => {
                profile_name = Some(other.trim_start_matches("--profile=").to_string());
                i += 1;
            }
            other if other.starts_with("--dir=") => {
                dir_override = Some(PathBuf::from(other.trim_start_matches("--dir=")));
                i += 1;
            }
            s if !s.starts_with('-') && ws_id.is_none() => {
                ws_id = Some(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unknown argument `{other}` for `arks workspace spawn`"
                )));
            }
        }
    }

    let tier = match (colocate, tier_override) {
        (true, Some(WorkspaceTier::InMemory) | Some(WorkspaceTier::Vfs)) => {
            return Err(CliError::Usage(
                "--colocate requires a materialized filesystem workspace (--physical or --cow)"
                    .into(),
            ));
        }
        (true, Some(t)) => t,
        (true, None) => WorkspaceTier::Cow,
        (false, Some(t)) => t,
        (false, None) => WorkspaceTier::InMemory,
    };

    if share_cache_cfg.is_some() && !matches!(tier, WorkspaceTier::Cow | WorkspaceTier::Physical) {
        return Err(CliError::Usage(
            "`--share-cache` requires a materialized `--cow` or `--physical` workspace".into(),
        ));
    }

    let ws_id =
        ws_id.ok_or_else(|| CliError::Usage("usage: arks ws spawn <workspace-id> ...".into()))?;
    colocated::validate_workspace_id(&ws_id)?;
    colocated::preflight_mutation("workspace spawn")?;
    let started = Instant::now();

    // OD-1: `arks ws spawn` defaults Kinetic mode ON — validate uniqueness and target paths
    // strictly BEFORE enabling Kinetic or creating any workspace directories.
    let repo = open_repo()?;
    let policy_sub_mode = work_tree(&repo)
        .ok()
        .and_then(|wt| arks_config::RepoPolicy::discover(&wt).ok().flatten())
        .and_then(|pol| pol.workspace.submodules)
        .map(|s| SubmoduleSpawnMode::parse(&s))
        .transpose()?
        .unwrap_or(SubmoduleSpawnMode::None);
    let sub_mode = sub_mode_cli.unwrap_or(if recurse_submodules {
        SubmoduleSpawnMode::Init
    } else {
        policy_sub_mode
    });
    if sub_mode != SubmoduleSpawnMode::None
        && !matches!(tier, WorkspaceTier::Cow | WorkspaceTier::Physical)
    {
        return Err(CliError::Usage(
            "`--recurse-submodules` / `--submodules` require a materialized `--cow` or `--physical` workspace".into(),
        ));
    }
    let resolved_target_dir = if matches!(tier, WorkspaceTier::Cow | WorkspaceTier::Physical) {
        let dir = match dir_override.clone() {
            Some(d) => d,
            None => colocated::resolve_default_workspace_dir(&repo, &ws_id)?,
        };
        colocated::validate_external_workspace_dir(&repo, &dir)?;
        refuse_non_empty_target_dir(&dir)?;
        Some(dir)
    } else {
        if let Some(ref dir) = dir_override {
            colocated::validate_external_workspace_dir(&repo, dir)?;
        }
        None
    };

    let _ws_lock =
        arks_kinetic::acquire_workspace_lock(repo.common_dir(), &ws_id, "workspace spawn")
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let existing_rec = load_workspace_record(repo.common_dir(), &ws_id).ok();
    if let Some(rec) = existing_rec.as_ref()
        && workspace_worktree_missing(&repo, rec)
    {
        // Stale entry (#951): keep it, and name the command that clears it.
        return Err(CliError::Msg(format!(
            "workspace `{ws_id}` already exists but its worktree is missing (stale entry, e.g. after `git worktree remove`); clear it with `arks ws remove {ws_id}`, then spawn again, or choose a different workspace id"
        )));
    }
    if existing_rec.is_some() || colocated::linked_worktree_admin_dir(&repo, &ws_id).exists() {
        return Err(CliError::Msg(format!(
            "workspace `{ws_id}` already exists; remove it first (`arks ws remove {ws_id}`) or choose a different workspace id"
        )));
    }
    if let Some(ref dir) = resolved_target_dir {
        refuse_non_empty_target_dir(dir)?;
    }

    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let was_enabled = arks_kinetic::is_kinetic_enabled(repo.common_dir());
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = kstore.reconcile_external_git(&repo, &cur_ws);
    if !was_enabled {
        colocated::ensure_kinetic_repo_config(&repo);
    }
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;

    let base_oid = if let Some(expr) = from_expr {
        resolve_single_rev(&expr, &repo, &kstore, &dag, &view)?
    } else if let Some(wc) = colocated::current_wc_oid_for_repo(&repo, &view) {
        wc
    } else if let Ok(h) = repo.head_oid() {
        h
    } else {
        return Err(CliError::Msg(
            "cannot spawn workspace on an unborn repository without commits".into(),
        ));
    };

    let mut bound_shared_cache: Vec<String> = Vec::new();
    let mut sub_outcome = SubmoduleSpawnOutcome::default();
    let (rec, files_materialized) = match tier {
        WorkspaceTier::InMemory => {
            let rec = spawn_in_memory_workspace(&repo, &ws_id, base_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            (rec, 0usize)
        }
        WorkspaceTier::Cow | WorkspaceTier::Physical => {
            let profile = match profile_name.as_deref() {
                Some(pname) => Some(
                    SparseProfile::load_resolved_from_tree(&repo, &base_oid, pname)
                        .or_else(|_| {
                            work_tree(&repo)
                                .map_err(|e| {
                                    arks_kinetic::KineticError::InvalidFormat(e.to_string())
                                })
                                .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, pname))
                        })
                        .map_err(|e| CliError::Msg(e.to_string()))?,
                ),
                None => None,
            };

            let target_dir = resolved_target_dir.unwrap_or_else(|| {
                colocated::default_external_workspace_root(&repo, &format!("wt-{ws_id}"))
            });
            colocated::validate_external_workspace_dir(&repo, &target_dir)?;
            let cow_src = if tier == WorkspaceTier::Cow {
                work_tree(&repo).ok().filter(|p| p.is_dir())
            } else {
                None
            };
            let written = materialize_sparse_cone(
                &repo,
                &base_oid,
                &target_dir,
                profile.as_ref(),
                cow_src.as_deref(),
                clone_cow_helper,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;

            // Register standard Git linked worktree metadata so stock `git`, `arks`, and IDEs
            // operate natively inside the spawned workspace. Skip redundant SHA-1 verification
            // against source files since `target_dir` was just materialized from `base_oid`.
            colocated::register_fresh_linked_worktree_for_workspace_with_profile(
                &repo,
                &ws_id,
                &target_dir,
                &base_oid,
                profile.as_ref(),
            )?;
            // Without a profile, the workspace follows the sparse patterns of
            // the checkout it is spawned from, as `git worktree add` (#981).
            if profile.is_none() {
                crate::cmd::sparse_checkout::inherit_sparsity(&repo, &target_dir)?;
            }

            if sub_mode != SubmoduleSpawnMode::None {
                sub_outcome = ws_submodules::materialize_workspace_submodules(
                    &repo,
                    &ws_id,
                    &base_oid,
                    &target_dir,
                    profile.as_ref(),
                    tier,
                    sub_mode,
                    clone_cow_helper,
                )?;
            }

            // Pre-warm Merkle dirstate-v2 eagerly for small or narrow sparse-profile workspaces
            // so an immediate `arks ws scan --dirty` stays O(changed). For large monorepo
            // checkouts (> 512 files), defer full-tree SHA-256 hashing until the first `ws scan`
            // or snapshot so `ws spawn` does not re-read every freshly materialized file.
            const EAGER_DIRSTATE_MAX_FILES: usize = 512;
            if written <= EAGER_DIRSTATE_MAX_FILES
                && let Ok((ds, _)) = DirstateV2::build_full(&target_dir)
            {
                let _ = ds.save(repo.common_dir(), &ws_id);
            }

            let wt_path = colocated::linked_worktree_info_for_workspace(&repo, &ws_id)
                .map(|info| colocated::normalize_git_path(&info.worktree_path))
                .unwrap_or_else(|| colocated::normalize_git_path(&target_dir));

            if let Some(ref sc_cfg) = share_cache_cfg {
                let eff = sc_cfg
                    .effective_paths(profile.as_ref())
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                let primary_wt = work_tree(&repo).ok();
                match arks_kinetic::cow_ws::bind_shared_cache(
                    repo.common_dir(),
                    primary_wt.as_deref(),
                    &target_dir,
                    &eff,
                ) {
                    Ok(bound) => {
                        let cache_root =
                            arks_kinetic::cow_ws::shared_cache_root_for_repo(repo.common_dir())
                                .map_err(|e| CliError::Msg(e.to_string()))?;
                        arks_kinetic::cow_ws::save_workspace_share_cache(
                            repo.common_dir(),
                            &ws_id,
                            &bound,
                            &cache_root,
                        )
                        .map_err(|e| CliError::Msg(e.to_string()))?;
                        let _ =
                            arks_kinetic::register_managed_info_excludes(repo.common_dir(), &bound);
                        bound_shared_cache = bound;
                    }
                    Err(e) => {
                        let _ = colocated::unregister_linked_worktree_for_workspace(&repo, &ws_id);
                        let _ = fs::remove_dir_all(&target_dir);
                        return Err(CliError::Msg(e.to_string()));
                    }
                }
            }

            let rec = WorkspaceRecord {
                workspace_id: ws_id.clone(),
                tier,
                base_commit_oid: base_oid.to_hex(),
                current_commit_oid: base_oid.to_hex(),
                profile: profile_name.clone(),
                root_path: Some(wt_path),
                created_at_ms: arks_kinetic::atomic::now_ms(),
                in_memory: None,
            };
            save_workspace_record(repo.common_dir(), &rec)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            (rec, written)
        }
        WorkspaceTier::Vfs => {
            // Virtual lazy projection backed by InMemoryWorkspace overlay (zero upfront checkout!).
            let mem = InMemoryWorkspace::spawn(&repo, &ws_id, base_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            let rec = WorkspaceRecord {
                workspace_id: ws_id.clone(),
                tier: WorkspaceTier::Vfs,
                base_commit_oid: base_oid.to_hex(),
                current_commit_oid: base_oid.to_hex(),
                profile: profile_name.clone(),
                root_path: dir_override.map(|p| p.to_string_lossy().into_owned()),
                created_at_ms: arks_kinetic::atomic::now_ms(),
                in_memory: Some(mem),
            };
            save_workspace_record(repo.common_dir(), &rec)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            (rec, 0usize)
        }
    };

    let base_env = kstore
        .get_or_synth_envelope(&repo, &base_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    view.workspaces.insert(
        ws_id.clone(),
        WorkspaceView {
            workspace_id: ws_id.clone(),
            commit_oid: base_oid.to_hex(),
            change_uid: Some(base_env.change_uid.to_base32()),
        },
    );
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &ws_id,
            vec!["arks".into(), "ws".into(), "spawn".into(), ws_id.clone()],
            format!("spawn {:?} workspace `{ws_id}`", rec.tier),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let wt_info = colocated::linked_worktree_info_for_workspace(&repo, &rec.workspace_id);
    let is_colocated = wt_info.is_some();
    let git_worktree_path = wt_info
        .as_ref()
        .map(|info| colocated::normalize_git_path(&info.worktree_path));

    let elapsed_us = started.elapsed().as_micros();
    if json_out {
        let mut payload = serde_json::json!({
            "workspace_id": rec.workspace_id,
            "tier": rec.tier,
            "colocated": is_colocated,
            "base_commit_oid": rec.base_commit_oid,
            "profile": rec.profile,
            "root_path": rec.root_path,
            "git_worktree_path": git_worktree_path,
            "shared_cache_paths": bound_shared_cache,
            "files_materialized": files_materialized,
            "spawn_us": elapsed_us,
        });
        if sub_mode != SubmoduleSpawnMode::None {
            payload["submodules_mode"] = serde_json::json!(sub_mode.as_str());
            payload["submodules_populated"] = serde_json::json!(sub_outcome.populated);
            payload["submodules_skipped"] = serde_json::json!(sub_outcome.skipped);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if let Some(ref wt_path) = git_worktree_path {
        let sub_note = if sub_mode != SubmoduleSpawnMode::None {
            format!(
                ", submodules={} (populated={}, skipped={})",
                sub_mode.as_str(),
                sub_outcome.populated.len(),
                sub_outcome.skipped.len()
            )
        } else {
            String::new()
        };
        println!(
            "Spawned {:?} workspace `{}` at {} (colocated worktree={}, files={}{}, {} us)",
            rec.tier,
            rec.workspace_id,
            &rec.base_commit_oid[..8],
            wt_path,
            files_materialized,
            sub_note,
            elapsed_us
        );
    } else {
        println!(
            "Spawned {:?} workspace `{}` at {} (files={}, {} us)",
            rec.tier,
            rec.workspace_id,
            &rec.base_commit_oid[..8],
            files_materialized,
            elapsed_us
        );
    }
    Ok(())
}

fn cmd_ws_exec(args: &[String]) -> CliResult<()> {
    let Some(ws_id) = args.first().cloned() else {
        return Err(CliError::Usage(
            "usage: arks ws exec <id> [--read <p> | --write <p> --content <s> | --delete <p> | --diff | --commit -m <msg>]"
                .into(),
        ));
    };
    colocated::validate_workspace_id(&ws_id)?;
    let rest = &args[1..];
    let mut read_path: Option<String> = None;
    let mut write_path: Option<String> = None;
    let mut content: Option<String> = None;
    let mut delete_path: Option<String> = None;
    let mut show_diff = false;
    let mut do_commit = false;
    let mut commit_msg = String::from("ws: workspace commit\n");
    let mut empty_msg = false;
    let mut allow_empty_message = false;
    let mut no_verify = false;
    let mut json_out = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--allow-empty-message" => {
                allow_empty_message = true;
                i += 1;
            }
            "--no-verify" | "-n" => {
                no_verify = true;
                i += 1;
            }
            "--read" if i + 1 < rest.len() => {
                read_path = Some(rest[i + 1].clone());
                i += 2;
            }
            "--write" if i + 1 < rest.len() => {
                write_path = Some(rest[i + 1].clone());
                i += 2;
            }
            "--content" if i + 1 < rest.len() => {
                content = Some(rest[i + 1].clone());
                i += 2;
            }
            "--delete" if i + 1 < rest.len() => {
                delete_path = Some(rest[i + 1].clone());
                i += 2;
            }
            "--diff" => {
                show_diff = true;
                i += 1;
            }
            "--commit" => {
                do_commit = true;
                i += 1;
            }
            "-m" | "--message" if i + 1 < rest.len() => {
                let given = rest[i + 1].trim_end_matches(['\r', '\n']);
                empty_msg = given.trim().is_empty();
                commit_msg = if empty_msg {
                    String::new()
                } else {
                    format!("{given}\n")
                };
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks workspace exec`"
                )));
            }
        }
    }

    // An empty `-m` message is refused before anything is changed, as `git commit`
    // and `arks lane commit` refuse it (#989).
    if do_commit && empty_msg && !allow_empty_message {
        return Err(CliError::Msg(
            "Aborting commit due to empty commit message.".into(),
        ));
    }

    if write_path.is_some() || delete_path.is_some() || do_commit {
        colocated::reject_at_op_on_mutation("workspace exec")?;
    }

    let mut repo = open_repo()?;
    let _ws_lock =
        arks_kinetic::acquire_workspace_lock(repo.common_dir(), &ws_id, "workspace exec")
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let mut rec = load_workspace_record(repo.common_dir(), &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    // `--commit` is a commit boundary: hooks run as they do for `arks lane commit` (#989).
    let skip_hooks = if do_commit {
        let hooks_disabled = !crate::cmd::hooks::hooks_enabled_in_config(&repo);
        if let Ok(wt) = work_tree(&repo) {
            crate::cmd::policy::enforce_require_hooks_runtime(
                &wt,
                "workspace exec --commit",
                hooks_disabled,
            )?;
        }
        no_verify || hooks_disabled
    } else {
        true
    };

    let mut mem = match rec.in_memory.take() {
        Some(m) => m,
        None => {
            let base = match colocated::linked_worktree_info_for_workspace(&repo, &ws_id)
                .and_then(|info| info.head_oid)
                .and_then(|hex| Oid::from_hex(&hex).ok())
            {
                Some(live) => live,
                None => Oid::from_hex(&rec.current_commit_oid)?,
            };
            InMemoryWorkspace::spawn(&repo, &ws_id, base)
                .map_err(|e| CliError::Msg(e.to_string()))?
        }
    };

    if let Some(p) = read_path {
        let data = mem
            .read_file(&repo, &p)
            .map_err(|e| CliError::Msg(e.to_string()))?
            .ok_or_else(|| CliError::Msg(format!("path `{p}` not found in workspace `{ws_id}`")))?;
        if json_out {
            println!(
                "{}",
                serde_json::json!({
                    "workspace_id": ws_id,
                    "path": p,
                    "content": String::from_utf8_lossy(&data),
                })
            );
        } else {
            print!("{}", String::from_utf8_lossy(&data));
        }
        rec.in_memory = Some(mem);
        save_workspace_record(repo.common_dir(), &rec).map_err(|e| CliError::Msg(e.to_string()))?;
        return Ok(());
    }

    if let Some(p) = write_path {
        let norm =
            InMemoryWorkspace::normalize_path(&p).map_err(|e| CliError::Msg(e.to_string()))?;
        let body = content.unwrap_or_default();
        let checked_full = match rec.root_path.as_deref() {
            Some(root) => Some(ensure_within_workspace_root(Path::new(root), &norm)?),
            None => None,
        };
        mem.write_file(&norm, body.as_bytes().to_vec(), TreeMode::File)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        if let Some(full) = checked_full {
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&full, body.as_bytes())?;
        }
    }
    if let Some(p) = delete_path {
        let norm =
            InMemoryWorkspace::normalize_path(&p).map_err(|e| CliError::Msg(e.to_string()))?;
        let checked_full = match rec.root_path.as_deref() {
            Some(root) => Some(ensure_within_workspace_root(Path::new(root), &norm)?),
            None => None,
        };
        let exists_in_mem = mem
            .read_file(&repo, &norm)
            .map_err(|e| CliError::Msg(e.to_string()))?
            .is_some();
        let exists_on_disk = checked_full.as_ref().is_some_and(|full| full.exists());
        if !exists_in_mem && !exists_on_disk {
            return Err(CliError::NotFound(format!(
                "path `{norm}` not found in workspace `{ws_id}`"
            )));
        }
        mem.delete_file(&norm)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        if let Some(full) = checked_full {
            let _ = fs::remove_file(full);
        }
    }

    if show_diff {
        let entries = mem.diff_entries();
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&entries).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            for e in &entries {
                println!("{} {} ({} bytes)", e.status, e.path, e.bytes);
            }
        }
    }

    if do_commit {
        let expected_base_oid = Oid::from_hex(&mem.base_commit_oid)?;
        let wt_info = colocated::linked_worktree_info_for_workspace(&repo, &ws_id);
        let linked_sym_ref = wt_info.as_ref().and_then(|info| info.branch.clone());
        if let Some(live_oid) = wt_info
            .as_ref()
            .and_then(|info| info.head_oid.as_deref())
            .and_then(|hex| Oid::from_hex(hex).ok())
            && live_oid != expected_base_oid
        {
            let exp_hex = expected_base_oid.to_hex();
            let live_hex = live_oid.to_hex();
            let label = linked_sym_ref
                .as_deref()
                .map(|r| format!("branch `{r}`"))
                .unwrap_or_else(|| "detached HEAD".to_string());
            return Err(CliError::Msg(format!(
                "workspace `{ws_id}` {label} moved externally (expected {}, found {}); refresh workspace before committing",
                &exp_hex[..8.min(exp_hex.len())],
                &live_hex[..8.min(live_hex.len())]
            )));
        }
        if !skip_hooks
            && let Err(hook_err) = run_ws_commit_hooks(&mut repo, &ws_id, &mem, &mut commit_msg)
        {
            // No commit is written; the pending changes stay for a later commit.
            rec.in_memory = Some(mem);
            save_workspace_record(repo.common_dir(), &rec)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            return Err(hook_err);
        }
        let sig = default_signature(&repo);
        let actor = default_actor();
        let (new_oid, env) = mem
            .commit_to_store(&mut repo, &kstore, sig, &actor, commit_msg, None)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let _ = kstore.pin_gc_keep_ref(&mut repo, &new_oid);
        if let Some(ref root) = rec.root_path {
            let admin = colocated::linked_worktree_admin_dir(&repo, &ws_id);
            if admin.is_dir() {
                let profile = rec.profile.as_deref().and_then(|pname| {
                    SparseProfile::load_resolved_from_tree(&repo, &new_oid, pname)
                        .or_else(|_| SparseProfile::load_resolved_from_dir(Path::new(root), pname))
                        .or_else(|_| {
                            work_tree(&repo)
                                .map_err(|e| {
                                    arks_kinetic::KineticError::InvalidFormat(e.to_string())
                                })
                                .and_then(|wt| SparseProfile::load_resolved_from_dir(&wt, pname))
                        })
                        .ok()
                });
                let head_path = admin.join("HEAD");
                if let Some(ref sym_ref) = linked_sym_ref {
                    repo.refs_mut()
                        .update(sym_ref, &new_oid, Some(&expected_base_oid))?;
                } else if let Some(mut linked_repo) = ws_commit_hook_repo(&repo, &ws_id) {
                    linked_repo
                        .refs_mut()
                        .update("HEAD", &new_oid, Some(&expected_base_oid))?;
                } else {
                    arks_refs::write_ref_locked(
                        &head_path,
                        format!("{}\n", new_oid.to_hex()).as_bytes(),
                    )?;
                }
                colocated::sync_index_to_tree_at(
                    &repo,
                    Some(Path::new(root)),
                    &admin.join("index"),
                    &new_oid,
                    profile.as_ref(),
                )?;
            }
        }
        rec.current_commit_oid = new_oid.to_hex();
        rec.in_memory = Some(mem);
        save_workspace_record(repo.common_dir(), &rec).map_err(|e| CliError::Msg(e.to_string()))?;
        drop(_ws_lock);
        if !skip_hooks {
            let hook_repo = ws_commit_hook_repo(&repo, &ws_id);
            crate::cmd::hooks::run_post_commit_hook_best_effort(
                hook_repo.as_ref().unwrap_or(&repo),
                false,
                &[("ARKS_WORKSPACE", OsStr::new(ws_id.as_str()))],
            );
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "workspace_id": ws_id,
                    "commit_oid": new_oid.to_hex(),
                    "change_uid": env.change_uid.to_base32(),
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Committed workspace `{ws_id}` -> k-{} ({})",
                &env.change_uid.to_base32()[..8],
                &new_oid.to_hex()[..8]
            );
        }
        return Ok(());
    }

    rec.in_memory = Some(mem);
    save_workspace_record(repo.common_dir(), &rec).map_err(|e| CliError::Msg(e.to_string()))?;
    if !show_diff {
        println!("Updated workspace `{ws_id}`");
    }
    Ok(())
}

/// Verify `norm_rel` resolves strictly within `root` without traversing any symlink escaping `root`.
fn ensure_within_workspace_root(root: &Path, norm_rel: &str) -> CliResult<PathBuf> {
    let canon_root = fs::canonicalize(root).map_err(|e| CliError::Msg(e.to_string()))?;
    let mut cur = canon_root.clone();
    for comp in Path::new(norm_rel).components() {
        let std::path::Component::Normal(part) = comp else {
            return Err(CliError::Msg(format!(
                "refusing non-normalized workspace path `{norm_rel}`"
            )));
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let resolved = fs::canonicalize(&cur).map_err(|_| {
                    CliError::Msg(format!(
                        "refusing to write outside workspace root via symlink: `{norm_rel}`"
                    ))
                })?;
                if !resolved.starts_with(&canon_root) {
                    return Err(CliError::Msg(format!(
                        "refusing to write outside workspace root via symlink: `{norm_rel}`"
                    )));
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CliError::Msg(e.to_string())),
        }
    }
    Ok(cur)
}

/// The repository view hooks of a workspace commit run in: the workspace's linked
/// worktree when it has one and it belongs to this repository, otherwise `None`
/// (the caller then uses the repository the command runs in).
fn ws_commit_hook_repo(repo: &Repository, ws_id: &str) -> Option<Repository> {
    let info = colocated::linked_worktree_info_for_workspace(repo, ws_id)?;
    let linked = Repository::discover(&info.worktree_path).ok()?;
    let same_repo =
        fs::canonicalize(linked.common_dir()).ok()? == fs::canonicalize(repo.common_dir()).ok()?;
    same_repo.then_some(linked)
}

/// Run `pre-commit`, `prepare-commit-msg` and `commit-msg` for `arks ws exec --commit`
/// through the shared hook runner (`crate::cmd::hooks`), as `arks lane commit` does (#989).
/// `GIT_INDEX_FILE` names a temporary index holding the tree about to be committed;
/// `message` takes the edits the message hooks make.
///
/// Cite: <https://git-scm.com/docs/githooks>.
fn run_ws_commit_hooks(
    repo: &mut Repository,
    ws_id: &str,
    mem: &InMemoryWorkspace,
    message: &mut String,
) -> CliResult<()> {
    let format = repo.object_format();
    let oid_kind = match format {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let base_tree = Oid::from_hex(&mem.base_tree_oid)?;
    let tree_oid =
        arks_kinetic::apply_overlay_to_tree(repo, format, oid_kind, base_tree, &mem.overlay)
            .map_err(|e| CliError::Msg(e.to_string()))?;

    let linked = ws_commit_hook_repo(repo, ws_id);
    let hook_repo: &Repository = linked.as_ref().unwrap_or(repo);
    let hook_wt = work_tree(hook_repo).ok();
    let temp_idx =
        crate::cmd::hooks::build_temp_index_for_tree(hook_repo, hook_wt.as_deref(), &tree_oid)?;
    let envs: Vec<(&str, OsString)> = vec![
        (
            "GIT_INDEX_FILE",
            OsString::from(crate::cmd::hooks::shell_path_arg(temp_idx.path())),
        ),
        ("ARKS_WORKSPACE", OsString::from(ws_id)),
    ];
    let env_refs: Vec<(&str, &OsStr)> = envs.iter().map(|(k, v)| (*k, v.as_os_str())).collect();

    crate::cmd::hooks::run_sync_hook_with_env(
        hook_repo,
        false,
        "pre-commit",
        &[],
        None,
        &env_refs,
    )?;
    crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
        hook_repo, false, message, "message", None, &env_refs,
    )?;
    crate::cmd::hooks::run_commit_msg_hook_with_env(hook_repo, false, message, &env_refs)
}

/// Whether a record without a live linked worktree was materialized on disk and its
/// recorded directory no longer holds a `.git` entry. In-memory and VFS workspaces
/// never have a worktree, so they are never reported.
fn record_worktree_gone(rec: &WorkspaceRecord) -> bool {
    matches!(rec.tier, WorkspaceTier::Cow | WorkspaceTier::Physical)
        && rec.in_memory.is_none()
        && rec
            .root_path
            .as_deref()
            .is_some_and(|root| !Path::new(root).join(".git").exists())
}

/// Whether `rec` is a stale registry entry: a materialized workspace whose linked
/// worktree is no longer registered and whose directory is gone (#951).
fn workspace_worktree_missing(repo: &Repository, rec: &WorkspaceRecord) -> bool {
    colocated::linked_worktree_info_for_workspace(repo, &rec.workspace_id).is_none()
        && record_worktree_gone(rec)
}

fn cmd_ws_list(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks ws list [--json]");
        return Ok(());
    }
    let mut json_out = false;
    for a in args {
        match a.as_str() {
            "--json" => json_out = true,
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks ws list`"
                )));
            }
        }
    }
    let repo = open_repo()?;
    let list =
        list_workspace_records(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        let compact: Vec<_> = list
            .iter()
            .map(|r| {
                let wt_info = colocated::linked_worktree_info_for_workspace(&repo, &r.workspace_id);
                let is_colocated = wt_info.is_some();
                let git_worktree_path = wt_info
                    .as_ref()
                    .map(|info| colocated::normalize_git_path(&info.worktree_path));
                let live_head = wt_info
                    .as_ref()
                    .and_then(|info| info.head_oid.clone())
                    .unwrap_or_else(|| r.current_commit_oid.clone());
                let shared_cache_paths = arks_kinetic::cow_ws::load_workspace_share_cache(
                    repo.common_dir(),
                    &r.workspace_id,
                )
                .ok()
                .flatten()
                .map(|m| m.shared_cache_paths)
                .unwrap_or_default();
                let mut item = serde_json::json!({
                    "workspace_id": r.workspace_id,
                    "tier": r.tier,
                    "colocated": is_colocated,
                    "current_commit_oid": live_head,
                    "profile": r.profile,
                    "root_path": r.root_path,
                    "git_worktree_path": git_worktree_path,
                    "shared_cache_paths": shared_cache_paths,
                    "dirty_overlay_paths": r.in_memory.as_ref().map(|m| m.overlay.len()).unwrap_or(0),
                });
                // `worktree_missing` is additive and only present on a stale entry (#951).
                if !is_colocated && record_worktree_gone(r) {
                    item["worktree_missing"] = serde_json::Value::Bool(true);
                }
                item
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&compact).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if list.is_empty() {
        println!("No additional Kinetic workspaces registered.");
    } else {
        for r in list {
            let wt_info = colocated::linked_worktree_info_for_workspace(&repo, &r.workspace_id);
            let live_head = wt_info
                .as_ref()
                .and_then(|info| info.head_oid.clone())
                .unwrap_or_else(|| r.current_commit_oid.clone());
            if let Some(info) = wt_info {
                println!(
                    "{}\ttier={:?}\thead={}\tprofile={}\tcolocated=true\tworktree={}",
                    r.workspace_id,
                    r.tier,
                    &live_head[..8.min(live_head.len())],
                    r.profile.as_deref().unwrap_or("-"),
                    colocated::normalize_git_path(&info.worktree_path),
                );
            } else {
                let missing_tag = if record_worktree_gone(&r) {
                    "\t[worktree missing]"
                } else {
                    ""
                };
                println!(
                    "{}\ttier={:?}\thead={}\tprofile={}\tcolocated=false{missing_tag}",
                    r.workspace_id,
                    r.tier,
                    &live_head[..8.min(live_head.len())],
                    r.profile.as_deref().unwrap_or("-"),
                );
            }
        }
    }
    Ok(())
}

fn cmd_ws_remove(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks workspace remove <id> [--keep-files] [--force|-f] [--json]");
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("workspace remove")?;

    let mut keep_files = false;
    let mut force = false;
    let mut json_out = false;
    let mut ws_id_opt: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--keep-files" => keep_files = true,
            "--force" | "-f" => force = true,
            "--json" => json_out = true,
            s if !s.starts_with('-') && ws_id_opt.is_none() => ws_id_opt = Some(s.to_string()),
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks workspace remove`"
                )));
            }
        }
    }
    let Some(ws_id) = ws_id_opt else {
        return Err(CliError::Usage(
            "usage: arks workspace remove <id> [--keep-files] [--force|-f] [--json]".into(),
        ));
    };
    colocated::validate_workspace_id(&ws_id)?;
    let repo = open_repo()?;
    if !arks_kinetic::is_kinetic_enabled(repo.common_dir())
        && !colocated::linked_worktree_admin_dir(&repo, &ws_id).exists()
    {
        return Err(CliError::NotFound(format!("workspace `{ws_id}` not found")));
    }
    let _ws_lock =
        arks_kinetic::acquire_workspace_lock(repo.common_dir(), &ws_id, "workspace remove")
            .map_err(|e| CliError::Msg(e.to_string()))?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let rec_dir = load_workspace_record(repo.common_dir(), &ws_id)
        .ok()
        .and_then(|r| r.root_path)
        .map(PathBuf::from);
    let has_record = load_workspace_record(repo.common_dir(), &ws_id).is_ok();
    let linked_dir =
        colocated::linked_worktree_info_for_workspace(&repo, &ws_id).map(|i| i.worktree_path);
    let has_admin = colocated::linked_worktree_admin_dir(&repo, &ws_id).exists();
    let has_view = KineticStore::open_readonly(repo.common_dir())
        .ok()
        .flatten()
        .and_then(|ks| ks.journal().current_view().ok())
        .is_some_and(|(_, v)| v.workspaces.contains_key(&ws_id));
    if !has_record && !has_admin && !has_view {
        return Err(CliError::NotFound(format!("workspace `{ws_id}` not found")));
    }
    if !keep_files && !force {
        let ws_dir_opt = rec_dir.or(linked_dir);
        if let Some(ws_dir) = ws_dir_opt
            && ws_dir.is_dir()
            && let Ok(ws_repo) = Repository::discover(&ws_dir)
            && let Ok(status) = crate::cmd::status_report::collect(
                &ws_repo,
                crate::cmd::status_report::Untracked::Normal,
            )
        {
            let mut dirty = std::collections::BTreeSet::new();
            for p in status
                .staged
                .keys()
                .chain(status.unstaged.keys())
                .chain(status.unmerged.keys())
                .chain(status.untracked.iter())
            {
                dirty.insert(p.clone());
            }
            if !dirty.is_empty() {
                let sample: Vec<String> = dirty.into_iter().take(10).collect();
                return Err(CliError::Msg(format!(
                    "workspace `{ws_id}` contains modified or untracked files, use --force to delete it:\n  {}",
                    sample.join("\n  ")
                )));
            }
        }
    }
    ws_submodules::cleanup_workspace_submodule_keeps(&repo, &ws_id);
    colocated::unregister_linked_worktree_for_workspace(&repo, &ws_id)?;
    remove_workspace_record(repo.common_dir(), &ws_id, !keep_files)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if let Ok(kstore) = KineticStore::open(repo.common_dir())
        && let Ok((heads, mut view)) = kstore.journal().current_view()
        && view.workspaces.remove(&ws_id).is_some()
    {
        let _ = kstore.journal().commit_op(
            heads,
            &view,
            default_actor(),
            &cur_ws,
            vec!["arks".into(), "ws".into(), "remove".into(), ws_id.clone()],
            format!("remove workspace `{ws_id}`"),
        );
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "removed": ws_id,
                "kept_files": keep_files
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Removed workspace `{ws_id}`");
    }
    Ok(())
}

fn cmd_ws_scan(args: &[String]) -> CliResult<()> {
    let mut json_out = false;
    let mut ws_id = String::from("default");
    let mut ws_set = false;
    let mut dirty_hints: Option<Vec<String>> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dirty" if i + 1 < args.len() => {
                dirty_hints = Some(
                    args[i + 1]
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .collect(),
                );
                i += 2;
            }
            "--dirty" => {
                return Err(CliError::Usage(
                    "option `--dirty` requires a comma-separated path list".into(),
                ));
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && !ws_set => {
                ws_id = s.to_string();
                ws_set = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks workspace scan`"
                )));
            }
        }
    }

    if ws_id != "default" {
        colocated::validate_workspace_id(&ws_id)?;
    }

    let repo = open_repo()?;
    let target_dir =
        if ws_id == "default" {
            work_tree(&repo)?
        } else {
            let rec = load_workspace_record(repo.common_dir(), &ws_id)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            PathBuf::from(rec.root_path.ok_or_else(|| {
                CliError::Msg(format!("workspace `{ws_id}` is headless in-memory"))
            })?)
        };

    let (mut ds, mut report) = match DirstateV2::load(repo.common_dir(), &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?
    {
        Some(existing) => (existing, arks_kinetic::DirstateScanReport::default()),
        None => DirstateV2::build_full(&target_dir).map_err(|e| CliError::Msg(e.to_string()))?,
    };
    if report.dirs_inspected == 0 {
        report = ds
            .scan_incremental(&target_dir, dirty_hints.as_deref())
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    ds.save(repo.common_dir(), &ws_id)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "dirstate-v2 scan `{ws_id}`: +{} ~{} -{} (dirs_inspected={}, files_hashed={})",
            report.added.len(),
            report.modified.len(),
            report.deleted.len(),
            report.dirs_inspected,
            report.files_hashed
        );
    }
    Ok(())
}

/// `arks clone --profile <name> <url> [<dir>]`: clones repository, enables Kinetic mode,
/// and materializes only the versioned `.arks/profiles/<name>.toml` sparse cone!
pub fn cmd_clone_with_profile(args: &[String]) -> CliResult<()> {
    let mut profile_name: Option<String> = None;
    let mut pass_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--profile" && i + 1 < args.len() {
            profile_name = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(val) = args[i].strip_prefix("--profile=") {
            profile_name = Some(val.to_string());
            i += 1;
        } else {
            pass_args.push(args[i].clone());
            i += 1;
        }
    }
    let profile_name =
        profile_name.ok_or_else(|| CliError::Usage("missing --profile <name>".into()))?;

    // Clone with `--no-checkout` first so we materialize ONLY the sparse profile cone!
    let mut clone_args = vec!["--no-checkout".to_string()];
    clone_args.extend(pass_args.iter().cloned());
    crate::cmd::clone::cmd_clone(&clone_args)?;

    // Resolve cloned destination directory from positional args (url, [dir]).
    let pos: Vec<&String> = pass_args.iter().filter(|a| !a.starts_with('-')).collect();
    let dest = if pos.len() >= 2 {
        PathBuf::from(pos[1])
    } else if let Some(url) = pos.first() {
        let base = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("repo")
            .trim_end_matches(".git");
        PathBuf::from(base)
    } else {
        return Err(CliError::Usage("missing repository URL".into()));
    };

    let git_dir = dest.join(".git");
    let repo = Repository::open(&git_dir)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let head_oid = repo.head_oid()?;
    let profile = SparseProfile::load_resolved_from_tree(&repo, &head_oid, &profile_name)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let written = materialize_sparse_cone(
        &repo,
        &head_oid,
        &dest,
        Some(&profile),
        None,
        clone_cow_helper,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    if !profile.include.is_empty() {
        let _ = colocated::set_repo_config_kv(&repo, "core", "sparseCheckout", "true");
    }
    colocated::sync_index_to_tree_sparse(&repo, &head_oid, Some(&profile))?;
    let _ = colocated::configure_kinetic_hide_refs(&repo, true);
    let _ = kstore.reconcile_external_git(&repo, &ws_id);
    // Initialize Merkle dirstate-v2 for fast O(changed) subsequent scans and status queries.
    if let Ok((ds, _)) = DirstateV2::build_full(&dest) {
        let _ = ds.save(repo.common_dir(), &ws_id);
    }
    let rec = WorkspaceRecord {
        workspace_id: ws_id,
        tier: WorkspaceTier::Physical,
        base_commit_oid: head_oid.to_hex(),
        current_commit_oid: head_oid.to_hex(),
        profile: Some(profile_name.clone()),
        root_path: Some(dest.to_string_lossy().into_owned()),
        created_at_ms: arks_kinetic::atomic::now_ms(),
        in_memory: None,
    };
    save_workspace_record(repo.common_dir(), &rec).map_err(|e| CliError::Msg(e.to_string()))?;
    println!(
        "Cloned with sparse profile `{profile_name}` ({written} file(s) materialized in {})",
        dest.display()
    );
    Ok(())
}

/// Nearest existing directory at or above `path` (made absolute against the current
/// directory). Never creates anything.
fn nearest_existing_dir(path: &Path) -> Option<PathBuf> {
    let abs = colocated::resolve_lexical_abs(path);
    abs.ancestors()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_dir()))
        .map(Path::to_path_buf)
}

/// Source and destination directories for the `vfs-probe` reflink probe: the current
/// worktree (what `ws spawn --cow` clones from) and the parent directory `ws spawn --cow`
/// uses by default when `--dir` is omitted (or `dst_override`), each falling back to the
/// current directory.
fn vfs_probe_dirs(dst_override: Option<&Path>) -> CliResult<(PathBuf, PathBuf)> {
    let cwd = crate::util::cwd()?;
    let repo = open_repo().ok();
    let src = repo
        .as_ref()
        .and_then(|repo| work_tree(repo).ok())
        .and_then(|p| nearest_existing_dir(&p))
        .unwrap_or_else(|| cwd.clone());
    let dst_target = match dst_override {
        Some(dir) => Some(dir.to_path_buf()),
        None => repo.as_ref().and_then(|repo| {
            colocated::resolve_default_workspace_dir(repo, "vfs-probe")
                .ok()
                .and_then(|dir| dir.parent().map(Path::to_path_buf))
        }),
    };
    let dst = dst_target
        .and_then(|p| nearest_existing_dir(&p))
        .unwrap_or(cwd);
    Ok((src, dst))
}

/// One-line summary of a reflink probe result for the text output.
fn describe_reflink_probe(probe: &arks_vfs::ReflinkProbe) -> String {
    match probe {
        arks_vfs::ReflinkProbe::Supported { method } => {
            // Same spelling as the JSON / serde form (`linux-ficlone`), not the Rust name.
            let name = serde_json::to_value(method)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{method:?}"));
            format!("supported: {name}")
        }
        arks_vfs::ReflinkProbe::Unsupported { reason } => format!("unsupported: {reason}"),
        arks_vfs::ReflinkProbe::Indeterminate { reason } => format!("indeterminate: {reason}"),
    }
}

fn cmd_ws_vfs_probe(args: &[String]) -> CliResult<()> {
    let mut json_out = false;
    let mut dst_override: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--path" => {
                let dir = args.get(i + 1).filter(|v| !v.is_empty()).ok_or_else(|| {
                    CliError::Usage("option `--path` requires a directory path".into())
                })?;
                dst_override = Some(PathBuf::from(dir));
                i += 2;
            }
            other if other.starts_with("--path=") => {
                let dir = other.trim_start_matches("--path=");
                if dir.is_empty() {
                    return Err(CliError::Usage(
                        "option `--path` requires a directory path".into(),
                    ));
                }
                dst_override = Some(PathBuf::from(dir));
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unknown argument `{other}` for `arks workspace vfs-probe`"
                )));
            }
        }
    }
    let (probe_src, probe_dst) = vfs_probe_dirs(dst_override.as_deref())?;
    let reflink = arks_vfs::probe_reflink(&probe_src, &probe_dst);
    if let arks_vfs::ReflinkProbe::Indeterminate { reason } = &reflink {
        eprintln!(
            "warning: reflink probe indeterminate ({} -> {}): {reason}; reporting cow_reflink_supported as false",
            probe_src.display(),
            probe_dst.display()
        );
    }
    let mut caps = arks_vfs::probe_platform_vfs_capabilities_with_reflink(&reflink);
    if !cfg!(feature = "vfs") {
        // Cargo workspace feature unification can activate `arks-vfs/vfs` when testing
        // the entire workspace even though the `arks` binary itself omits `--features vfs`.
        caps.vfs_feature_enabled = false;
        caps.loopback_nfsv3_available = false;
        caps.kernel_mount_ready = false;
        caps.host_mount_status =
            "feature-gated: rebuild with --features vfs for Tier 2 mounts".to_string();
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&caps).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("OS: {}", caps.os);
        println!("Primary VFS backend: {}", caps.primary_backend);
        println!("Host mount status: {}", caps.host_mount_status);
        println!(
            "CoW reflink supported: {} ({}; probed {} -> {})",
            caps.cow_reflink_supported,
            describe_reflink_probe(&reflink),
            probe_src.display(),
            probe_dst.display()
        );
        println!("FS watcher backend: {}", caps.fs_watcher_backend);
        println!("vfs feature enabled: {}", caps.vfs_feature_enabled);
        println!(
            "/dev/fuse kernel mount available: {}",
            caps.dev_fuse_kernel_mount_available
        );
        println!("fanotify available: {}", caps.fanotify_available);
        println!(
            "loopback NFSv3 available: {}",
            caps.loopback_nfsv3_available
        );
        println!(
            "FSKit signed extension available: {}",
            caps.fskit_signed_extension_available
        );
        println!("ProjFS driver available: {}", caps.projfs_driver_available);
        println!("NTFS USN journal available: {}", caps.usn_journal_available);
    }
    Ok(())
}

fn cmd_ws_mount(args: &[String]) -> CliResult<()> {
    let mut ws_id: Option<String> = None;
    let mut mountpoint: Option<PathBuf> = None;
    let mut backend = String::from("auto");
    let mut probe_only = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--backend" if i + 1 < args.len() => {
                backend = args[i + 1].clone();
                i += 2;
            }
            "--probe-only" => {
                probe_only = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if other.starts_with("--backend=") => {
                backend = other.trim_start_matches("--backend=").to_string();
                i += 1;
            }
            other if !other.starts_with('-') => {
                if ws_id.is_none() {
                    ws_id = Some(other.to_string());
                } else if mountpoint.is_none() {
                    mountpoint = Some(PathBuf::from(other));
                } else {
                    return Err(CliError::Usage(format!(
                        "unexpected extra argument `{other}` for `arks workspace mount`"
                    )));
                }
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unknown option `{other}` for `arks workspace mount`"
                )));
            }
        }
    }

    let ws_id = ws_id.ok_or_else(|| {
        CliError::Usage("missing workspace id: `arks workspace mount <id> <mountpoint>`".into())
    })?;
    colocated::validate_workspace_id(&ws_id)?;
    let mountpoint = mountpoint.ok_or_else(|| {
        CliError::Usage("missing mountpoint: `arks workspace mount <id> <mountpoint>`".into())
    })?;
    let resolved_backend = match backend.as_str() {
        "auto" => {
            if cfg!(target_os = "linux") {
                "fuse"
            } else {
                "nfs"
            }
        }
        "fuse" | "nfs" => backend.as_str(),
        other => {
            return Err(CliError::Usage(format!(
                "unsupported VFS mount backend `{other}` (expected auto|fuse|nfs)"
            )));
        }
    };

    #[cfg(not(feature = "vfs"))]
    {
        let _ = (&ws_id, &mountpoint, resolved_backend, probe_only, json_out);
        Err(CliError::Msg(
            "Tier 2 VFS mount requires compiling `arks` with `--features vfs`; default builds include Tier 1A in-memory, Tier 1B CoW reflink, and native `arks fsmonitor--daemon` IPC"
                .into(),
        ))
    }

    #[cfg(feature = "vfs")]
    {
        let repo = open_repo()?;
        let rec = load_workspace_record(repo.common_dir(), &ws_id)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let commit_oid = Oid::from_hex(&rec.current_commit_oid)
            .map_err(|e| CliError::Msg(format!("invalid workspace commit oid: {e}")))?;
        let caps = arks_vfs::probe_platform_vfs_capabilities();

        if resolved_backend == "nfs" {
            let mut server = arks_vfs::LoopbackNfsV3Server::spawn(
                repo.common_dir().to_path_buf(),
                ws_id.clone(),
                commit_oid,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
            let addr = server.addr();
            let mount_args = arks_vfs::macos_mount_nfs_args(addr, &mountpoint);
            if probe_only {
                server.stop();
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "probe_only": true,
                            "workspace_id": ws_id,
                            "backend": "nfs",
                            "loopback_addr": addr.to_string(),
                            "mountpoint": mountpoint.display().to_string(),
                            "mount_nfs_args": mount_args,
                            "capabilities": caps,
                        }))
                        .map_err(|e| CliError::Msg(e.to_string()))?
                    );
                } else {
                    println!(
                        "Loopback NFSv3 ready for workspace `{ws_id}` on {addr} (mount_nfs {})",
                        mount_args.join(" ")
                    );
                }
                return Ok(());
            }
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "workspace_id": ws_id,
                        "backend": "nfs",
                        "loopback_addr": addr.to_string(),
                        "mountpoint": mountpoint.display().to_string(),
                        "mount_nfs_args": mount_args,
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!(
                    "Serving loopback NFSv3 for workspace `{ws_id}` on {addr}\nMount with: mount_nfs {}",
                    mount_args.join(" ")
                );
            }
            // Wait until process termination; dropping `server` stops cleanly.
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }

        if probe_only {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": caps.dev_fuse_kernel_mount_available,
                        "probe_only": true,
                        "workspace_id": ws_id,
                        "backend": "fuse",
                        "mountpoint": mountpoint.display().to_string(),
                        "capabilities": caps,
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!(
                    "FUSE mount probe for workspace `{ws_id}` at {}: {}",
                    mountpoint.display(),
                    caps.host_mount_status
                );
            }
            return Ok(());
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = (&ws_id, &mountpoint, commit_oid);
            Err(CliError::Msg(
                "host-gated: Linux /dev/fuse mount is only supported on Linux; use `--backend nfs` for zero-install loopback NFSv3 mounts"
                    .into(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let cfg = arks_vfs::LinuxMountConfig {
                mountpoint: mountpoint.clone(),
                fsname: format!("arks-{ws_id}"),
                allow_other: false,
                read_only: false,
            };
            let mounted = arks_vfs::mount_dev_fuse_linux(&cfg)
                .map_err(|e| CliError::Msg(format!("host-gated VFS mount failed: {e}")))?;
            let mut vfs = match arks_vfs::VirtualTreeFs::open(&repo, &ws_id, commit_oid) {
                Ok(v) => v,
                Err(e) => {
                    let _ = arks_vfs::unmount_fuse_path(&mountpoint);
                    return Err(CliError::Msg(e.to_string()));
                }
            };
            let dev_file = mounted.into_dev_fuse_file();
            arks_vfs::serve_dev_fuse_file(&mut vfs, &repo, dev_file, None)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            Ok(())
        }
    }
}

fn cmd_ws_unmount(args: &[String]) -> CliResult<()> {
    let mut mountpoint: Option<PathBuf> = None;
    let mut json_out = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            other if !other.starts_with('-') && mountpoint.is_none() => {
                mountpoint = Some(PathBuf::from(other));
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks workspace unmount`"
                )));
            }
        }
    }
    let mountpoint = mountpoint.ok_or_else(|| {
        CliError::Usage("missing mountpoint: `arks workspace unmount <mountpoint>`".into())
    })?;

    #[cfg(not(feature = "vfs"))]
    {
        let _ = (&mountpoint, json_out);
        Err(CliError::Msg(
            "Tier 2 VFS unmount requires compiling `arks` with `--features vfs`".into(),
        ))
    }

    #[cfg(feature = "vfs")]
    {
        arks_vfs::unmount_fuse_path(&mountpoint).map_err(|e| {
            CliError::Msg(format!("unmount `{}` failed: {e}", mountpoint.display()))
        })?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "unmounted": mountpoint.display().to_string(),
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!("Unmounted {}", mountpoint.display());
        }
        Ok(())
    }
}

/// Process-wide record of (source device, destination device) pairs on which the OS
/// refused a reflink clone; later files on those pairs are copied without a clone
/// attempt, every other pair is still tried (#1150). Device ids are not stable across a
/// remount, so a long-lived process can keep copying on a pair that became clonable.
static REFLINK_FALLBACK: arks_vfs::ReflinkFallbackRecord = arks_vfs::ReflinkFallbackRecord::new();

/// `fn(&Path, &Path)` clone callback for workspace, sandbox, and submodule
/// materialization; shares [`REFLINK_FALLBACK`] across the process.
pub(super) fn clone_cow_helper(src: &Path, dst: &Path) -> std::io::Result<()> {
    clone_cow_recorded(src, dst, &REFLINK_FALLBACK)
}

fn clone_cow_recorded(
    src: &Path,
    dst: &Path,
    record: &arks_vfs::ReflinkFallbackRecord,
) -> std::io::Result<()> {
    arks_vfs::clone_file_cow_recorded(src, dst, record).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::{clone_cow_helper, clone_cow_recorded, describe_reflink_probe};
    use arks_vfs::{CowMethod, ReflinkFallbackRecord, ReflinkProbe};
    use std::fs;

    /// A same-file call (no clone attempted) must not stop later files from being
    /// cloned or copied correctly, and must not mark the pair (#1150). Uses a local
    /// record so the result does not depend on other tests sharing the static one.
    #[test]
    fn clone_cow_helper_same_path_then_real_destination_copies() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        fs::write(&src, b"payload-1150\n").unwrap();
        let record = ReflinkFallbackRecord::new();

        clone_cow_recorded(&src, &src, &record).unwrap();
        assert_eq!(fs::read(&src).unwrap(), b"payload-1150\n");
        assert!(record.is_empty(), "a same-path call must not record a pair");

        let dst = dir.path().join("out/b.txt");
        clone_cow_recorded(&src, &dst, &record).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"payload-1150\n");

        // The probe uses the same primitive; its refusal code says whether the record
        // keys on it. Volume-level codes record exactly this pair (Linux EOPNOTSUPP 95,
        // ENOTTY 25, ENOSYS 38; macOS ENOTSUP 45, EOPNOTSUPP 102, ENOSYS 78; Windows 1,
        // 17). Windows 50 records it only on a volume without block refcounting, so 0
        // or this pair. Anything else (per-file refusals, clones) records nothing.
        let probe = arks_vfs::probe_reflink(dir.path(), dir.path());
        let reason = match &probe {
            ReflinkProbe::Unsupported { reason } => reason.as_str(),
            _ => "",
        };
        let has = |codes: &[&str]| codes.iter().any(|c| reason.contains(c));
        let (volume, maybe): (&[&str], &[&str]) = if cfg!(windows) {
            (&["(os error 1)", "(os error 17)"], &["(os error 50)"])
        } else if cfg!(target_os = "macos") {
            (&["(os error 45)", "(os error 102)", "(os error 78)"], &[])
        } else {
            (&["(os error 95)", "(os error 25)", "(os error 38)"], &[])
        };
        let (src_dev, dst_dev) = arks_vfs::reflink_device_pair(&src, &dst).expect("device pair");
        let has_pair = record.len() == 1 && record.contains(&src_dev, &dst_dev);
        if has(volume) {
            assert!(has_pair, "{probe:?}: expected exactly this pair");
        } else if has(maybe) {
            assert!(record.is_empty() || has_pair, "{probe:?}");
        } else {
            assert!(record.is_empty(), "{probe:?}: nothing to record");
        }

        // The static wrapper still copies correctly.
        let dst2 = dir.path().join("out/c.txt");
        clone_cow_helper(&src, &dst2).unwrap();
        assert_eq!(fs::read(&dst2).unwrap(), b"payload-1150\n");
    }

    #[test]
    fn reflink_probe_text_uses_the_serde_method_spelling() {
        let cases = [
            (CowMethod::LinuxFiclone, "supported: linux-ficlone"),
            (CowMethod::MacosClonefile, "supported: macos-clonefile"),
            (
                CowMethod::WindowsRefsDuplicateExtents,
                "supported: windows-refs-duplicate-extents",
            ),
            (CowMethod::StandardCopy, "supported: standard-copy"),
        ];
        let texts: Vec<String> = cases
            .iter()
            .map(|(method, _)| describe_reflink_probe(&ReflinkProbe::Supported { method: *method }))
            .collect();
        for ((method, expected), text) in cases.iter().zip(&texts) {
            eprintln!("{method:?} -> {text}");
            assert_eq!(text, expected);
        }
        assert_eq!(
            describe_reflink_probe(&ReflinkProbe::Unsupported { reason: "r".into() }),
            "unsupported: r"
        );
        assert_eq!(
            describe_reflink_probe(&ReflinkProbe::Indeterminate { reason: "r".into() }),
            "indeterminate: r"
        );
    }
}
