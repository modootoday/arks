//! Pure-Rust submodule materialization for `arks ws spawn --recurse-submodules` / `--submodules`.
//!
//! Populates initialized submodules inside `--cow` and `--physical` linked-worktree workspaces
//! without spawning stock `git` subprocesses, supporting `share` (shared `.git/modules`
//! `objects/info/alternates`) and `init` (copied object store) modes.

use crate::cmd::kinetic::colocated;
use crate::cmd::submodule::context::{Module, canonical, parse_gitmodules};
use crate::cmd::submodule::lifecycle::link_worktree;
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_hash::ObjectFormat;
use arks_kinetic::{SparseProfile, WorkspaceTier, atomic::write_atomic, materialize_sparse_cone};
use arks_object::{Commit, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_refs::FilesystemRefStore;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

const SUBMODULE_KEEP_MANIFEST: &str = "arks-submodule-keeps.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SubmoduleKeepEntry {
    main_gitdir: String,
    ref_name: String,
}

/// Submodule population strategy for `arks ws spawn` and `arks sandbox fork --cow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SubmoduleSpawnMode {
    #[default]
    None,
    Init,
    Share,
}

impl SubmoduleSpawnMode {
    pub(crate) fn parse(raw: &str) -> CliResult<Self> {
        match raw {
            "none" => Ok(Self::None),
            "init" => Ok(Self::Init),
            "share" => Ok(Self::Share),
            other => Err(CliError::Usage(format!(
                "invalid `--submodules` mode `{other}` (expected `none`, `init`, or `share`)"
            ))),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Init => "init",
            Self::Share => "share",
        }
    }
}

/// Summary of submodules processed during `arks ws spawn`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SubmoduleSpawnOutcome {
    pub(crate) populated: Vec<String>,
    pub(crate) skipped: Vec<String>,
}

/// Materialize initialized submodules referenced at `base_oid` into `ws_root`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_workspace_submodules(
    repo: &Repository,
    ws_id: &str,
    base_oid: &Oid,
    ws_root: &Path,
    profile: Option<&SparseProfile>,
    tier: WorkspaceTier,
    mode: SubmoduleSpawnMode,
    clone_fn: fn(&Path, &Path) -> std::io::Result<()>,
) -> CliResult<SubmoduleSpawnOutcome> {
    let mut outcome = SubmoduleSpawnOutcome::default();
    if mode == SubmoduleSpawnMode::None {
        return Ok(outcome);
    }

    let ws_admin_dir = colocated::linked_worktree_admin_dir(repo, ws_id);
    let main_wt = work_tree(repo).ok();
    let mut keeps = Vec::new();
    materialize_submodules_rec(
        repo,
        main_wt.as_deref(),
        ws_id,
        &ws_admin_dir,
        ws_root,
        base_oid,
        profile,
        tier,
        mode,
        clone_fn,
        "",
        0,
        &mut outcome,
        &mut keeps,
    )?;
    if !keeps.is_empty() {
        let bytes = serde_json::to_vec_pretty(&keeps).map_err(|e| CliError::Msg(e.to_string()))?;
        write_atomic(&ws_admin_dir.join(SUBMODULE_KEEP_MANIFEST), &bytes)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    Ok(outcome)
}

/// Delete submodule GC keep-refs recorded under `--submodules=share` when removing
/// or discarding a workspace/sandbox. Best-effort for already-missing submodules/refs.
pub(crate) fn cleanup_workspace_submodule_keeps(repo: &Repository, ws_id: &str) {
    let ws_admin_dir = colocated::linked_worktree_admin_dir(repo, ws_id);
    let manifest_path = ws_admin_dir.join(SUBMODULE_KEEP_MANIFEST);
    if let Ok(bytes) = fs::read(&manifest_path)
        && let Ok(entries) = serde_json::from_slice::<Vec<SubmoduleKeepEntry>>(&bytes)
    {
        for entry in entries {
            if let Ok(mut refs) = FilesystemRefStore::open(&entry.main_gitdir) {
                let _ = refs.delete(&entry.ref_name, None);
            }
        }
    }
    let _ = fs::remove_file(manifest_path);
}

#[allow(clippy::too_many_arguments)]
fn materialize_submodules_rec(
    parent_repo: &Repository,
    main_parent_wt: Option<&Path>,
    ws_id: &str,
    ws_parent_gitdir: &Path,
    ws_parent_wt: &Path,
    base_oid: &Oid,
    profile: Option<&SparseProfile>,
    tier: WorkspaceTier,
    mode: SubmoduleSpawnMode,
    clone_fn: fn(&Path, &Path) -> std::io::Result<()>,
    display_prefix: &str,
    depth: usize,
    out: &mut SubmoduleSpawnOutcome,
    keeps: &mut Vec<SubmoduleKeepEntry>,
) -> CliResult<()> {
    if depth >= 8 {
        return Ok(());
    }
    let commit = Commit::decode(&parent_repo.get_object(base_oid)?.payload)?;
    let oid_kind = match parent_repo.object_format() {
        ObjectFormat::Sha1 => OidKind::Sha1,
        ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let mut gitlinks = BTreeMap::new();
    collect_gitlinks_in_tree(parent_repo, oid_kind, commit.tree, "", &mut gitlinks)?;
    if gitlinks.is_empty() {
        return Ok(());
    }

    let modules = read_gitmodules_for_parent(ws_parent_wt, main_parent_wt);
    let modules_by_path: HashMap<String, Module> =
        modules.into_iter().map(|m| (m.path.clone(), m)).collect();

    for (subpath, gitlink_oid) in gitlinks {
        if let Some(prof) = profile
            && !prof.matches_path(&subpath)
        {
            continue;
        }
        let full_rel = if display_prefix.is_empty() {
            subpath.clone()
        } else {
            format!("{display_prefix}/{subpath}")
        };
        let raw_name = modules_by_path
            .get(&subpath)
            .map(|m| m.name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&subpath);
        let Some(safe_mod_rel) = sanitize_module_rel(raw_name) else {
            out.skipped.push(full_rel);
            continue;
        };

        let Some(main_sub_gitdir) =
            find_main_submodule_gitdir(parent_repo, main_parent_wt, &subpath, &safe_mod_rel)
        else {
            out.skipped.push(full_rel);
            continue;
        };
        let Ok(main_sub_repo) = Repository::open(&main_sub_gitdir) else {
            out.skipped.push(full_rel);
            continue;
        };
        if main_sub_repo.get_object(&gitlink_oid).is_err() {
            out.skipped.push(full_rel);
            continue;
        }

        let ws_sub_gitdir = ws_parent_gitdir.join("modules").join(&safe_mod_rel);
        if let Some(keep) =
            prepare_submodule_gitdir(&main_sub_gitdir, &ws_sub_gitdir, ws_id, &gitlink_oid, mode)?
        {
            keeps.push(keep);
        }

        let ws_sub_wt = ws_parent_wt.join(&subpath);
        fs::create_dir_all(&ws_sub_wt)?;
        link_worktree(&ws_sub_wt, &ws_sub_gitdir)?;

        let sub_repo = Repository::open(&ws_sub_gitdir)?;
        let cow_src = if tier == WorkspaceTier::Cow {
            main_parent_wt
                .map(|wt| wt.join(&subpath))
                .filter(|p| p.join(".git").exists())
        } else {
            None
        };
        materialize_sparse_cone(
            &sub_repo,
            &gitlink_oid,
            &ws_sub_wt,
            None,
            cow_src.as_deref(),
            clone_fn,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

        let sub_commit = Commit::decode(&sub_repo.get_object(&gitlink_oid)?.payload)?;
        let sub_idx = sub_repo.index_path();
        colocated::sync_index_to_tree_oid_at(
            &sub_repo,
            Some(&ws_sub_wt),
            &sub_idx,
            &sub_commit.tree,
            None,
        )?;
        out.populated.push(full_rel.clone());

        let next_main_wt = main_parent_wt.map(|wt| wt.join(&subpath));
        materialize_submodules_rec(
            &sub_repo,
            next_main_wt.as_deref(),
            ws_id,
            &ws_sub_gitdir,
            &ws_sub_wt,
            &gitlink_oid,
            None,
            tier,
            mode,
            clone_fn,
            &full_rel,
            depth + 1,
            out,
            keeps,
        )?;
    }
    Ok(())
}

fn collect_gitlinks_in_tree(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    out: &mut BTreeMap<String, Oid>,
) -> CliResult<()> {
    let raw = repo.get_object(&tree_oid)?;
    let tree = Tree::decode(&raw.payload, oid_kind)?;
    for entry in tree.entries {
        let rel = if prefix.is_empty() {
            entry.name
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if entry.mode.is_tree() {
            collect_gitlinks_in_tree(repo, oid_kind, entry.oid, &rel, out)?;
        } else if entry.mode == TreeMode::Gitlink {
            out.insert(rel, entry.oid);
        }
    }
    Ok(())
}

fn read_gitmodules_for_parent(ws_parent_wt: &Path, main_parent_wt: Option<&Path>) -> Vec<Module> {
    let candidate = ws_parent_wt.join(".gitmodules");
    if let Ok(txt) = fs::read_to_string(&candidate) {
        return parse_gitmodules(&txt);
    }
    if let Some(main_wt) = main_parent_wt
        && let Ok(txt) = fs::read_to_string(main_wt.join(".gitmodules"))
    {
        return parse_gitmodules(&txt);
    }
    Vec::new()
}

fn sanitize_module_rel(name: &str) -> Option<PathBuf> {
    let clean = name.replace('\\', "/");
    let mut pb = PathBuf::new();
    for comp in Path::new(&clean).components() {
        match comp {
            Component::Normal(seg) => pb.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if pb.as_os_str().is_empty() {
        None
    } else {
        Some(pb)
    }
}

fn is_valid_gitdir(dir: &Path) -> bool {
    dir.is_dir() && dir.join("HEAD").is_file() && dir.join("objects").is_dir()
}

fn find_main_submodule_gitdir(
    parent_repo: &Repository,
    main_parent_wt: Option<&Path>,
    subpath: &str,
    mod_rel: &Path,
) -> Option<PathBuf> {
    if let Some(wt) = main_parent_wt {
        let sub_wt = wt.join(subpath);
        let dot_git = sub_wt.join(".git");
        if dot_git.is_dir() && is_valid_gitdir(&dot_git) {
            return Some(dot_git);
        }
        if dot_git.is_file()
            && let Ok(content) = fs::read_to_string(&dot_git)
            && let Ok(resolved) = arks_repo::parse_gitdir_file(&content, &sub_wt)
            && is_valid_gitdir(&resolved)
        {
            return Some(resolved);
        }
    }
    let fallback = parent_repo.common_dir().join("modules").join(mod_rel);
    is_valid_gitdir(&fallback).then_some(fallback)
}

fn prepare_submodule_gitdir(
    main_sub_gitdir: &Path,
    ws_sub_gitdir: &Path,
    ws_id: &str,
    head_oid: &Oid,
    mode: SubmoduleSpawnMode,
) -> CliResult<Option<SubmoduleKeepEntry>> {
    fs::create_dir_all(ws_sub_gitdir.join("objects/info"))?;
    fs::create_dir_all(ws_sub_gitdir.join("refs/heads"))?;
    fs::create_dir_all(ws_sub_gitdir.join("refs/tags"))?;
    fs::create_dir_all(ws_sub_gitdir.join("info"))?;

    let src_cfg = main_sub_gitdir.join("config");
    let dst_cfg = ws_sub_gitdir.join("config");
    if src_cfg.is_file() {
        fs::copy(&src_cfg, &dst_cfg)?;
    } else {
        fs::write(
            &dst_cfg,
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tfilemode = {}\n\tbare = false\n",
                arks_repo::DiskAbilities::of(ws_sub_gitdir)?.filemode()
            ),
        )?;
    }

    let packed_refs = main_sub_gitdir.join("packed-refs");
    if packed_refs.is_file() {
        fs::copy(&packed_refs, ws_sub_gitdir.join("packed-refs"))?;
    }
    let src_refs = main_sub_gitdir.join("refs");
    if src_refs.is_dir() {
        copy_dir_recursive(&src_refs, &ws_sub_gitdir.join("refs"))?;
    }

    let mut keep_entry = None;
    match mode {
        SubmoduleSpawnMode::Share => {
            let keep_ref = format!("refs/arks/ws-keep/{ws_id}");
            if !arks_refs::is_valid_refname(&keep_ref) {
                return Err(CliError::Msg(format!(
                    "invalid submodule keep ref name `{keep_ref}`"
                )));
            }
            let mut main_refs = FilesystemRefStore::open(main_sub_gitdir)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            main_refs
                .update(&keep_ref, head_oid, None)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            keep_entry = Some(SubmoduleKeepEntry {
                main_gitdir: canonical(main_sub_gitdir).to_string_lossy().into_owned(),
                ref_name: keep_ref,
            });

            let main_objs = canonical(&main_sub_gitdir.join("objects"))
                .to_string_lossy()
                .replace('\\', "/");
            let mut alts = format!("{main_objs}\n");
            let src_alts = main_sub_gitdir.join("objects/info/alternates");
            if let Ok(extra) = fs::read_to_string(&src_alts) {
                for line in extra.lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() && trimmed != main_objs {
                        alts.push_str(trimmed);
                        alts.push('\n');
                    }
                }
            }
            fs::write(ws_sub_gitdir.join("objects/info/alternates"), alts)?;
        }
        SubmoduleSpawnMode::Init => {
            let src_objs = main_sub_gitdir.join("objects");
            if src_objs.is_dir() {
                copy_dir_recursive(&src_objs, &ws_sub_gitdir.join("objects"))?;
            }
        }
        SubmoduleSpawnMode::None => {}
    }

    fs::write(
        ws_sub_gitdir.join("HEAD"),
        format!("{}\n", head_oid.to_hex()),
    )?;
    Ok(keep_entry)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = fs::symlink_metadata(&src_path)?.file_type();
        if ft.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if ft.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}
