//! `arks sparse-checkout`: init, set, add, list, disable, reapply and
//! check-rules in cone and non-cone mode (skip-worktree outside the rules).
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout>

use crate::cmd::shared::{file_times, index_stat_matches};
use crate::error::{CliError, CliResult};
use crate::util::{
    expand_index_if_sparse, expand_sparse_entries_matching, open_repo, read_index_raw, work_tree,
    write_index, write_index_with_cache_tree,
};
use arks_index::{CE_EXTENDED, CE_INTENT_TO_ADD, CE_SKIP_WORKTREE, IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_store::ObjectStore;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: git sparse-checkout (init | list | set | add | reapply | disable | check-rules) [<options>]";

pub fn cmd_sparse_checkout(args: &[String]) -> CliResult<()> {
    // Every subcommand and option of `git sparse-checkout -h`.
    // Cite: https://git-scm.com/docs/git-sparse-checkout
    use crate::cmd::opt_parse::{Mode, parse};
    use crate::cmd::porcelain_opts as t;
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(CliError::Exit(
            129,
            format!("error: need a subcommand\n{USAGE}\n"),
        ));
    };
    let rest = &args[1..];
    let p = |defs| {
        parse(
            &format!("sparse-checkout {sub}"),
            rest,
            defs,
            Mode::default(),
        )
    };
    match sub {
        "init" => {
            let p = p(t::SPARSE_CHECKOUT__INIT)?;
            sparse_init(p.flag("cone") != Some(false), p.flag("sparse-index"))
        }
        "set" | "add" => {
            let defs = if sub == "set" {
                t::SPARSE_CHECKOUT__SET
            } else {
                t::SPARSE_CHECKOUT__ADD
            };
            let p = p(defs)?;
            let mut pats = p.args();
            pats.extend(p.after_dashdash());
            if p.on("stdin") {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
                pats.extend(
                    s.lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty()),
                );
            }
            let repo = open_repo()?;
            let existing_cone = config_bool(&repo, "core.sparseCheckoutCone").unwrap_or(true);
            if sub == "add" {
                if config_bool(&repo, "core.sparseCheckout") != Some(true) {
                    return Err(CliError::fatal("no sparse-checkout to add to"));
                }
                let old = fs::read_to_string(repo.git_dir().join("info/sparse-checkout"))
                    .unwrap_or_default();
                let mut all: Vec<String> = if existing_cone {
                    cone_dirs_from_patterns(&old)
                } else {
                    old.lines().map(String::from).collect()
                };
                all.extend(pats);
                drop(repo);
                return sparse_set(&all, existing_cone, None);
            }
            let cone = p.flag("cone").unwrap_or(existing_cone);
            drop(repo);
            sparse_set(&pats, cone, p.flag("sparse-index"))
        }
        "list" => {
            let _ = p(&[])?;
            sparse_list()
        }
        "disable" => {
            let _ = p(&[])?;
            sparse_disable()
        }
        "reapply" => {
            let p = p(t::SPARSE_CHECKOUT__REAPPLY)?;
            sparse_reapply(p.flag("cone"), p.flag("sparse-index"))
        }
        "check-rules" => {
            let p = p(t::SPARSE_CHECKOUT__CHECK_RULES)?;
            check_rules(p.on("-z"), p.flag("cone"), p.value("rules-file"))
        }
        other => Err(CliError::Exit(
            129,
            format!("error: unknown subcommand: `{other}'\n{USAGE}\n"),
        )),
    }
}

fn validate_sparse_index_cone(cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    if !cone && sparse_index == Some(true) {
        return Err(CliError::fatal("cannot use --sparse-index with --no-cone"));
    }
    Ok(())
}

fn check_sparse_locks(repo: &arks_repo::Repository) -> CliResult<()> {
    // SPARSE-001 (M20 Cx-3): concurrent sparse-checkout cone file rewrite.
    // Cite: https://git-scm.com/docs/git-sparse-checkout + layout info/sparse-checkout
    let sparse_lock = repo.git_dir().join("info/sparse-checkout.lock");
    if sparse_lock.is_file() {
        return Err(CliError::Msg(format!(
            "Unable to create '{}' (SPARSE-001 — concurrent sparse-checkout cone edits fail-closed)",
            sparse_lock.display()
        )));
    }
    let index_lock = arks_index::index_lock_path(&repo.index_path());
    if index_lock.is_file() {
        return Err(CliError::Msg(format!(
            "{} (MISC-018 / MISC-008 — sparse-checkout set/reapply under index.lock refuse; parallel cone vs materialize)",
            index_lock.display()
        )));
    }
    Ok(())
}

fn sparse_init(cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    validate_sparse_index_cone(cone, sparse_index)?;
    let repo = open_repo()?;
    check_sparse_locks(&repo)?;
    crate::cmd::config::read_to_edit(&local_config_path(&repo))?;
    let info = repo.git_dir().join("info");
    fs::create_dir_all(&info)?;
    let path = info.join("sparse-checkout");
    let pats: Vec<String> = if path.is_file() {
        let existing = fs::read_to_string(&path)?;
        if cone {
            cone_dirs_from_patterns(&existing)
        } else {
            existing.lines().map(String::from).collect()
        }
    } else {
        // Baseline for both modes: everything at the root, no subdirectories.
        fs::write(&path, "/*\n!/*/\n")?;
        if cone {
            Vec::new()
        } else {
            vec!["/*".into(), "!/*/".into()]
        }
    };
    drop(repo);
    sparse_set(&pats, cone, sparse_index)
}

fn sparse_set(pats: &[String], cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    validate_sparse_index_cone(cone, sparse_index)?;
    let mut repo = open_repo()?;
    check_sparse_locks(&repo)?;
    let cfg_path = local_config_path(&repo);
    set_config_bool_at(&cfg_path, "core.sparseCheckout", true)?;
    set_config_bool_at(&cfg_path, "core.sparseCheckoutCone", cone)?;
    let use_sparse_index = if !cone {
        if config_bool(&repo, "index.sparse") == Some(true) {
            set_config_bool_at(&cfg_path, "index.sparse", false)?;
        }
        false
    } else if let Some(si) = sparse_index {
        set_config_bool_at(&cfg_path, "index.sparse", si)?;
        si
    } else {
        config_bool(&repo, "index.sparse").unwrap_or(false)
    };
    let dirs: Vec<&str> = pats
        .iter()
        .map(|d| d.trim_matches('/'))
        .filter(|d| !d.is_empty())
        .collect();
    let lines: Vec<String> = if cone {
        cone_patterns(&dirs)
    } else if pats.is_empty() {
        vec!["/*".into(), "!/*/".into()]
    } else {
        pats.to_vec()
    };
    let info = repo.git_dir().join("info");
    fs::create_dir_all(&info)?;
    fs::write(info.join("sparse-checkout"), lines.join("\n") + "\n")?;
    let work = work_tree(&repo)?;
    let had_index_file = repo.index_path().is_file();
    let mut index = read_index_raw(&repo)?;
    // Before modifying cones on an already-sparse index, expand only sparse dirs
    // whose prefix overlaps the new cone (or expand the full index when switching
    // to --no-sparse-index / --no-cone).
    if cone && use_sparse_index {
        if index.has_sparse_dirs() {
            let _ = expand_sparse_entries_matching(&repo, &mut index, |d| dir_in_cone(d, &dirs))?;
        }
    } else if index.is_sparse() {
        let _ = expand_index_if_sparse(&repo, &mut index)?;
        index.set_sparse_marker(false);
    }
    if !had_index_file && index.entries.is_empty() {
        return Ok(());
    }
    // skip-worktree uses CE_EXTENDED -> index version >= 3 (gitformat-index).
    if index.version < 3 {
        index.version = 3;
    }
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for entry in &mut index.entries {
        if entry.stage() != 0 || entry.is_sparse_dir() {
            continue;
        }
        let included = if cone {
            path_in_cone(&entry.path, &dirs)
        } else {
            matches_patterns(&entry.path, &lines)
        };
        let abs = work.join(&entry.path);
        if !included {
            if entry.mode == 0o160000 {
                continue;
            }
            // Files with local changes stay (git warns and leaves them).
            if is_worktree_entry_dirty(&repo, &work, &eol_cfg, entry, &abs) {
                continue;
            }
            set_skip_worktree(entry, true);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                let _ = fs::remove_file(&abs);
                if let Some(parent) = abs.parent() {
                    let _ = remove_empty_parents(parent, &work);
                }
            }
        } else {
            let was_skipped = entry.is_skip_worktree();
            set_skip_worktree(entry, false);
            if was_skipped {
                materialize_entry(&repo, &work, &eol_cfg, entry)?;
            }
        }
    }
    if !arks_index::entries_sorted(&index.entries) {
        sort_entries(&mut index.entries);
    }
    if cone && use_sparse_index {
        let format = repo.object_format();
        let _ = index.collapse_to_sparse(
            |d| dir_in_cone(d, &dirs),
            |items| build_tree_object(&mut repo, format, items),
        )?;
    } else {
        index.set_sparse_marker(false);
    }
    persist_index_with_optional_cache_tree(&mut repo, &index)?;
    Ok(())
}

/// Put the sparsity back after a verb that rebuilt the index or rewrote the
/// work tree (`reset`, `stash`, the sequencer, `merge`): in a sparse checkout
/// an entry outside the patterns gets its skip-worktree bit again and its
/// unmodified file is removed. Files with local changes and unmerged paths
/// stay as they are (git-sparse-checkout(1), "reapply").
pub(crate) fn restore_sparsity() -> CliResult<()> {
    let Ok(repo) = open_repo() else {
        return Ok(());
    };
    restore_sparsity_in(&repo)
}

/// A new workspace of a sparse checkout follows its sparse patterns (#981), as
/// `git worktree add` does: the patterns file and the worktree's sparse settings
/// are copied, and the entries outside them get the skip-worktree bit and leave
/// the work tree. Nothing happens when `src` is not sparse.
pub(crate) fn inherit_sparsity(src: &arks_repo::Repository, new_work_tree: &Path) -> CliResult<()> {
    if !is_sparse(src) {
        return Ok(());
    }
    let Ok(patterns) = fs::read(src.git_dir().join("info/sparse-checkout")) else {
        return Ok(());
    };
    let new_repo = arks_repo::Repository::discover(new_work_tree)?;
    let info = new_repo.git_dir().join("info");
    fs::create_dir_all(&info)?;
    fs::write(info.join("sparse-checkout"), patterns)?;
    if new_repo.git_dir() != new_repo.common_dir() {
        // Per-worktree settings, as `git sparse-checkout` writes them.
        let cone = config_bool(src, "core.sparseCheckoutCone").unwrap_or(true);
        let cfg = new_repo.git_dir().join("config.worktree");
        let mut text = crate::cmd::config::read_to_edit(&cfg)?;
        text = config_set_simple(&text, "core.sparseCheckout", "true")?;
        text = config_set_simple(
            &text,
            "core.sparseCheckoutCone",
            if cone { "true" } else { "false" },
        )?;
        fs::write(&cfg, text)?;
    }
    restore_sparsity_in(&new_repo)
}

fn restore_sparsity_in(repo: &arks_repo::Repository) -> CliResult<()> {
    if !is_sparse(repo) || !repo.index_path().is_file() {
        return Ok(());
    }
    let Ok(work) = work_tree(repo) else {
        return Ok(());
    };
    let text = fs::read_to_string(repo.git_dir().join("info/sparse-checkout")).unwrap_or_default();
    let cone = config_bool(repo, "core.sparseCheckoutCone").unwrap_or(true);
    let dirs = cone_dirs_from_patterns(&text);
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let mut index = read_index_raw(repo)?;
    let unmerged: HashSet<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let mut changed = false;
    for entry in &mut index.entries {
        if entry.stage() != 0
            || entry.is_sparse_dir()
            || entry.is_skip_worktree()
            || entry.mode == 0o160000
            || unmerged.contains(&entry.path)
        {
            continue;
        }
        let included = if cone {
            path_in_cone(&entry.path, &dirs)
        } else {
            matches_patterns(&entry.path, &lines)
        };
        if included {
            continue;
        }
        let abs = work.join(&entry.path);
        let present = fs::symlink_metadata(&abs)
            .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink());
        if present && is_worktree_entry_dirty(repo, &work, &eol_cfg, entry, &abs) {
            continue;
        }
        set_skip_worktree(entry, true);
        changed = true;
        if present {
            let _ = fs::remove_file(&abs);
            if let Some(parent) = abs.parent() {
                let _ = remove_empty_parents(parent, &work);
            }
        }
    }
    if !changed {
        return Ok(());
    }
    if index.version < 3 {
        index.version = 3;
    }
    write_index(repo, &index)
}

/// Run `verb` and put the sparsity of a sparse checkout back afterwards,
/// whether it succeeded or stopped (a conflict leaves the rest of the tree
/// sparse as well).
fn keeping_sparsity(verb: fn(&[String]) -> CliResult<()>, args: &[String]) -> CliResult<()> {
    let result = verb(args);
    let restored = restore_sparsity();
    result.and(restored)
}

/// `am` rewrites the whole tree here, so the sparsity is put back in full.
/// Git 2.55 leaves a file that a patch changed outside the patterns in the
/// work tree; here it goes back to skip-worktree like the rest.
pub fn cmd_am(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_am, args)
}

pub fn cmd_reset(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_reset, args)
}

pub fn cmd_stash(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_stash, args)
}

pub fn cmd_cherry_pick(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_cherry_pick, args)
}

pub fn cmd_revert(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_revert, args)
}

pub fn cmd_rebase(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_rebase, args)
}

pub fn cmd_merge(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_merge, args)
}

pub fn cmd_pull(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_pull, args)
}

pub fn cmd_checkout(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_checkout, args)
}

pub fn cmd_switch(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_switch, args)
}

fn build_tree_object(
    repo: &mut arks_repo::Repository,
    format: arks_store::ObjectFormat,
    items: &[(u32, &str, Oid)],
) -> Result<Oid, arks_index::IndexError> {
    let mut tree_entries = Vec::with_capacity(items.len());
    for &(mode, name, oid) in items {
        let tm = TreeMode::from_index_mode(mode)
            .map_err(|e| arks_index::IndexError::Corrupt(e.to_string()))?;
        tree_entries.push(TreeEntry {
            mode: tm,
            name: name.to_owned(),
            oid,
        });
    }
    let tree =
        Tree::new(tree_entries).map_err(|e| arks_index::IndexError::Corrupt(e.to_string()))?;
    let payload = tree
        .encode()
        .map_err(|e| arks_index::IndexError::Corrupt(e.to_string()))?;
    let obj = RawObject::new(ObjectKind::Tree, payload);
    repo.store_mut()
        .put(format, &obj)
        .map_err(|e| arks_index::IndexError::Io(e.to_string()))
}

fn is_worktree_entry_dirty(
    repo: &arks_repo::Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    entry: &IndexEntry,
    abs: &Path,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(abs) else {
        return false;
    };
    let ft = meta.file_type();
    if !ft.is_file() && !ft.is_symlink() {
        return false;
    }
    let is_link = ft.is_symlink();
    if is_link != (entry.mode == 0o120000) {
        return true;
    }
    if !is_link && index_stat_matches(entry, &meta) {
        return false;
    }
    if is_link {
        let Ok(bytes) = crate::cmd::shared::read_link_git_bytes(abs) else {
            return false;
        };
        RawObject::new(ObjectKind::Blob, bytes)
            .oid(repo.object_format())
            .ok()
            != Some(entry.oid)
    } else {
        let bytes = match fs::read(abs) {
            Ok(b) => b,
            Err(_) => return false,
        };
        eol_cfg
            .worktree_blob_oid(repo, work, &entry.path, Some(&entry.oid), &bytes)
            .ok()
            != Some(entry.oid)
    }
}

fn materialize_entry(
    repo: &arks_repo::Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    entry: &mut IndexEntry,
) -> CliResult<()> {
    if entry.mode == 0o160000 {
        return Ok(());
    }
    let abs = work.join(&entry.path);
    if fs::symlink_metadata(&abs).is_ok() {
        return Ok(());
    }
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = repo.get_object(&entry.oid)?.payload;
    if entry.mode == 0o120000 {
        #[cfg(unix)]
        {
            let target = String::from_utf8_lossy(&payload).into_owned();
            std::os::unix::fs::symlink(&target, &abs)?;
        }
        #[cfg(not(unix))]
        fs::write(&abs, &payload)?;
    } else {
        let out = eol_cfg.normalize_checkout(work, repo.common_dir(), &entry.path, &payload);
        fs::write(&abs, out.as_ref())?;
        #[cfg(unix)]
        if entry.mode == 0o100755 {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&abs)?.permissions();
            perms.set_mode(perms.mode() | 0o111);
            fs::set_permissions(&abs, perms)?;
        }
    }
    if let Ok(meta) = fs::symlink_metadata(&abs) {
        let (cs, cn, ms, mn) = file_times(&meta);
        entry.ctime_sec = cs;
        entry.ctime_nsec = cn;
        entry.mtime_sec = ms;
        entry.mtime_nsec = mn;
        entry.size = meta.len().min(u32::MAX as u64) as u32;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            entry.dev = meta.dev() as u32;
            entry.ino = meta.ino() as u32;
            entry.uid = meta.uid();
            entry.gid = meta.gid();
        }
    }
    Ok(())
}

fn persist_index_with_optional_cache_tree(
    repo: &mut arks_repo::Repository,
    index: &arks_index::Index,
) -> CliResult<()> {
    let clean_stage0 = !index.entries.is_empty()
        && index
            .entries
            .iter()
            .all(|e| e.stage() == 0 && e.flags_extended.is_none_or(|f| f & CE_INTENT_TO_ADD == 0));
    if clean_stage0 {
        let format = repo.object_format();
        if let Ok((_oid, ct)) =
            crate::write_tree::write_tree_and_cache_tree(repo.store_mut(), &index.entries, format)
        {
            return write_index_with_cache_tree(repo, index, &ct);
        }
    }
    write_index(repo, index)
}

/// Non-cone patterns (gitignore syntax, last match wins, `!` negates).
fn matches_patterns(path: &str, lines: &[String]) -> bool {
    let mut included = false;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (neg, pat) = match line.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, line),
        };
        let dir_only = pat.ends_with('/');
        let pat = pat.trim_end_matches('/');
        let anchored = pat.starts_with('/') || pat.contains('/');
        let pat = pat.trim_start_matches('/');
        let comps: Vec<&str> = path.split('/').collect();
        let hit = if anchored {
            // Match the whole path or one of its leading directories.
            (1..=comps.len()).any(|n| {
                let prefix = comps[..n].join("/");
                let is_dir = n < comps.len();
                (!dir_only || is_dir) && glob_path(pat, &prefix)
            })
        } else {
            comps.iter().enumerate().any(|(i, c)| {
                let is_dir = i + 1 < comps.len();
                (!dir_only || is_dir) && glob_path(pat, c)
            })
        };
        if hit {
            included = !neg;
        }
    }
    included
}

/// fnmatch with FNM_PATHNAME: `*` and `?` do not cross `/`.
fn glob_path(pat: &str, s: &str) -> bool {
    fn rec(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len())
                .take_while(|i| *i == 0 || t[i - 1] != '/')
                .any(|i| rec(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && t[0] != '/' && rec(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && rec(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    rec(&p, &t)
}

fn config_bool(repo: &arks_repo::Repository, key: &str) -> Option<bool> {
    let cfg_path = local_config_path(repo);
    if let (Some((section, name)), Ok(text)) = (key.rsplit_once('.'), fs::read_to_string(&cfg_path))
        && let Some(v) = config_get_simple(&text, section, name)
    {
        return Some(matches!(
            v.to_ascii_lowercase().as_str(),
            "true" | "yes" | "on" | "1"
        ));
    }
    arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get(key)
        .map(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
}

pub(crate) fn is_sparse(repo: &arks_repo::Repository) -> bool {
    config_bool(repo, "core.sparseCheckout") == Some(true)
}

fn sparse_list() -> CliResult<()> {
    let repo = open_repo()?;
    if !is_sparse(&repo) {
        return Err(CliError::fatal("this worktree is not sparse"));
    }
    let path = repo.git_dir().join("info/sparse-checkout");
    if !path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&path)?;
    let cone = config_bool(&repo, "core.sparseCheckoutCone").unwrap_or(true);
    if cone {
        let dirs = cone_dirs_from_patterns(&text);
        for d in &dirs {
            println!("{d}");
        }
    } else {
        print!("{text}");
    }
    Ok(())
}

fn sparse_disable() -> CliResult<()> {
    let mut repo = open_repo()?;
    check_sparse_locks(&repo)?;
    crate::cmd::config::read_to_edit(&local_config_path(&repo))?;
    let work = work_tree(&repo)?;
    let had_index_file = repo.index_path().is_file();
    let mut index = read_index_raw(&repo)?;
    let _ = expand_index_if_sparse(&repo, &mut index)?;
    index.set_sparse_marker(false);
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for entry in &mut index.entries {
        if entry.stage() != 0 {
            continue;
        }
        let was_skipped = entry.is_skip_worktree();
        set_skip_worktree(entry, false);
        if was_skipped {
            materialize_entry(&repo, &work, &eol_cfg, entry)?;
        }
    }
    let cfg_path = local_config_path(&repo);
    set_config_bool_at(&cfg_path, "core.sparseCheckout", false)?;
    unset_config_key_at(&cfg_path, "index.sparse")?;
    if had_index_file || !index.entries.is_empty() {
        persist_index_with_optional_cache_tree(&mut repo, &index)?;
    }
    Ok(())
}

fn sparse_reapply(cone: Option<bool>, sparse_index: Option<bool>) -> CliResult<()> {
    let repo = open_repo()?;
    if !is_sparse(&repo) {
        return Err(CliError::fatal(
            "must be in a sparse-checkout to reapply sparsity patterns",
        ));
    }
    let path = repo.git_dir().join("info/sparse-checkout");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let was_cone = config_bool(&repo, "core.sparseCheckoutCone").unwrap_or(true);
    let cone = cone.unwrap_or(was_cone);
    validate_sparse_index_cone(cone, sparse_index)?;
    let pats: Vec<String> = if cone {
        cone_dirs_from_patterns(&text)
    } else {
        text.lines().map(String::from).collect()
    };
    drop(repo);
    sparse_set(&pats, cone, sparse_index)
}

/// `check-rules`: print the paths from stdin that the rules include.
fn check_rules(nul: bool, cone: Option<bool>, rules_file: Option<String>) -> CliResult<()> {
    let repo = open_repo()?;
    let (text, default_cone) = match &rules_file {
        Some(f) => (
            fs::read_to_string(f)
                .map_err(|_| CliError::fatal("unable to load existing sparse-checkout patterns"))?,
            true,
        ),
        None => {
            let t = fs::read_to_string(repo.git_dir().join("info/sparse-checkout"))
                .map_err(|_| CliError::fatal("unable to load existing sparse-checkout patterns"))?;
            let c = config_bool(&repo, "core.sparseCheckoutCone").unwrap_or(true);
            (t, c)
        }
    };
    let cone = cone.unwrap_or(default_cone);
    let lines: Vec<String> = if cone && rules_file.is_some() {
        // A rules file in cone mode lists directories.
        let dirs: Vec<&str> = text
            .lines()
            .map(|l| l.trim().trim_matches('/'))
            .filter(|l| !l.is_empty())
            .collect();
        cone_patterns(&dirs)
    } else {
        text.lines().map(String::from).collect()
    };
    let dirs = cone_dirs_from_patterns(&lines.join("\n"));
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
    let sep = if nul { '\0' } else { '\n' };
    for path in input.split(sep).filter(|p| !p.is_empty()) {
        let hit = if cone {
            path_in_cone(path, &dirs)
        } else {
            matches_patterns(path, &lines)
        };
        if hit {
            print!("{path}{sep}");
        }
    }
    Ok(())
}

/// Parse recursive cone directories from a cone-mode `info/sparse-checkout` file,
/// omitting parent-only prefix entries paired with `!/<parent>/*/`.
fn cone_dirs_from_patterns(text: &str) -> Vec<String> {
    let mut parent_only: HashSet<String> = HashSet::new();
    let mut positive: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line == "/*" || line == "!/*/" {
            continue;
        }
        if let Some(rest) = line.strip_prefix("!/") {
            if let Some(parent) = rest.strip_suffix("/*/") {
                let p = parent.trim_matches('/');
                if !p.is_empty() {
                    parent_only.insert(p.to_owned());
                }
            }
            continue;
        }
        if line.starts_with('!') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('/') {
            let d = rest.trim_matches('/');
            if !d.is_empty() && !positive.iter().any(|x| x == d) {
                positive.push(d.to_owned());
            }
        }
    }
    positive
        .into_iter()
        .filter(|d| !parent_only.contains(d))
        .collect()
}

fn cone_patterns(dirs: &[&str]) -> Vec<String> {
    // Pin Git 2.39 cone file: `/*`, `!/*/`, then `/dir/` per directory
    // (recursive membership is implied by cone mode — no `/**` lines).
    // Cite: https://git-scm.com/docs/git-sparse-checkout
    // Each directory's strict ancestors appear as `/<parent>/` plus `!/<parent>/*/`.
    let mut out: Vec<String> = vec!["/*".into(), "!/*/".into()];
    let mut normalized: Vec<String> = Vec::new();
    for d in dirs {
        let d = d.trim_matches('/');
        if !d.is_empty() && !normalized.iter().any(|x| x == d) {
            normalized.push(d.to_owned());
        }
    }
    normalized.sort();
    // Drop redundant descendants already covered by an explicit recursive ancestor.
    let mut recursive: Vec<String> = Vec::new();
    for d in normalized {
        if !recursive.iter().any(|p| d.starts_with(&format!("{p}/"))) {
            recursive.push(d);
        }
    }
    let recursive_set: HashSet<&str> = recursive.iter().map(String::as_str).collect();
    let mut all: Vec<String> = Vec::new();
    for d in &recursive {
        let parts: Vec<&str> = d.split('/').collect();
        for n in 1..=parts.len() {
            let p = parts[..n].join("/");
            if !all.contains(&p) {
                all.push(p);
            }
        }
    }
    all.sort();
    for p in &all {
        out.push(format!("/{p}/"));
        if !recursive_set.contains(p.as_str()) {
            out.push(format!("!/{p}/*/"));
        }
    }
    out
}

/// Returns `true` when `dir_with_slash` (such as `"c/"` or `"c/sub1/"`) is inside
/// the active cone or is an ancestor directory leading to a cone directory.
fn dir_in_cone(dir_with_slash: &str, dirs: &[&str]) -> bool {
    let dir = dir_with_slash.trim_matches('/');
    if dir.is_empty() {
        return true;
    }
    for d in dirs {
        let d = d.trim_matches('/');
        if d.is_empty() {
            continue;
        }
        if dir == d || dir.starts_with(&format!("{d}/")) || d.starts_with(&format!("{dir}/")) {
            return true;
        }
    }
    false
}

fn path_in_cone(path: &str, dirs: &[&str]) -> bool {
    // Cone mode includes root files, recursive contents of every cone directory,
    // and direct sibling files inside ancestor directories along the cone path.
    if !path.contains('/') {
        return true;
    }
    let parent = path.rsplit_once('/').map(|(p, _)| p);
    for d in dirs {
        let d = d.trim_matches('/');
        if d.is_empty() {
            continue;
        }
        if path == d || path.starts_with(&format!("{d}/")) {
            return true;
        }
        if let Some(p) = parent
            && d.starts_with(&format!("{p}/"))
        {
            return true;
        }
    }
    false
}

fn set_skip_worktree(entry: &mut IndexEntry, skip: bool) {
    let flags = entry.flags;
    let mut ext = entry.flags_extended.unwrap_or(0);
    if skip {
        ext |= CE_SKIP_WORKTREE;
        entry.flags = flags | CE_EXTENDED;
        entry.flags_extended = Some(ext);
    } else {
        ext &= !CE_SKIP_WORKTREE;
        if ext == 0 {
            entry.flags = flags & !CE_EXTENDED;
            entry.flags_extended = None;
        } else {
            entry.flags = flags | CE_EXTENDED;
            entry.flags_extended = Some(ext);
        }
    }
}

fn local_config_path(repo: &arks_repo::Repository) -> PathBuf {
    let gd = repo.git_dir().join("config");
    if gd.is_file() {
        gd
    } else {
        repo.common_dir().join("config")
    }
}

fn set_config_bool_at(cfg_path: &Path, key: &str, value: bool) -> CliResult<()> {
    let text = crate::cmd::config::read_to_edit(cfg_path)?;
    let val = if value { "true" } else { "false" };
    let new = config_set_simple(&text, key, val)?;
    fs::write(cfg_path, new)?;
    Ok(())
}

fn unset_config_key_at(cfg_path: &Path, key: &str) -> CliResult<()> {
    let text = crate::cmd::config::read_to_edit(cfg_path)?;
    let (section, name) = key
        .rsplit_once('.')
        .ok_or_else(|| CliError::Usage(format!("bad config key {key}")))?;
    let mut out = String::with_capacity(text.len());
    let mut cur: Option<String> = None;
    let mut changed = false;
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
            out.push_str(line);
            continue;
        }
        if let Some(sec) = &cur
            && sec.eq_ignore_ascii_case(section)
            && t.split_once('=')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        {
            changed = true;
            continue;
        }
        out.push_str(line);
    }
    if changed {
        fs::write(cfg_path, out)?;
    }
    Ok(())
}

fn config_set_simple(text: &str, key: &str, value: &str) -> CliResult<String> {
    let (section, name) = key
        .rsplit_once('.')
        .ok_or_else(|| CliError::Usage(format!("bad config key {key}")))?;
    // Reuse the same append/replace strategy as cmd/config.rs (local only).
    if let Some(existing) = config_get_simple(text, section, name) {
        if existing == value {
            return Ok(text.to_string());
        }
        let mut out = String::new();
        let mut cur: Option<String> = None;
        for line in text.split_inclusive('\n') {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
                out.push_str(line);
                continue;
            }
            if let Some(sec) = &cur
                && sec.eq_ignore_ascii_case(section)
                && t.split_once('=')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            {
                out.push_str(&format!("\t{name} = {value}\n"));
                continue;
            }
            out.push_str(line);
        }
        return Ok(out);
    }
    let mut text = text.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("[{section}]\n\t{name} = {value}\n"));
    Ok(text)
}

fn config_get_simple(text: &str, section: &str, name: &str) -> Option<String> {
    let mut cur: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
            continue;
        }
        if let Some(sec) = &cur
            && sec.eq_ignore_ascii_case(section)
            && let Some((k, v)) = t.split_once('=')
            && k.trim().eq_ignore_ascii_case(name)
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn remove_empty_parents(mut dir: &Path, work: &Path) -> std::io::Result<()> {
    while dir.starts_with(work) && dir != work {
        match fs::remove_dir(dir) {
            Ok(()) => {
                if let Some(parent) = dir.parent() {
                    dir = parent;
                } else {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    Ok(())
}

/// Stage-0 entries that carry the skip-worktree or assume-unchanged bit
/// outside a sparse checkout (a sparse checkout puts its own bits back).
pub(crate) fn protected_entries<'a>(
    repo: &arks_repo::Repository,
    prior: &'a [IndexEntry],
) -> Vec<&'a IndexEntry> {
    if is_sparse(repo) {
        return Vec::new();
    }
    prior
        .iter()
        .filter(|e| e.stage() == 0 && (e.is_skip_worktree() || e.is_assume_unchanged()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuse_sparse_index_with_no_cone() {
        assert!(validate_sparse_index_cone(false, Some(true)).is_err());
        assert!(validate_sparse_index_cone(true, Some(true)).is_ok());
        assert!(validate_sparse_index_cone(false, Some(false)).is_ok());
        assert!(validate_sparse_index_cone(false, None).is_ok());
    }

    #[test]
    fn cone_patterns_and_dirs_roundtrip_nested() {
        let pats = cone_patterns(&["c/sub1"]);
        assert_eq!(pats, vec!["/*", "!/*/", "/c/", "!/c/*/", "/c/sub1/"]);
        let parsed = cone_dirs_from_patterns(&pats.join("\n"));
        assert_eq!(parsed, vec!["c/sub1"]);

        // Explicit parent covers descendant without emitting !/c/*/.
        let pats2 = cone_patterns(&["c", "c/sub1"]);
        assert_eq!(pats2, vec!["/*", "!/*/", "/c/"]);
        assert_eq!(cone_dirs_from_patterns(&pats2.join("\n")), vec!["c"]);
    }

    #[test]
    fn dir_and_path_in_cone_nested_rules() {
        let dirs = ["c/sub1"];
        assert!(path_in_cone("root.txt", &dirs));
        assert!(path_in_cone("c/root_in_c.txt", &dirs));
        assert!(path_in_cone("c/sub1/f1.txt", &dirs));
        assert!(path_in_cone("c/sub1/deep/f.txt", &dirs));
        assert!(!path_in_cone("c/sub2/f2.txt", &dirs));
        assert!(!path_in_cone("a/f1.txt", &dirs));

        assert!(dir_in_cone("c/", &dirs));
        assert!(dir_in_cone("c/sub1/", &dirs));
        assert!(dir_in_cone("c/sub1/deep/", &dirs));
        assert!(!dir_in_cone("c/sub2/", &dirs));
        assert!(!dir_in_cone("a/", &dirs));
    }

    #[test]
    fn config_set_and_unset_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        fs::write(&cfg, "[core]\n\tbare = false\n").unwrap();
        set_config_bool_at(&cfg, "index.sparse", true).unwrap();
        let after_set = fs::read_to_string(&cfg).unwrap();
        assert_eq!(
            config_get_simple(&after_set, "index", "sparse").as_deref(),
            Some("true")
        );
        unset_config_key_at(&cfg, "index.sparse").unwrap();
        let after_unset = fs::read_to_string(&cfg).unwrap();
        assert_eq!(config_get_simple(&after_unset, "index", "sparse"), None);
    }
}
