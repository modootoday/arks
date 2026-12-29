//! `arks sparse-checkout`: init, set, add, list, disable, reapply and
//! check-rules in cone and non-cone mode (skip-worktree outside the rules).
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout>

use crate::cmd::marked::Presence;
use crate::cmd::shared::file_times;
use crate::cmd::sparse_rules::{Cone, SparseRules};
pub(crate) use crate::cmd::sparse_settings::is_sparse;
use crate::cmd::sparse_settings::{self as settings, is_cone, pattern_file};
use crate::cmd::start_directory::remove_empty_parents;
use crate::cmd::switch_tree::worktree_clean;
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
use std::path::Path;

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
            sparse_init(p.flag("cone"), p.flag("sparse-index"))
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
            let existing_cone = mode_for_patterns(&repo);
            if sub == "add" {
                if !is_sparse(&repo) {
                    return Err(CliError::fatal("no sparse-checkout to add to"));
                }
                let old = pattern_file(&repo).ok_or_else(no_patterns)?;
                let rules = SparseRules::read(&repo, &old, existing_cone);
                let old_dirs = rules.cone().map(|cone| cone.dirs());
                let cone = old_dirs.is_some();
                let mut all = old_dirs.unwrap_or_else(|| old.lines().map(String::from).collect());
                all.extend(pats);
                drop(repo);
                return sparse_set(&all, cone, None);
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
    Ok(())
}

/// Whether new patterns are cone patterns when the command line does not say it: as before, and
/// in a cone when the checkout is not sparse yet.
fn mode_for_patterns(repo: &arks_repo::Repository) -> bool {
    !is_sparse(repo) || is_cone(repo)
}

fn no_patterns() -> CliError {
    CliError::fatal("unable to load existing sparse-checkout patterns")
}

fn sparse_init(cone: Option<bool>, sparse_index: Option<bool>) -> CliResult<()> {
    // Primary: https://git-scm.com/docs/git-sparse-checkout
    // `init` writes config and baseline `/*` / `!/*/` (when absent) AND
    // immediately updates the index/worktree to match the sparsity patterns.
    let repo = open_repo()?;
    let cone = cone.unwrap_or_else(|| mode_for_patterns(&repo));
    let has_patterns = pattern_file(&repo).is_some();
    drop(repo);
    sparse_write((!has_patterns).then_some(&[]), cone, sparse_index)
}

fn sparse_set(pats: &[String], cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    sparse_write(Some(pats), cone, sparse_index)
}

/// Write the settings and the patterns, and bring the index and the work tree in line.
/// `None` keeps the patterns that are there.
fn sparse_write(pats: Option<&[String]>, cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    validate_sparse_index_cone(cone, sparse_index)?;
    let mut repo = open_repo()?;
    check_sparse_locks(&repo)?;
    // Before the first setting changes, as in git.
    let _lock = crate::index_lock::keep(&repo)?;
    if !is_sparse(&repo) || is_cone(&repo) != cone {
        settings::set(&repo, "core.sparseCheckoutCone", cone)?;
    }
    settings::set(&repo, "core.sparseCheckout", true)?;
    if !cone && is_index_sparse(&repo) {
        settings::set(&repo, "index.sparse", false)?;
    } else if let Some(si) = sparse_index {
        settings::set(&repo, "index.sparse", si)?;
    }
    if let Some(pats) = pats {
        let dirs: Vec<&str> = pats.iter().map(|d| d.trim_matches('/')).collect();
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
    }
    let rules = SparseRules::read(&repo, &pattern_file(&repo).unwrap_or_default(), cone);
    // Only a cone has directories that are outside with all that is below them.
    let sparse_cone = rules.cone().filter(|_| is_index_sparse(&repo));
    let work = work_tree(&repo)?;
    let records = crate::cmd::file_record::FileRecords::load(&repo)?;
    let had_index_file = repo.index_path().is_file();
    let mut index = read_index_raw(&repo)?;
    // Before modifying cones on an already-sparse index, expand only sparse dirs
    // whose prefix overlaps the new cone (or expand the full index when switching
    // to --no-sparse-index / --no-cone).
    if let Some(cone) = sparse_cone {
        if index.has_sparse_dirs() {
            let _ = expand_sparse_entries_matching(&repo, &mut index, |d| dir_in_cone(d, cone))?;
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
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
    can_come_back(&repo, &work, &rules, &index.entries)?;
    // A file goes only when the others and the index are written.
    let mut leaving = Vec::new();
    for entry in &mut index.entries {
        if entry.stage() != 0 || entry.is_sparse_dir() {
            continue;
        }
        let included = rules.includes(&entry.path);
        let abs = work.join(&entry.path);
        if !included {
            if entry.mode == 0o160000 {
                continue;
            }
            // Files with local changes stay (git warns and leaves them).
            if is_worktree_entry_dirty(&repo, &work, &eol_cfg, records, entry, &abs) {
                continue;
            }
            set_skip_worktree(entry, true);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                leaving.push(abs);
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
    if let Some(cone) = sparse_cone {
        let format = repo.object_format();
        let _ = index.collapse_to_sparse(
            |d| dir_in_cone(d, cone),
            |items| build_tree_object(&mut repo, format, items),
        )?;
    } else {
        index.set_sparse_marker(false);
    }
    persist_index_with_optional_cache_tree(&mut repo, &index)?;
    for file in leaving {
        let _ = fs::remove_file(&file);
        remove_empty_parents(&work, &file);
    }
    Ok(())
}

fn restore_sparsity(
    files: bool,
    before: &Before,
    stays: impl Fn(&IndexEntry) -> bool,
) -> CliResult<()> {
    let Ok(repo) = open_repo() else {
        return Ok(());
    };
    restore_sparsity_in(&repo, files, before, stays)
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
        settings::set(&new_repo, "core.sparseCheckoutCone", is_cone(src))?;
        settings::set(&new_repo, "core.sparseCheckout", true)?;
    }
    restore_sparsity_in(&new_repo, true, &Before::of(&new_repo)?, |_| false)
}

/// Put the sparsity back after a command that rebuilt the index or wrote files: an entry
/// outside the patterns is marked again and, with `files`, its unchanged file goes. An entry
/// whose file stays loses the mark, and an unmerged path stays as it is
/// (git-sparse-checkout(1), "reapply"). Without patterns that can be read, only the entries that
/// were marked before the command and have no file get the mark back. A file whose entry `stays`
/// is left as it is.
fn restore_sparsity_in(
    repo: &arks_repo::Repository,
    files: bool,
    before: &Before,
    stays: impl Fn(&IndexEntry) -> bool,
) -> CliResult<()> {
    if !is_sparse(repo) || !repo.index_path().is_file() {
        return Ok(());
    }
    let Ok(work) = work_tree(repo) else {
        return Ok(());
    };
    let rules = SparseRules::of(repo);
    let _lock = crate::index_lock::hold(repo)?;
    let records = crate::cmd::file_record::FileRecords::load(repo)?;
    let mut index = read_index_raw(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
    let mut leaving = Vec::new();
    let mut changed = false;
    for entry in &mut index.entries {
        if entry.stage() != 0 || entry.is_sparse_dir() || entry.mode == 0o160000 {
            continue;
        }
        let was_marked = before.marked.contains(&entry.path);
        if rules
            .as_ref()
            .map_or(!was_marked, |r| r.includes(&entry.path))
        {
            continue;
        }
        let mark = match crate::cmd::marked::presence(&work, &entry.path) {
            Presence::Absent => {
                entry.is_skip_worktree() || !before.marks_new || before.has(&entry.path)
            }
            Presence::Unknown => was_marked,
            Presence::OutOfPlace => continue,
            Presence::Present => {
                // Marked by the command itself: what is there was not tracked.
                let is_new = entry.is_skip_worktree() && !was_marked;
                let goes = files
                    && !is_new
                    && !stays(entry)
                    && rules.is_some()
                    && !before.unmerged.contains(&entry.path)
                    && !is_announced(entry)
                    && worktree_clean(repo, &work, &eol_cfg, records, &entry.path, Some(entry))
                        .unwrap_or(false);
                if goes {
                    leaving.push(work.join(&entry.path));
                }
                goes
            }
        };
        if entry.is_skip_worktree() != mark {
            set_skip_worktree(entry, mark);
            changed = true;
        }
    }
    if changed {
        index.version = index.version.max(3);
        write_index(repo, &index)?;
    }
    for file in leaving {
        let _ = fs::remove_file(&file);
        remove_empty_parents(&work, &file);
    }
    Ok(())
}

/// A sparse checkout before a command.
struct Before {
    /// What a command can move: HEAD, the entries of the index, and the newest stash.
    position: Position,
    /// The entries with the skip-worktree bit.
    marked: HashSet<String>,
    /// The paths of a conflict: the file that a command puts back for one stays.
    unmerged: HashSet<String>,
    /// The command has marked what is new in the index itself, so the rest of it has no mark.
    marks_new: bool,
}

type Position = (
    Option<Vec<u8>>,
    Option<Oid>,
    Option<Vec<u8>>,
    Vec<(String, u16, u32, Oid)>,
);

fn position(repo: &arks_repo::Repository, entries: &[IndexEntry]) -> Position {
    let entries = entries.iter();
    (
        fs::read(repo.git_dir().join("HEAD")).ok(),
        repo.head_oid().ok(),
        fs::read(repo.common_dir().join("refs/stash")).ok(),
        entries
            .map(|e| (e.path.clone(), e.stage(), e.mode, e.oid))
            .collect(),
    )
}

impl Before {
    /// `None` when the checkout is not sparse.
    fn of_sparse() -> Option<Self> {
        Self::of(&open_repo().ok().filter(is_sparse)?).ok()
    }

    fn of(repo: &arks_repo::Repository) -> CliResult<Self> {
        let entries = read_index_raw(repo)?.entries;
        let marked = entries.iter().filter(|e| e.is_skip_worktree());
        let unmerged = entries.iter().filter(|e| e.stage() != 0);
        Ok(Self {
            position: position(repo, &entries),
            marked: marked.map(|e| e.path.clone()).collect(),
            unmerged: unmerged.map(|e| e.path.clone()).collect(),
            marks_new: false,
        })
    }

    /// Whether the index had an entry `path`.
    fn has(&self, path: &str) -> bool {
        let entries = &self.position.3;
        entries.binary_search_by(|e| e.0.as_str().cmp(path)).is_ok()
    }

    /// Whether another branch or commit is checked out.
    fn has_left_head(&self) -> bool {
        let head = |repo: arks_repo::Repository| fs::read(repo.git_dir().join("HEAD")).ok();
        open_repo().ok().and_then(head) != self.position.0
    }

    fn has_moved(&self) -> bool {
        let now = |repo| Some(position(&repo, &read_index_raw(&repo).ok()?.entries));
        open_repo().ok().and_then(now).as_ref() != Some(&self.position)
    }
}

/// Run `verb` and put the sparsity of a sparse checkout back afterwards, also when it
/// stopped (a conflict leaves the rest of the tree sparse as well). A command that moved
/// nothing, as one that was refused, leaves the files alone.
fn keeping_sparsity(verb: fn(&[String]) -> CliResult<()>, args: &[String]) -> CliResult<()> {
    let Some(before) = Before::of_sparse() else {
        return verb(args);
    };
    let result = verb(args);
    if !before.has_moved() {
        return result;
    }
    result.and(restore_sparsity(true, &before, |_| false))
}

/// `am` rewrites the whole tree here, so the sparsity is put back in full.
/// Git 2.55 leaves a file that a patch changed outside the patterns in the
/// work tree; here it goes back to skip-worktree like the rest.
pub fn cmd_am(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_am, args)
}

pub fn cmd_reset(args: &[String]) -> CliResult<()> {
    let Some(mut before) = Before::of_sparse() else {
        return crate::cmd::cmd_reset(args);
    };
    let mode = crate::cmd::reset_head::reset_mode(args);
    // A path that only was missing in the index gets no mark (measured, git 2.43.0 and 2.56.1).
    before.marks_new = mode == Some("keep");
    let result = crate::cmd::cmd_reset(args);
    let moved = before.has_moved();
    // Without `--hard`, `--keep` or `--merge` the files in the work tree stay.
    let files = match mode {
        Some("soft") | None => return result,
        Some("hard") => result.is_ok(),
        Some("keep" | "merge") => {
            // What the index has no record of is not known to be unchanged (measured, git 2.43.0
            // and 2.56.1).
            let stays = crate::cmd::merge_reset::never_statted;
            return result.and_then(|()| restore_sparsity(true, &before, stays));
        }
        Some(_) => false,
    };
    if !files && !moved {
        return result;
    }
    result.and(restore_sparsity(files, &before, |_| false))
}

pub fn cmd_stash(args: &[String]) -> CliResult<()> {
    let is_apply = matches!(args.first().map(String::as_str), Some("pop" | "apply"));
    if !is_apply
        || args
            .iter()
            .any(|a| a.starts_with("--i") && "--index".starts_with(a.as_str()))
    {
        return keeping_sparsity(crate::cmd::cmd_stash, args);
    }
    let Some(before) = Before::of_sparse() else {
        return crate::cmd::cmd_stash(args);
    };
    let result = crate::cmd::cmd_stash(args);
    if !before.has_moved() {
        return result;
    }
    // A new file of the stash is in the work tree, also outside of the patterns (measured, git
    // 2.43.0 and 2.56.1).
    result.and(restore_sparsity(true, &before, |e| !before.has(&e.path)))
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

/// A merge that is refused over local changes, except by `resolve` and `octopus`, puts the
/// sparsity back all the same: staged files outside get the skip-worktree bit (measured, git
/// 2.43.0 and 2.56.1).
pub(crate) fn after_a_refused_merge() -> CliResult<()> {
    Before::of_sparse().map_or(Ok(()), |before| restore_sparsity(true, &before, |_| false))
}

pub fn cmd_merge(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_merge, args)
}

pub fn cmd_pull(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_pull, args)
}

/// `checkout <paths>` brings the files that were asked for; only a switch, also to the branch
/// that is checked out, keeps out what is outside.
pub fn cmd_checkout(args: &[String]) -> CliResult<()> {
    let paths = takes_paths(args);
    // A name that only a remote has as a branch looks like a path before the branch is made.
    switching(crate::cmd::cmd_checkout, args, |before| {
        paths && !before.has_left_head()
    })
}

pub fn cmd_switch(args: &[String]) -> CliResult<()> {
    let stays = only_makes_a_branch(args);
    switching(crate::cmd::cmd_switch, args, |_| stays)
}

/// `stays`: the command has left the files outside of the patterns alone.
fn switching(
    verb: fn(&[String]) -> CliResult<()>,
    args: &[String],
    stays: impl Fn(&Before) -> bool,
) -> CliResult<()> {
    let Some(before) = Before::of_sparse() else {
        return verb(args);
    };
    let result = verb(args);
    if stays(&before) || result.is_err() && !before.has_moved() {
        return result;
    }
    result.and(restore_sparsity(true, &before, |_| false))
}

/// Whether `checkout` is called with paths.
fn takes_paths(args: &[String]) -> bool {
    use crate::cmd::opt_parse::{Mode, parse};
    let defs = crate::cmd::porcelain_opts::CHECKOUT;
    let Ok(p) = parse("checkout", args, defs, Mode::default()) else {
        return true;
    };
    let named = p.args();
    let new = ["-b", "-B", "orphan"].iter().any(|o| p.value(o).is_some());
    let is_commit = |name: &str| {
        let commit = |repo| crate::cmd::shared::resolve_rev(&repo, name).is_ok();
        name == "-" || open_repo().is_ok_and(commit)
    };
    !p.after_dashdash().is_empty()
        || p.value("pathspec-from-file").is_some()
        || p.on("patch")
        || named.len() > 1
        || !new && named.first().is_some_and(|name| !is_commit(name))
}

/// `switch -c <new>` without a start point changes no file.
fn only_makes_a_branch(args: &[String]) -> bool {
    use crate::cmd::opt_parse::{Mode, parse};
    let defs = crate::cmd::porcelain_opts::SWITCH;
    parse("switch", args, defs, Mode::default()).is_ok_and(|p| {
        let new = p.value("create").or_else(|| p.value("force-create"));
        new.is_some() && p.args().is_empty()
    })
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

/// Refuse before anything is written when a file that has to come back is not in the store.
fn can_come_back(
    repo: &arks_repo::Repository,
    work: &Path,
    rules: &SparseRules,
    entries: &[IndexEntry],
) -> CliResult<()> {
    let marked = entries.iter().filter(|e| e.is_skip_worktree());
    let files = marked.filter(|e| !matches!(e.mode, 0o160000 | 0o040000));
    for e in files.filter(|e| rules.includes(&e.path)) {
        let is_there = || fs::symlink_metadata(work.join(&e.path)).is_ok();
        if !repo.store().exists(&e.oid)? && !is_there() {
            repo.get_object(&e.oid)?;
        }
    }
    Ok(())
}

/// Whether everything above `path` in the work tree is a directory or not there.
fn is_way_free(work: &Path, path: &str) -> bool {
    path.match_indices('/').all(|(end, _)| {
        fs::symlink_metadata(work.join(&path[..end])).map_or(true, |above| above.is_dir())
    })
}

/// Whether the entry is one of `add -N`: the index does not have the content of its file.
fn is_announced(entry: &IndexEntry) -> bool {
    let flags = entry.flags_extended;
    flags.is_some_and(|f| f & CE_INTENT_TO_ADD != 0)
}

/// Whether the file of an entry has to stay: it is not what the entry records, or that cannot
/// be found out.
fn is_worktree_entry_dirty(
    repo: &arks_repo::Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    records: crate::cmd::file_record::FileRecords,
    entry: &IndexEntry,
    abs: &Path,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(abs) else {
        return false;
    };
    if !meta.is_file() && !meta.is_symlink() {
        return false;
    }
    is_announced(entry)
        || !is_way_free(work, &entry.path)
        || meta.is_file() && fs::File::open(abs).is_err()
        || !worktree_clean(repo, work, eol_cfg, records, &entry.path, Some(entry)).unwrap_or(false)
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
    if fs::symlink_metadata(&abs).is_ok() || !is_way_free(work, &entry.path) {
        return Ok(());
    }
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent)?;
    }
    let payload = repo.get_object(&entry.oid)?.payload;
    if entry.mode == 0o120000 {
        crate::cmd::entry_mode::write_link(repo, &abs, &payload)?;
    } else {
        let payload = arks_remote::smudge_worktree_blob(repo, work, &entry.path, &payload)?;
        let out = eol_cfg.normalize_checkout(work, repo.git_dir(), &entry.path, &payload);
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

fn sparse_list() -> CliResult<()> {
    let repo = open_repo()?;
    if !is_sparse(&repo) {
        return Err(CliError::fatal("this worktree is not sparse"));
    }
    let Some(text) = pattern_file(&repo) else {
        eprintln!("warning: this worktree is not sparse (sparse-checkout file may not exist)");
        return Ok(());
    };
    match SparseRules::read(&repo, &text, is_cone(&repo)).cone() {
        Some(cone) => cone.dirs().iter().for_each(|dir| println!("{dir}")),
        None => {
            let lines = text
                .lines()
                .filter(|l| !l.is_empty() && !l.starts_with('#'));
            lines.for_each(|line| println!("{line}"));
        }
    }
    Ok(())
}

fn sparse_disable() -> CliResult<()> {
    let mut repo = open_repo()?;
    check_sparse_locks(&repo)?;
    let _lock = crate::index_lock::keep(&repo)?;
    let work = work_tree(&repo)?;
    let had_index_file = repo.index_path().is_file();
    let mut index = read_index_raw(&repo)?;
    let _ = expand_index_if_sparse(&repo, &mut index)?;
    index.set_sparse_marker(false);
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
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
    for key in [
        "core.sparseCheckout",
        "core.sparseCheckoutCone",
        "index.sparse",
    ] {
        settings::set(&repo, key, false)?;
    }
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
    let cone = cone.unwrap_or_else(|| is_cone(&repo));
    drop(repo);
    sparse_write(None, cone, sparse_index)
}

/// `check-rules`: print the paths from stdin that the rules include.
fn check_rules(nul: bool, cone: Option<bool>, rules_file: Option<String>) -> CliResult<()> {
    let repo = open_repo()?;
    let (text, default_cone) = match &rules_file {
        Some(f) => (fs::read_to_string(f).map_err(|_| no_patterns())?, true),
        None => {
            let t = pattern_file(&repo).ok_or_else(no_patterns)?;
            let c = is_cone(&repo);
            (t, c)
        }
    };
    let cone = cone.unwrap_or(default_cone);
    let lines: Vec<String> = if cone && rules_file.is_some() {
        // A rules file in cone mode lists directories.
        let dirs: Vec<&str> = text.lines().map(|l| l.trim().trim_matches('/')).collect();
        cone_patterns(&dirs)
    } else {
        text.lines().map(String::from).collect()
    };
    let rules = SparseRules::read(&repo, &lines.join("\n"), cone);
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
    let sep = if nul { '\0' } else { '\n' };
    for path in input.split(sep).filter(|p| !p.is_empty()) {
        if rules.includes(path) {
            print!("{path}{sep}");
        }
    }
    Ok(())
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

fn is_index_sparse(repo: &arks_repo::Repository) -> bool {
    let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
    config.get_bool("index.sparse") == Some(true)
}

/// Whether something in the directory `dir_with_slash`, such as `c/` or `c/sub1/`, is or may be
/// in the cone.
fn dir_in_cone(dir_with_slash: &str, cone: &Cone) -> bool {
    let dir = dir_with_slash.trim_matches('/');
    let below = format!("{dir}/");
    let is_above = |d: &String| {
        dir.strip_prefix(d.as_str())
            .is_some_and(|r| r.starts_with('/'))
    };
    let mut named = cone.whole.iter().chain(&cone.direct);
    cone.all
        || dir.is_empty()
        || cone.whole.iter().any(is_above)
        || named.any(|d| d == dir || d.starts_with(&below))
}

pub(crate) fn set_skip_worktree(entry: &mut IndexEntry, skip: bool) {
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
    fn the_lines_of_nested_directories() {
        let pats = cone_patterns(&["c/sub1"]);
        assert_eq!(pats, vec!["/*", "!/*/", "/c/", "!/c/*/", "/c/sub1/"]);

        // Explicit parent covers descendant without emitting !/c/*/.
        let pats2 = cone_patterns(&["c", "c/sub1"]);
        assert_eq!(pats2, vec!["/*", "!/*/", "/c/"]);
    }

    #[test]
    fn directories_that_the_cone_reaches() {
        let cone = Cone::parse("/*\n!/*/\n/c/\n!/c/*/\n/c/sub1/\n").unwrap();
        for dir in ["", "c/", "c/sub1/", "c/sub1/deep/"] {
            assert!(dir_in_cone(dir, &cone), "{dir}");
        }
        for dir in ["c/sub2/", "a/", "c/sub10/"] {
            assert!(!dir_in_cone(dir, &cone), "{dir}");
        }
    }
}
