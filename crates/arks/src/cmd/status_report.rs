//! Status collection (HEAD vs index vs working tree) and the long
//! (human) `git status` rendering.
//!
//! Long format layout per git-status §OUTPUT (wt-status.c): branch line,
//! `Changes to be committed:`, `Changes not staged for commit:`,
//! `Untracked files:` sections (each with its advice lines and a trailing
//! blank line), then one summary line when nothing is staged.
//! Primary: <https://git-scm.com/docs/git-status>.
//!
//! Partial: upstream ahead/behind lines and in-progress operation notes
//! (merge, rebase, cherry-pick) are not printed.

use crate::cmd::shared::{
    collapse_untracked_dirs_sorted, collect_untracked_sorted, commit_tree_fast, file_mode,
    index_contains_path, index_file_mtime, index_stat_matches_clean, tree_entry_at,
};
use crate::cmd::submodule_state::{
    IgnoreSubmodules, SubmoduleIgnoreConfig, SubmoduleState, inspect_submodule,
};
use crate::error::{CliError, CliResult};
use crate::util::{read_index, read_index_raw, work_tree};
use arks_object::{ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Defensive recursion bound for tree comparisons.
const MAX_TREE_DEPTH: usize = 4096;

/// Snapshot of the three-way status.
pub struct StatusData {
    /// `Some(name)` on a branch, `None` when detached.
    pub branch: Option<String>,
    pub head_abbrev: Option<String>,
    /// No commit on the current branch yet.
    pub initial: bool,
    /// Index vs HEAD: path -> `A` / `M` / `D` / `R` / `T`.
    pub staged: BTreeMap<String, char>,
    /// Staged renames: `new_path -> (old_path, score_pct)`.
    pub staged_renames: BTreeMap<String, (String, u32)>,
    /// Working tree vs index: path -> `M` / `D` / `T`.
    pub unstaged: BTreeMap<String, char>,
    /// Submodule states keyed by gitlink path.
    pub submodule_states: BTreeMap<String, SubmoduleState>,
    /// Untracked paths (directories collapsed as `dir/` unless `all`).
    pub untracked: Vec<String>,
    /// Ignored untracked paths (`--ignored`; directories as `dir/`).
    pub ignored: Vec<String>,
    /// Current directory relative to the work tree (`""` or `dir/sub/`).
    pub prefix: String,
    /// Unmerged paths -> git's description (`both modified`, ...).
    pub unmerged: BTreeMap<String, &'static str>,
    /// Operation in progress, for the long-format banner and hints.
    pub whence: Whence,
}

/// The operation a long status reports as in progress.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Whence {
    Commit,
    Merge,
    /// `CHERRY_PICK_HEAD` (abbreviated commit).
    CherryPick(String),
    /// `REVERT_HEAD` (abbreviated commit).
    Revert(String),
}

impl StatusData {
    /// Path as shown by short / long status (`status.relativePaths`
    /// default): relative to the current directory.
    pub fn show(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            return path.to_string();
        }
        let pre: Vec<&str> = self.prefix.trim_end_matches('/').split('/').collect();
        let comps: Vec<&str> = path.split('/').collect();
        let mut common = 0;
        while common < pre.len() && common + 1 < comps.len() && pre[common] == comps[common] {
            common += 1;
        }
        let mut out = "../".repeat(pre.len() - common);
        out.push_str(&comps[common..].join("/"));
        out
    }
}

/// Untracked-file listing mode (`-u<mode>`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Untracked {
    No,
    Normal,
    All,
}

#[derive(Clone, Copy)]
struct WorktreeCheckCtx<'a> {
    repo: &'a arks_repo::Repository,
    work: &'a Path,
    eol_cfg: &'a crate::cmd::attr::EolConfig,
    cwd_is_work: bool,
    format: arks_store::ObjectFormat,
    check_filemode: bool,
    check_symlinks: bool,
    index_mtime: Option<(u32, u32)>,
    sub_ignore: &'a SubmoduleIgnoreConfig,
    cli_ignore_submodules: Option<IgnoreSubmodules>,
    depth: u8,
}

type WorktreeEntryOutcome = (Option<(String, char)>, Option<(String, SubmoduleState)>);

fn check_worktree_entry(
    ctx: WorktreeCheckCtx<'_>,
    e: &arks_index::IndexEntry,
) -> CliResult<WorktreeEntryOutcome> {
    // Assume-unchanged entries are taken as clean, as Git's `ie_match_stat` (#1013).
    if e.is_skip_worktree() || e.is_sparse_dir() || e.is_assume_unchanged() {
        return Ok((None, None));
    }
    let abs_owned = (!ctx.cwd_is_work).then(|| ctx.work.join(&e.path));
    let abs: &Path = abs_owned.as_deref().unwrap_or_else(|| Path::new(&e.path));
    let meta = fs::symlink_metadata(abs);
    let Ok(meta) = meta else {
        return Ok((Some((e.path.clone(), 'D')), None));
    };
    let ft = meta.file_type();
    if e.mode == 0o160000 {
        if ft.is_dir() {
            let sub_abs = ctx.work.join(&e.path);
            let ignore = ctx.sub_ignore.resolve(ctx.cli_ignore_submodules, &e.path);
            let st = inspect_submodule(&sub_abs, e.oid, ignore, ctx.depth);
            let unstaged = st.is_dirty().then(|| (e.path.clone(), 'M'));
            return Ok((unstaged, Some((e.path.clone(), st))));
        }
        if ft.is_file() || ft.is_symlink() {
            return Ok((Some((e.path.clone(), 'T')), None));
        }
        return Ok((Some((e.path.clone(), 'D')), None));
    }
    if !ft.is_file() && !ft.is_symlink() {
        return Ok((Some((e.path.clone(), 'D')), None));
    }
    let is_link = ft.is_symlink();
    let fallback_plain_link = !ctx.check_symlinks && e.mode == 0o120000 && !is_link && ft.is_file();
    if !fallback_plain_link && is_link != (e.mode == 0o120000) {
        return Ok((Some((e.path.clone(), 'T')), None));
    }
    if ctx.check_filemode && !is_link && e.mode != 0o120000 && file_mode(&meta) != e.mode {
        return Ok((Some((e.path.clone(), 'M')), None));
    }
    // Skip re-hash when index stat cache matches and entry is not racily clean.
    if index_stat_matches_clean(e, &meta, ctx.index_mtime) {
        return Ok((None, None));
    }
    let bytes = if is_link {
        crate::cmd::shared::read_link_git_bytes(abs)?
    } else {
        let raw = fs::read(abs)?;
        ctx.eol_cfg
            .normalize_checkin_for_entry(ctx.repo, ctx.work, &e.path, Some(&e.oid), &raw)
            .into_owned()
    };
    let oid = RawObject::new(ObjectKind::Blob, bytes).oid(ctx.format)?;
    if oid != e.oid {
        return Ok((Some((e.path.clone(), 'M')), None));
    }
    Ok((None, None))
}

enum IdxChild<'a> {
    File(&'a arks_index::IndexEntry),
    SparseDir(&'a arks_index::IndexEntry),
    Dir(&'a [&'a arks_index::IndexEntry]),
}

fn read_tree_children(
    repo: &Repository,
    tree_oid: &Oid,
) -> CliResult<Vec<(TreeMode, String, Oid)>> {
    let obj = repo.store().get_shared(tree_oid)?;
    if obj.kind != ObjectKind::Tree {
        return Err(CliError::Msg(format!("{}: not a tree", tree_oid.to_hex())));
    }
    let mut out = Vec::new();
    Tree::visit_raw(&obj.payload, repo.oid_kind(), |mode, raw_name, oid| {
        if let Ok(name) = std::str::from_utf8(raw_name) {
            out.push((mode, name.to_owned(), oid));
        }
    })?;
    Ok(out)
}

fn emit_tree_blobs(
    repo: &Repository,
    tree_oid: &Oid,
    prefix: &str,
    code: char,
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    for (mode, name, oid) in read_tree_children(repo, tree_oid)? {
        let full = format!("{prefix}{name}");
        if mode.is_tree() {
            emit_tree_blobs(repo, &oid, &format!("{full}/"), code, staged, depth + 1)?;
        } else {
            staged.insert(full, code);
        }
    }
    Ok(())
}

fn emit_index_slice_added(
    repo: &Repository,
    entries: &[&arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    for &e in entries {
        if e.is_sparse_dir() {
            emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth)?;
        } else {
            staged.insert(e.path.clone(), 'A');
        }
    }
    Ok(())
}

fn diff_two_trees(
    repo: &Repository,
    head_tree: &Oid,
    idx_tree: &Oid,
    prefix: &str,
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if head_tree == idx_tree {
        return Ok(());
    }
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    let mut idx_map: BTreeMap<String, (TreeMode, Oid)> = read_tree_children(repo, idx_tree)?
        .into_iter()
        .map(|(m, n, o)| (n, (m, o)))
        .collect();
    for (h_mode, h_name, h_oid) in read_tree_children(repo, head_tree)? {
        let full = format!("{prefix}{h_name}");
        match (h_mode.is_tree(), idx_map.remove(&h_name)) {
            (true, Some((i_mode, i_oid))) if i_mode.is_tree() => {
                if h_oid != i_oid {
                    diff_two_trees(repo, &h_oid, &i_oid, &format!("{full}/"), staged, depth + 1)?;
                }
            }
            (true, Some((_, _))) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
                staged.insert(full, 'A');
            }
            (true, None) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
            }
            (false, Some((i_mode, i_oid))) if i_mode.is_tree() => {
                staged.insert(full.clone(), 'D');
                emit_tree_blobs(repo, &i_oid, &format!("{full}/"), 'A', staged, depth + 1)?;
            }
            (false, Some((i_mode, i_oid))) => {
                if h_oid != i_oid || h_mode != i_mode {
                    staged.insert(full, 'M');
                }
            }
            (false, None) => {
                staged.insert(full, 'D');
            }
        }
    }
    for (i_name, (i_mode, i_oid)) in idx_map {
        let full = format!("{prefix}{i_name}");
        if i_mode.is_tree() {
            emit_tree_blobs(repo, &i_oid, &format!("{full}/"), 'A', staged, depth + 1)?;
        } else {
            staged.insert(full, 'A');
        }
    }
    Ok(())
}

fn diff_tree_vs_index_dir(
    repo: &Repository,
    head_tree_oid: &Oid,
    prefix: &str,
    idx_entries: &[&arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
    depth: usize,
) -> CliResult<()> {
    if depth >= MAX_TREE_DEPTH {
        return Err(CliError::Msg(
            "tree comparison exceeded maximum depth".into(),
        ));
    }
    let mut idx_children: BTreeMap<&str, IdxChild<'_>> = BTreeMap::new();
    let mut i = 0usize;
    while i < idx_entries.len() {
        let e = idx_entries[i];
        let rel = e.path.strip_prefix(prefix).unwrap_or(e.path.as_str());
        if e.is_sparse_dir() {
            let trimmed = rel.trim_end_matches('/');
            if let Some((dir_name, _rest)) = trimmed.split_once('/') {
                let child_prefix = format!("{prefix}{dir_name}/");
                let mut end = i + 1;
                while end < idx_entries.len() && idx_entries[end].path.starts_with(&child_prefix) {
                    end += 1;
                }
                idx_children.insert(dir_name, IdxChild::Dir(&idx_entries[i..end]));
                i = end;
            } else {
                idx_children.insert(trimmed, IdxChild::SparseDir(e));
                i += 1;
            }
            continue;
        }
        if let Some((dir_name, _rest)) = rel.split_once('/') {
            let child_prefix = format!("{prefix}{dir_name}/");
            let mut end = i + 1;
            while end < idx_entries.len() && idx_entries[end].path.starts_with(&child_prefix) {
                end += 1;
            }
            idx_children.insert(dir_name, IdxChild::Dir(&idx_entries[i..end]));
            i = end;
        } else {
            idx_children.insert(rel, IdxChild::File(e));
            i += 1;
        }
    }

    for (h_mode, h_name, h_oid) in read_tree_children(repo, head_tree_oid)? {
        let full = format!("{prefix}{h_name}");
        match (h_mode.is_tree(), idx_children.remove(h_name.as_str())) {
            (true, Some(IdxChild::SparseDir(e))) => {
                // O(1) short-circuit when sparse-directory OID equals HEAD subtree OID.
                if e.oid != h_oid {
                    diff_two_trees(repo, &h_oid, &e.oid, &format!("{full}/"), staged, depth + 1)?;
                }
            }
            (true, Some(IdxChild::Dir(sub_slice))) => {
                diff_tree_vs_index_dir(
                    repo,
                    &h_oid,
                    &format!("{full}/"),
                    sub_slice,
                    staged,
                    depth + 1,
                )?;
            }
            (true, Some(IdxChild::File(_))) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
                staged.insert(full, 'A');
            }
            (true, None) => {
                emit_tree_blobs(repo, &h_oid, &format!("{full}/"), 'D', staged, depth + 1)?;
            }
            (false, Some(IdxChild::File(e))) => {
                if h_oid != e.oid || TreeMode::from_index_mode(e.mode).ok() != Some(h_mode) {
                    staged.insert(full, 'M');
                }
            }
            (false, Some(IdxChild::SparseDir(e))) => {
                staged.insert(full, 'D');
                emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth + 1)?;
            }
            (false, Some(IdxChild::Dir(sub_slice))) => {
                staged.insert(full, 'D');
                emit_index_slice_added(repo, sub_slice, staged, depth + 1)?;
            }
            (false, None) => {
                staged.insert(full, 'D');
            }
        }
    }

    for (_, child) in idx_children {
        match child {
            IdxChild::File(e) => {
                staged.insert(e.path.clone(), 'A');
            }
            IdxChild::SparseDir(e) => {
                emit_tree_blobs(repo, &e.oid, &e.path, 'A', staged, depth + 1)?;
            }
            IdxChild::Dir(sub_slice) => {
                emit_index_slice_added(repo, sub_slice, staged, depth + 1)?;
            }
        }
    }
    Ok(())
}

fn diff_head_vs_sparse_index(
    repo: &Repository,
    head_oid: Option<&Oid>,
    entries: &[arks_index::IndexEntry],
    staged: &mut BTreeMap<String, char>,
) -> CliResult<()> {
    let stage0: Vec<&arks_index::IndexEntry> = entries.iter().filter(|e| e.stage() == 0).collect();
    let Some(h) = head_oid else {
        return emit_index_slice_added(repo, &stage0, staged, 0);
    };
    let head_tree = commit_tree_fast(repo, h)?;
    diff_tree_vs_index_dir(repo, &head_tree, "", &stage0, staged, 0)
}

pub fn collect(repo: &Repository, mode: Untracked) -> CliResult<StatusData> {
    collect_inner(repo, mode, None, 0)
}

pub fn collect_with_options(
    repo: &Repository,
    mode: Untracked,
    ignore_submodules: Option<IgnoreSubmodules>,
) -> CliResult<StatusData> {
    collect_inner(repo, mode, ignore_submodules, 0)
}

fn detect_staged_renames(
    repo: &Repository,
    head_oid: Option<&Oid>,
    entries: &[arks_index::IndexEntry],
    cfg: &arks_config::ConfigSet,
    staged: &mut BTreeMap<String, char>,
) -> CliResult<BTreeMap<String, (String, u32)>> {
    let mut renames = BTreeMap::new();
    let enabled = cfg
        .get("status.renames")
        .or_else(|| cfg.get("diff.renames"))
        .map(|v| {
            !matches!(
                v.to_ascii_lowercase().as_str(),
                "false" | "no" | "off" | "0"
            )
        })
        .unwrap_or(true);
    if !enabled {
        return Ok(renames);
    }
    let has_del = staged.values().any(|&c| c == 'D');
    let has_add = staged.values().any(|&c| c == 'A');
    if !has_del || !has_add {
        return Ok(renames);
    }
    let Some(h) = head_oid else {
        return Ok(renames);
    };
    let head_tree = commit_tree_fast(repo, h)?;
    let head_flat = crate::cmd::diffcore::flat_tree(repo, &head_tree)?;
    let idx_map: std::collections::HashMap<&str, &arks_index::IndexEntry> = entries
        .iter()
        .filter(|e| e.stage() == 0 && !e.is_sparse_dir())
        .map(|e| (e.path.as_str(), e))
        .collect();

    let mut pairs = Vec::new();
    for (p, &code) in staged.iter() {
        match code {
            'D' => {
                if let Some(&(mode, oid)) = head_flat.get(p) {
                    pairs.push(crate::cmd::diffcore::Pair::new(
                        Some(crate::cmd::diffcore::Side::blob(p, mode, oid)),
                        None,
                    ));
                }
            }
            'A' => {
                if let Some(e) = idx_map.get(p.as_str()) {
                    pairs.push(crate::cmd::diffcore::Pair::new(
                        None,
                        Some(crate::cmd::diffcore::Side::blob(p, e.mode, e.oid)),
                    ));
                }
            }
            _ => {}
        }
    }
    if pairs.is_empty() {
        return Ok(renames);
    }
    let content = crate::cmd::diffcore::Content::new(repo);
    let mut opts = crate::cmd::diffcore::options::DiffOptions {
        detect: crate::cmd::diffcore::options::Detect::Renames,
        ..Default::default()
    };
    if let Some(n) = cfg
        .get("status.renameLimit")
        .or_else(|| cfg.get("diff.renamelimit"))
        .and_then(|v| v.parse().ok())
    {
        opts.rename_limit = Some(n);
    }
    crate::cmd::diffcore::rename::detect(&content, &opts, &mut pairs, &[])?;
    for pair in pairs {
        if pair.status == Some('R')
            && let (Some(old), Some(new)) = (pair.old, pair.new)
        {
            let pct = ((pair.score as u64 * 100) / crate::cmd::diffcore::options::MAX_SCORE as u64)
                .min(100) as u32;
            staged.remove(&old.path);
            staged.insert(new.path.clone(), 'R');
            renames.insert(new.path, (old.path, pct));
        }
    }
    Ok(renames)
}

pub(crate) fn collect_inner(
    repo: &Repository,
    mode: Untracked,
    cli_ignore_submodules: Option<IgnoreSubmodules>,
    depth: u8,
) -> CliResult<StatusData> {
    let work = work_tree(repo)?;
    let cwd_opt = crate::util::cwd().ok();
    let cwd_is_work = cwd_opt.as_deref() == Some(work.as_path());
    let index = read_index_raw(repo)?;
    let common_dir = repo.common_dir().to_path_buf();
    let eol_cfg = crate::cmd::attr::EolConfig::load(&common_dir);
    let repo_cfg = arks_config::ConfigSet::load(Some(&common_dir));
    let sub_ignore = SubmoduleIgnoreConfig::load(&work, &repo_cfg);
    let check_filemode = cfg!(unix) && repo_cfg.get_bool("core.filemode").unwrap_or(true);
    let check_symlinks = repo_cfg.get_bool("core.symlinks").unwrap_or(true);
    let (branch, head_abbrev) = match repo.head_target()? {
        RefTarget::Symbolic(s) => (
            Some(s.strip_prefix("refs/heads/").unwrap_or(&s).to_string()),
            None,
        ),
        RefTarget::Direct(o) => (None, Some(crate::cmd::shared::abbrev_hex(repo, &o, 7))),
    };
    let head_oid = repo.head_oid().ok();
    let initial = head_oid.is_none();
    let mut staged = BTreeMap::new();
    let mut unstaged = BTreeMap::new();
    let mut stages: BTreeMap<String, [bool; 3]> = BTreeMap::new();
    let mut has_intent = false;
    for e in &index.entries {
        if e.stage() != 0 {
            stages.entry(e.path.clone()).or_default()[usize::from(e.stage() - 1)] = true;
        }
        if e.flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0)
        {
            has_intent = true;
        }
    }
    let unmerged: BTreeMap<String, &'static str> = stages
        .into_iter()
        .map(|(p, st)| {
            let what = match st {
                [true, true, true] => "both modified",
                [false, true, true] => "both added",
                [true, true, false] => "deleted by them",
                [true, false, true] => "deleted by us",
                [false, true, false] => "added by us",
                [false, false, true] => "added by them",
                _ => "both deleted",
            };
            (p, what)
        })
        .collect();
    let git_dir = repo.git_dir();
    let abbrev_of = |f: &str| -> Option<String> {
        let hex = fs::read_to_string(git_dir.join(f)).ok()?;
        let oid = arks_oid::Oid::from_hex(hex.trim()).ok()?;
        Some(crate::cmd::shared::abbrev_hex(repo, &oid, 7))
    };
    let whence = if git_dir.join("MERGE_HEAD").is_file() {
        Whence::Merge
    } else if let Some(a) = abbrev_of("CHERRY_PICK_HEAD") {
        Whence::CherryPick(a)
    } else if let Some(a) = abbrev_of("REVERT_HEAD") {
        Whence::Revert(a)
    } else {
        Whence::Commit
    };

    // O(1) HEAD-vs-index short-circuit when the index carries a validated TREE
    // cache-tree matching HEAD's root tree OID and has no unmerged/intent entries.
    let head_matches_cache_tree = if unmerged.is_empty() && !has_intent {
        if let Some(h) = head_oid {
            if let Ok(head_tree) = commit_tree_fast(repo, &h) {
                index.cache_tree(repo.oid_kind()).is_some_and(|ct| {
                    ct.is_valid()
                        && ct.oid == Some(head_tree)
                        && ct.entry_count as usize == index.entries.len()
                })
            } else {
                false
            }
        } else {
            false
        }
    } else {
        false
    };

    if !head_matches_cache_tree {
        if index.is_sparse() {
            diff_head_vs_sparse_index(repo, head_oid.as_ref(), &index.entries, &mut staged)?;
        } else {
            let head_paths = match head_oid {
                Some(h) => crate::cmd::switch_tree::commit_files(repo, &h)?,
                None => std::collections::HashMap::new(),
            };
            for e in index.entries.iter().filter(|e| e.stage() == 0) {
                match head_paths.get(&e.path) {
                    None => {
                        staged.insert(e.path.clone(), 'A');
                    }
                    Some(hf) if hf.oid != e.oid || hf.mode != e.mode => {
                        let code = if (hf.mode & 0o170000) != (e.mode & 0o170000) {
                            'T'
                        } else {
                            'M'
                        };
                        staged.insert(e.path.clone(), code);
                    }
                    Some(_) => {}
                }
            }
            for p in head_paths.keys() {
                if !index_contains_path(&index.entries, p) {
                    staged.insert(p.clone(), 'D');
                }
            }
        }
    }

    let staged_renames = detect_staged_renames(
        repo,
        head_oid.as_ref(),
        &index.entries,
        &repo_cfg,
        &mut staged,
    )?;

    let format = repo.object_format();
    let check_ctx = WorktreeCheckCtx {
        repo,
        work: &work,
        eol_cfg: &eol_cfg,
        cwd_is_work,
        format,
        check_filemode,
        check_symlinks,
        index_mtime: index_file_mtime(repo),
        sub_ignore: &sub_ignore,
        cli_ignore_submodules,
        depth,
    };
    let mut submodule_states: BTreeMap<String, SubmoduleState> = BTreeMap::new();
    let mut untracked = Vec::new();
    let stage0: Vec<&arks_index::IndexEntry> = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0 && !e.is_skip_worktree() && !e.is_sparse_dir())
        .collect();

    if stage0.len() >= 256 {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        let work_ref = &work;
        let entries_ref = &index.entries;
        let (stat_res, untracked_res) = std::thread::scope(|s| {
            let need_un = mode != Untracked::No;
            if cpus <= 2 && need_un {
                type UnstagedList = Vec<WorktreeEntryOutcome>;
                // Balanced 2-thread split: thread 1 stats 60% of entries,
                // thread 2 stats 40% + directory-sliced untracked walk (zero oversubscription).
                let split = (stage0.len() * 3) / 5;
                let (left, right) = stage0.split_at(split);
                let h_right = s.spawn(move || -> CliResult<(UnstagedList, Vec<String>)> {
                    let mut local = Vec::new();
                    for &e in right {
                        let out = check_worktree_entry(check_ctx, e)?;
                        if out.0.is_some() || out.1.is_some() {
                            local.push(out);
                        }
                    }
                    let mut local_un = Vec::new();
                    collect_untracked_sorted(work_ref, work_ref, entries_ref, &mut local_un, true)?;
                    Ok((local, local_un))
                });
                let mut local_left = Vec::new();
                let mut left_err = None;
                for &e in left {
                    match check_worktree_entry(check_ctx, e) {
                        Ok(out) if out.0.is_some() || out.1.is_some() => local_left.push(out),
                        Ok(_) => {}
                        Err(err) => {
                            left_err = Some(err);
                            break;
                        }
                    }
                }
                let right_res = h_right.join().expect("status right worker");
                match (left_err, right_res) {
                    (Some(e), _) => (Err(e), Ok(Vec::new())),
                    (None, Err(e)) => (Err(e), Ok(Vec::new())),
                    (None, Ok((r_unstaged, r_un))) => {
                        local_left.extend(r_unstaged);
                        (Ok(local_left), Ok(r_un))
                    }
                }
            } else {
                let stat_workers = if need_un { (cpus - 1).max(1) } else { cpus };
                let chunk_len = stage0.len().div_ceil(stat_workers);
                let untracked_handle = need_un.then(|| {
                    s.spawn(move || -> CliResult<Vec<String>> {
                        let mut local_un = Vec::new();
                        collect_untracked_sorted(
                            work_ref,
                            work_ref,
                            entries_ref,
                            &mut local_un,
                            true,
                        )?;
                        Ok(local_un)
                    })
                });
                let mut handles = Vec::with_capacity(stat_workers);
                for chunk in stage0.chunks(chunk_len) {
                    handles.push(s.spawn(move || -> CliResult<Vec<WorktreeEntryOutcome>> {
                        let mut local = Vec::new();
                        for &e in chunk {
                            let out = check_worktree_entry(check_ctx, e)?;
                            if out.0.is_some() || out.1.is_some() {
                                local.push(out);
                            }
                        }
                        Ok(local)
                    }));
                }
                let mut all_unstaged = Vec::new();
                let mut first_err = None;
                for h in handles {
                    match h.join().expect("status stat worker") {
                        Ok(v) => all_unstaged.extend(v),
                        Err(e) if first_err.is_none() => first_err = Some(e),
                        Err(_) => {}
                    }
                }
                let un_res = match untracked_handle {
                    Some(h) => h.join().expect("status untracked worker"),
                    None => Ok(Vec::new()),
                };
                (
                    match first_err {
                        Some(e) => Err(e),
                        None => Ok(all_unstaged),
                    },
                    un_res,
                )
            }
        });
        for (unstaged_hit, sub_hit) in stat_res? {
            if let Some((p, code)) = unstaged_hit {
                unstaged.insert(p, code);
            }
            if let Some((p, st)) = sub_hit {
                submodule_states.insert(p, st);
            }
        }
        untracked = untracked_res?;
    } else {
        for &e in &stage0 {
            let (unstaged_hit, sub_hit) = check_worktree_entry(check_ctx, e)?;
            if let Some((p, code)) = unstaged_hit {
                unstaged.insert(p, code);
            }
            if let Some((p, st)) = sub_hit {
                submodule_states.insert(p, st);
            }
        }
        if mode != Untracked::No {
            collect_untracked_sorted(&work, &work, &index.entries, &mut untracked, true)?;
        }
    }

    if index.is_sparse() && !untracked.is_empty() {
        let sparse_dirs: Vec<(&str, Oid)> = index
            .entries
            .iter()
            .filter(|e| e.is_sparse_dir())
            .map(|e| (e.path.as_str(), e.oid))
            .collect();
        if !sparse_dirs.is_empty() {
            untracked.retain(|u| {
                let pos = sparse_dirs.partition_point(|(sd, _)| *sd <= u.as_str());
                if pos == 0 {
                    return true;
                }
                let (dir_prefix, tree_oid) = sparse_dirs[pos - 1];
                if !u.starts_with(dir_prefix) {
                    return true;
                }
                let rel = &u[dir_prefix.len()..];
                tree_entry_at(repo, &tree_oid, rel).is_none()
            });
        }
    }

    if mode == Untracked::Normal {
        untracked = collapse_untracked_dirs_sorted(&untracked, &index.entries);
    }
    let prefix = if cwd_is_work {
        String::new()
    } else {
        let canon = |p: &std::path::Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        cwd_opt
            .and_then(|c| {
                canon(&c)
                    .strip_prefix(canon(&work))
                    .ok()
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
            })
            .filter(|r| !r.is_empty())
            .map(|r| format!("{r}/"))
            .unwrap_or_default()
    };
    Ok(StatusData {
        prefix,
        branch,
        head_abbrev,
        initial,
        staged,
        staged_renames,
        unstaged,
        submodule_states,
        untracked,
        ignored: Vec::new(),
        unmerged,
        whence,
    })
}

/// Ignored, untracked paths below the work tree for `status --ignored`:
/// in `traditional` mode (`matching_mode = false`), an excluded directory without
/// tracked files (or a directory containing only ignored entries) is listed once as `dir/`.
pub fn collect_ignored(repo: &Repository, matching_mode: bool) -> CliResult<Vec<String>> {
    let work = work_tree(repo)?;
    let indexed: HashSet<String> = read_index(repo)?
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    let mut ig = crate::cmd::ignore::Ignore::new(&work);
    let mut out = Vec::new();
    ignored_rec(&work, &work, &indexed, &mut ig, matching_mode, &mut out)?;
    out.sort();
    Ok(out)
}

fn dir_has_only_ignored(
    work: &std::path::Path,
    dir: &std::path::Path,
    indexed: &HashSet<String>,
    ig: &mut crate::cmd::ignore::Ignore,
) -> CliResult<bool> {
    let mut saw_any = false;
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        if ent.file_name() == ".git" {
            continue;
        }
        let path = ent.path();
        let rel = path
            .strip_prefix(work)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if indexed.contains(&rel) {
            return Ok(false);
        }
        let is_dir = ent.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        saw_any = true;
        if is_dir {
            let prefix = format!("{rel}/");
            if indexed.iter().any(|p| p.starts_with(&prefix)) {
                return Ok(false);
            }
            if !ig.is_ignored(&rel, true) && !dir_has_only_ignored(work, &path, indexed, ig)? {
                return Ok(false);
            }
        } else if !ig.is_ignored(&rel, false) {
            return Ok(false);
        }
    }
    Ok(saw_any)
}

fn ignored_rec(
    work: &std::path::Path,
    dir: &std::path::Path,
    indexed: &HashSet<String>,
    ig: &mut crate::cmd::ignore::Ignore,
    matching_mode: bool,
    out: &mut Vec<String>,
) -> CliResult<()> {
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        if ent.file_name() == ".git" {
            continue;
        }
        let path = ent.path();
        let rel = path
            .strip_prefix(work)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let is_dir = ent.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
        if indexed.contains(&rel) {
            continue;
        }
        let prefix = format!("{rel}/");
        let has_tracked = is_dir && indexed.iter().any(|p| p.starts_with(&prefix));
        if ig.is_ignored(&rel, is_dir) && !has_tracked {
            out.push(if is_dir { format!("{rel}/") } else { rel });
        } else if is_dir {
            if !matching_mode && !has_tracked && dir_has_only_ignored(work, &path, indexed, ig)? {
                out.push(format!("{rel}/"));
            } else {
                ignored_rec(work, &path, indexed, ig, matching_mode, out)?;
            }
        }
    }
    Ok(())
}

fn label(code: char) -> &'static str {
    match code {
        'A' => "new file:",
        'D' => "deleted:",
        'R' => "renamed:",
        'T' => "typechange:",
        _ => "modified:",
    }
}

/// Long-format report (git-status default output).
pub fn write_long(out: &mut impl Write, d: &StatusData, mode: Untracked) -> CliResult<()> {
    match (&d.branch, &d.head_abbrev) {
        (Some(b), _) => writeln!(out, "On branch {b}")?,
        (None, Some(h)) => writeln!(out, "HEAD detached at {h}")?,
        (None, None) => writeln!(out, "Not currently on any branch.")?,
    }
    let fixed = d.unmerged.is_empty();
    match &d.whence {
        Whence::Commit => {}
        Whence::Merge => {
            if fixed {
                writeln!(out, "All conflicts fixed but you are still merging.")?;
                writeln!(out, "  (use \"git commit\" to conclude merge)")?;
            } else {
                writeln!(out, "You have unmerged paths.")?;
                writeln!(out, "  (fix conflicts and run \"git commit\")")?;
                writeln!(out, "  (use \"git merge --abort\" to abort the merge)")?;
            }
            writeln!(out)?;
        }
        Whence::CherryPick(c) | Whence::Revert(c) => {
            let (doing, cmd) = if matches!(d.whence, Whence::CherryPick(_)) {
                ("cherry-picking", "cherry-pick")
            } else {
                ("reverting", "revert")
            };
            writeln!(out, "You are currently {doing} commit {c}.")?;
            if fixed {
                writeln!(out, "  (all conflicts fixed: run \"git {cmd} --continue\")")?;
            } else {
                writeln!(out, "  (fix conflicts and run \"git {cmd} --continue\")")?;
            }
            writeln!(out, "  (use \"git {cmd} --skip\" to skip this patch)")?;
            writeln!(
                out,
                "  (use \"git {cmd} --abort\" to cancel the {cmd} operation)"
            )?;
            writeln!(out)?;
        }
    }
    // git shows the unstage hints only outside a merge / cherry-pick.
    let plain = matches!(d.whence, Whence::Commit | Whence::Revert(_));
    let use_color = crate::cmd::ergonomics::should_use_color(None);
    let (green, red, reset) = if use_color {
        ("\x1b[32m", "\x1b[31m", "\x1b[m")
    } else {
        ("", "", "")
    };
    if d.initial {
        writeln!(out, "\nNo commits yet\n")?;
    }
    if !d.staged.is_empty() {
        writeln!(out, "Changes to be committed:")?;
        if !plain {
        } else if d.initial {
            writeln!(out, "  (use \"git rm --cached <file>...\" to unstage)")?;
        } else {
            writeln!(out, "  (use \"git restore --staged <file>...\" to unstage)")?;
        }
        for (p, c) in &d.staged {
            if *c == 'R'
                && let Some((old, _)) = d.staged_renames.get(p)
            {
                writeln!(
                    out,
                    "\t{green}{:<12}{} -> {}{reset}",
                    label(*c),
                    d.show(old),
                    d.show(p)
                )?;
            } else {
                writeln!(out, "\t{green}{:<12}{}{reset}", label(*c), d.show(p))?;
            }
        }
        writeln!(out)?;
    }
    if !d.unmerged.is_empty() {
        writeln!(out, "Unmerged paths:")?;
        if plain && !d.initial {
            writeln!(out, "  (use \"git restore --staged <file>...\" to unstage)")?;
        }
        if d.unmerged.values().any(|w| w.contains("deleted")) {
            writeln!(
                out,
                "  (use \"git add/rm <file>...\" as appropriate to mark resolution)"
            )?;
        } else {
            writeln!(out, "  (use \"git add <file>...\" to mark resolution)")?;
        }
        for (p, w) in &d.unmerged {
            writeln!(out, "\t{red}{:<17}{}{reset}", format!("{w}:"), d.show(p))?;
        }
        writeln!(out)?;
    }
    if !d.unstaged.is_empty() {
        writeln!(out, "Changes not staged for commit:")?;
        if d.unstaged.values().any(|c| *c == 'D') {
            writeln!(
                out,
                "  (use \"git add/rm <file>...\" to update what will be committed)"
            )?;
        } else {
            writeln!(
                out,
                "  (use \"git add <file>...\" to update what will be committed)"
            )?;
        }
        writeln!(
            out,
            "  (use \"git restore <file>...\" to discard changes in working directory)"
        )?;
        for (p, c) in &d.unstaged {
            let suffix = d
                .submodule_states
                .get(p)
                .filter(|st| st.is_dirty())
                .map(|st| st.long_suffix())
                .unwrap_or_default();
            writeln!(
                out,
                "\t{red}{:<12}{}{}{reset}",
                label(*c),
                d.show(p),
                suffix
            )?;
        }
        writeln!(out)?;
    }
    if !d.untracked.is_empty() {
        writeln!(out, "Untracked files:")?;
        writeln!(
            out,
            "  (use \"git add <file>...\" to include in what will be committed)"
        )?;
        for p in &d.untracked {
            writeln!(out, "\t{red}{}{reset}", d.show(p))?;
        }
        writeln!(out)?;
    }
    if !d.ignored.is_empty() {
        writeln!(out, "Ignored files:")?;
        writeln!(
            out,
            "  (use \"git add -f <file>...\" to include in what will be committed)"
        )?;
        for p in &d.ignored {
            writeln!(out, "\t{}", d.show(p))?;
        }
        writeln!(out)?;
    }
    if !d.staged.is_empty() && mode == Untracked::No {
        writeln!(
            out,
            "Untracked files not listed (use -u option to show untracked files)"
        )?;
    }
    if d.staged.is_empty() {
        if !d.unstaged.is_empty() || !d.unmerged.is_empty() {
            writeln!(
                out,
                "no changes added to commit (use \"git add\" and/or \"git commit -a\")"
            )?;
        } else if !d.untracked.is_empty() {
            writeln!(
                out,
                "nothing added to commit but untracked files present (use \"git add\" to track)"
            )?;
        } else if d.initial {
            writeln!(
                out,
                "nothing to commit (create/copy files and use \"git add\" to track)"
            )?;
        } else if mode == Untracked::No {
            writeln!(out, "nothing to commit (use -u to show untracked files)")?;
        } else {
            writeln!(out, "nothing to commit, working tree clean")?;
        }
    }
    Ok(())
}

/// Collect + print the long status (used after `stash apply`/`pop`).
pub fn print_long_status(repo: &Repository) -> CliResult<()> {
    let d = collect(repo, Untracked::Normal)?;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    write_long(&mut out, &d, Untracked::Normal)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_index::{CE_EXTENDED, CE_SKIP_WORKTREE, IndexEntry};
    use arks_object::{Commit, Signature};
    use arks_store::ObjectStore;

    fn file_entry(path: &str, oid: Oid, skip: bool) -> IndexEntry {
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
            flags: (path.len().min(0x0fff)) as u16 | if skip { CE_EXTENDED } else { 0 },
            flags_extended: skip.then_some(CE_SKIP_WORKTREE),
            path: path.to_owned(),
        }
    }

    #[test]
    fn check_worktree_skips_sparse_and_skip_worktree_entries() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        let oid = Oid::from_bytes(arks_oid::OidKind::Sha1, &[0xaa; 20]).unwrap();
        let skipped = file_entry("missing_skipped.txt", oid, true);
        let sparse_dir = IndexEntry::sparse_dir("excluded/".to_owned(), oid);

        let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
        let sub_ignore = SubmoduleIgnoreConfig::default();
        let ctx = WorktreeCheckCtx {
            repo: &repo,
            work: dir.path(),
            eol_cfg: &eol_cfg,
            cwd_is_work: false,
            format: arks_store::ObjectFormat::Sha1,
            check_filemode: false,
            check_symlinks: true,
            index_mtime: None,
            sub_ignore: &sub_ignore,
            cli_ignore_submodules: None,
            depth: 0,
        };
        assert_eq!(check_worktree_entry(ctx, &skipped).unwrap(), (None, None));
        assert_eq!(
            check_worktree_entry(ctx, &sparse_dir).unwrap(),
            (None, None)
        );
    }

    #[test]
    fn sparse_head_diff_short_circuits_equal_and_descends_changed_subtrees() {
        let dir = tempfile::tempdir().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let fmt = repo.object_format();

        let b_root = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"root".to_vec()))
            .unwrap();
        let b_a1 = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"a1".to_vec()))
            .unwrap();
        let b_a1_mod = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"a1-mod".to_vec()))
            .unwrap();
        let b_b1 = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"b1".to_vec()))
            .unwrap();
        let b_cone = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"cone".to_vec()))
            .unwrap();
        let b_cone_mod = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"cone-mod".to_vec()))
            .unwrap();

        let head_entries = vec![
            file_entry("a/f1.txt", b_a1, false),
            file_entry("b/f1.txt", b_b1, false),
            file_entry("cone/f1.txt", b_cone, false),
            file_entry("root.txt", b_root, false),
        ];
        let (head_tree, head_ct) =
            crate::write_tree::write_tree_and_cache_tree(repo.store_mut(), &head_entries, fmt)
                .unwrap();
        let a_tree_oid = head_ct
            .subtrees
            .iter()
            .find(|s| s.name == "a")
            .and_then(|s| s.oid)
            .unwrap();
        let b_tree_oid = head_ct
            .subtrees
            .iter()
            .find(|s| s.name == "b")
            .and_then(|s| s.oid)
            .unwrap();

        let sig = Signature {
            name: "T".into(),
            email: "t@e".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: head_tree,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "init\n".into(),
        };
        let head_commit = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();

        // 1. Clean sparse index matching HEAD.
        let clean_sparse = vec![
            IndexEntry::sparse_dir("a/".to_owned(), a_tree_oid),
            IndexEntry::sparse_dir("b/".to_owned(), b_tree_oid),
            file_entry("cone/f1.txt", b_cone, false),
            file_entry("root.txt", b_root, false),
        ];
        let mut staged = BTreeMap::new();
        diff_head_vs_sparse_index(&repo, Some(&head_commit), &clean_sparse, &mut staged).unwrap();
        assert!(staged.is_empty());

        // 2. Modified file inside cone + modified sparse subtree `a/` while `b/` stays equal.
        let a_mod_tree = Tree::new(vec![arks_object::TreeEntry {
            mode: TreeMode::File,
            name: "f1.txt".into(),
            oid: b_a1_mod,
        }])
        .unwrap();
        let a_mod_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, a_mod_tree.encode().unwrap()),
            )
            .unwrap();
        let dirty_sparse = vec![
            IndexEntry::sparse_dir("a/".to_owned(), a_mod_oid),
            IndexEntry::sparse_dir("b/".to_owned(), b_tree_oid),
            file_entry("cone/f1.txt", b_cone_mod, false),
            file_entry("root.txt", b_root, false),
        ];
        let mut staged2 = BTreeMap::new();
        diff_head_vs_sparse_index(&repo, Some(&head_commit), &dirty_sparse, &mut staged2).unwrap();
        assert_eq!(staged2.len(), 2);
        assert_eq!(staged2.get("a/f1.txt"), Some(&'M'));
        assert_eq!(staged2.get("cone/f1.txt"), Some(&'M'));
    }
}
