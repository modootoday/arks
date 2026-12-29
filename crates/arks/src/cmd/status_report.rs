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

mod closing;
mod picks;

use crate::cmd::index_refresh::IndexRefresh;
use crate::cmd::shared::{
    collapse_untracked_dirs_sorted, collect_untracked_sorted, commit_tree_fast, file_mode,
    index_contains_path,
};
use crate::error::CliResult;
use crate::util::{read_index, work_tree};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Snapshot of the three-way status.
pub struct StatusData {
    /// For `commit --amend`.
    pub amend: bool,
    /// The commit that the index is compared with: `HEAD`, or its parent for `amend`.
    pub base: Option<Oid>,
    /// `Some(name)` on a branch, `None` when detached.
    pub branch: Option<String>,
    pub head_abbrev: Option<String>,
    /// No commit on the current branch yet, or none before the one to amend.
    pub initial: bool,
    /// Index vs HEAD: path -> `A` / `M` / `D`.
    pub staged: BTreeMap<String, char>,
    /// Working tree vs index: path -> `M` / `D`.
    pub unstaged: BTreeMap<String, char>,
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
    /// Picks or reverts that wait with none stopped: what, and its command.
    List(&'static str, &'static str),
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
    refresh: Option<&'a IndexRefresh>,
    repo: &'a arks_repo::Repository,
    work: &'a Path,
    eol_cfg: &'a crate::cmd::attr::EolConfig,
    cwd_is_work: bool,
    format: arks_store::ObjectFormat,
    records: crate::cmd::file_record::FileRecords,
    check_filemode: bool,
    check_symlinks: bool,
    present: bool,
}

fn check_worktree_entry(
    ctx: WorktreeCheckCtx<'_>,
    e: &arks_index::IndexEntry,
) -> CliResult<Option<(String, char)>> {
    if crate::cmd::marked::is_passed_over(e, ctx.present) {
        return Ok(None);
    }
    let meta = if ctx.cwd_is_work {
        fs::symlink_metadata(Path::new(&e.path))
    } else {
        fs::symlink_metadata(ctx.work.join(&e.path))
    };
    let Ok(meta) = meta else {
        // Outside a sparse checkout no file is there: that is no deletion.
        return Ok((!e.is_skip_worktree()).then(|| (e.path.clone(), 'D')));
    };
    let ft = meta.file_type();
    if e.mode == 0o160000 {
        if ft.is_dir() {
            return Ok(None);
        }
        if ft.is_file() || ft.is_symlink() {
            return Ok(Some((e.path.clone(), 'T')));
        }
        return Ok(Some((e.path.clone(), 'D')));
    }
    if !ft.is_file() && !ft.is_symlink() {
        return Ok(Some((e.path.clone(), 'D')));
    }
    let is_link = ft.is_symlink();
    let fallback_plain_link = !ctx.check_symlinks && e.mode == 0o120000 && !is_link && ft.is_file();
    if !fallback_plain_link && is_link != (e.mode == 0o120000) {
        return Ok(Some((e.path.clone(), 'T')));
    }
    if ctx.check_filemode && !is_link && e.mode != 0o120000 && file_mode(&meta) != e.mode {
        return Ok(Some((e.path.clone(), 'M')));
    }
    // Skip re-hash when index stat cache matches and entry is not racily clean.
    if ctx.records.hold(e, &meta) {
        return Ok(None);
    }
    if crate::cmd::file_record::FileRecords::has_other_size(e, &meta) {
        return Ok(Some((e.path.clone(), 'M')));
    }
    let abs = if ctx.cwd_is_work {
        std::path::PathBuf::from(&e.path)
    } else {
        ctx.work.join(&e.path)
    };
    let bytes = if is_link {
        crate::cmd::shared::read_link_git_bytes(&abs)?
    } else {
        // A file that cannot be read is not known to be the same.
        let Ok(raw) = fs::read(&abs) else {
            return Ok(Some((e.path.clone(), 'M')));
        };
        ctx.eol_cfg
            .normalize_checkin_for_entry(ctx.repo, ctx.work, &e.path, Some(&e.oid), &raw)
            .into_owned()
    };
    let oid = RawObject::new(ObjectKind::Blob, bytes).oid(ctx.format)?;
    if oid != e.oid {
        return Ok(Some((e.path.clone(), 'M')));
    }
    if let Some(refresh) = ctx.refresh {
        refresh.note(e, &meta);
    }
    Ok(None)
}

/// [`collect`], and newer stat data of unchanged files go into the index.
pub(crate) fn collect_and_refresh(repo: &Repository, mode: Untracked) -> CliResult<StatusData> {
    let refresh = IndexRefresh::new(repo, true);
    let data = collect_for(repo, mode, false, Some(&refresh))?;
    refresh.write(repo);
    Ok(data)
}

pub fn collect(repo: &Repository, mode: Untracked) -> CliResult<StatusData> {
    collect_for(repo, mode, false, None)
}

/// [`collect`]; with `amend`, for what `commit --amend` would record.
/// Files that are read and found unchanged go into `refresh`.
pub(crate) fn collect_for(
    repo: &Repository,
    mode: Untracked,
    amend: bool,
    refresh: Option<&IndexRefresh>,
) -> CliResult<StatusData> {
    let work = work_tree(repo)?;
    let cwd_opt = crate::util::cwd().ok();
    let cwd_is_work = cwd_opt.as_deref() == Some(work.as_path());
    let records = crate::cmd::file_record::FileRecords::load(repo)?;
    let index = read_index(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.git_dir());
    let trusted = crate::cmd::shared::TrustedModes::of(repo);
    let (check_filemode, check_symlinks) = (trusted.execute, trusted.links);
    let (branch, head_abbrev) = match crate::cmd::unreadable_refs::head(repo)? {
        None => (None, None),
        Some(RefTarget::Symbolic(s)) => (
            Some(s.strip_prefix("refs/heads/").unwrap_or(&s).to_string()),
            None,
        ),
        Some(RefTarget::Direct(o)) => (None, Some(crate::cmd::shared::abbrev_hex(repo, &o, 7))),
    };
    let head_oid = crate::cmd::commit_amend::status_base(repo, amend)?;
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
    } else if let Some((what, command)) = crate::cmd::pick::waiting(repo) {
        Whence::List(what, command)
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

    let format = repo.object_format();
    let check_ctx = WorktreeCheckCtx {
        refresh,
        repo,
        work: &work,
        eol_cfg: &eol_cfg,
        cwd_is_work,
        format,
        records,
        check_filemode,
        check_symlinks,
        present: crate::cmd::marked::are_present_files_looked_at(repo),
    };
    let mut untracked = Vec::new();
    let stage0: Vec<&arks_index::IndexEntry> =
        index.entries.iter().filter(|e| e.stage() == 0).collect();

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
                type UnstagedList = Vec<(String, char)>;
                // Balanced 2-thread split: thread 1 stats 60% of entries,
                // thread 2 stats 40% + directory-sliced untracked walk (zero oversubscription).
                let split = (stage0.len() * 3) / 5;
                let (left, right) = stage0.split_at(split);
                let h_right = s.spawn(move || -> CliResult<(UnstagedList, Vec<String>)> {
                    let mut local = Vec::new();
                    for &e in right {
                        if let Some(hit) = check_worktree_entry(check_ctx, e)? {
                            local.push(hit);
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
                        Ok(Some(hit)) => local_left.push(hit),
                        Ok(None) => {}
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
                    handles.push(s.spawn(move || -> CliResult<Vec<(String, char)>> {
                        let mut local = Vec::new();
                        for &e in chunk {
                            if let Some(hit) = check_worktree_entry(check_ctx, e)? {
                                local.push(hit);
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
        for (p, code) in stat_res? {
            unstaged.insert(p, code);
        }
        untracked = untracked_res?;
    } else {
        for &e in &stage0 {
            if let Some((p, code)) = check_worktree_entry(check_ctx, e)? {
                unstaged.insert(p, code);
            }
        }
        if mode != Untracked::No {
            collect_untracked_sorted(&work, &work, &index.entries, &mut untracked, true)?;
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
        amend,
        base: head_oid,
        prefix,
        branch,
        head_abbrev,
        initial,
        staged,
        unstaged,
        untracked,
        ignored: Vec::new(),
        unmerged,
        whence,
    })
}

/// Ignored, untracked paths below the work tree for `status --ignored`:
/// an excluded directory without tracked files is listed once as `dir/`.
pub fn collect_ignored(repo: &Repository) -> CliResult<Vec<String>> {
    let work = work_tree(repo)?;
    let indexed: HashSet<String> = read_index(repo)?
        .entries
        .into_iter()
        .map(|e| e.path)
        .collect();
    let mut ig = crate::cmd::ignore::Ignore::new(&work);
    let mut out = Vec::new();
    ignored_rec(&work, &work, &indexed, &mut ig, &mut out)?;
    ig.check()?;
    out.sort();
    Ok(out)
}

fn ignored_rec(
    work: &std::path::Path,
    dir: &std::path::Path,
    indexed: &HashSet<String>,
    ig: &mut crate::cmd::ignore::Ignore,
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
        let is_dir = path.is_dir();
        if indexed.contains(&rel) {
            continue;
        }
        let has_tracked = is_dir && indexed.iter().any(|p| p.starts_with(&format!("{rel}/")));
        if ig.is_ignored(&rel, is_dir) && !has_tracked {
            out.push(if is_dir { format!("{rel}/") } else { rel });
        } else if is_dir {
            ignored_rec(work, &path, indexed, ig, out)?;
        }
    }
    Ok(())
}

fn label(code: char) -> &'static str {
    match code {
        'A' => "new file:",
        'D' => "deleted:",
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
        Whence::CherryPick(c) => picks::one(out, "cherry-picking", "cherry-pick", c, fixed)?,
        Whence::Revert(c) => picks::one(out, "reverting", "revert", c, fixed)?,
        Whence::List(what, command) => picks::list(out, what, command)?,
    }
    // git shows the unstage hints only outside a merge / cherry-pick.
    let plain = matches!(
        d.whence,
        Whence::Commit | Whence::Revert(_) | Whence::List(..)
    );
    let use_color = crate::cmd::ergonomics::should_use_color(None);
    let (green, red, reset) = if use_color {
        ("\x1b[32m", "\x1b[31m", "\x1b[m")
    } else {
        ("", "", "")
    };
    if d.initial {
        writeln!(out, "\n{}\n", closing::no_commit(d.amend))?;
    }
    let source = if d.amend { " --source=HEAD^1" } else { "" };
    if !d.staged.is_empty() {
        writeln!(out, "Changes to be committed:")?;
        if !plain {
        } else if d.initial {
            writeln!(out, "  (use \"git rm --cached <file>...\" to unstage)")?;
        } else {
            writeln!(
                out,
                "  (use \"git restore{source} --staged <file>...\" to unstage)"
            )?;
        }
        for (p, c) in &d.staged {
            writeln!(out, "\t{green}{:<12}{}{reset}", label(*c), d.show(p))?;
        }
        writeln!(out)?;
    }
    if !d.unmerged.is_empty() {
        writeln!(out, "Unmerged paths:")?;
        if plain && !d.initial {
            writeln!(
                out,
                "  (use \"git restore{source} --staged <file>...\" to unstage)"
            )?;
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
            writeln!(out, "\t{red}{:<12}{}{reset}", label(*c), d.show(p))?;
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
    closing::last_line(out, d, mode)
}

/// Collect + print the long status (used after `stash apply`/`pop`).
pub fn print_long_status(repo: &Repository) -> CliResult<()> {
    let d = collect(repo, Untracked::Normal)?;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    write_long(&mut out, &d, Untracked::Normal)?;
    out.flush()?;
    Ok(())
}
