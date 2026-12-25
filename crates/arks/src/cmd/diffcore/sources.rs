//! Diff sides read from the index and the work tree.
//!
//! As in git, plumbing (`diff-files`, `diff-index` without `--cached`)
//! does not refresh the index: a work-tree file whose stat data differs
//! from its index entry is reported with the all-zero object id. Porcelain
//! `diff` hashes such files and drops those whose content is unchanged.
//!
//! Primary: <https://git-scm.com/docs/git-diff-files>,
//! <https://git-scm.com/docs/git-diff-index>.

use super::{MODE_GITLINK, MODE_LINK, Side};
use crate::cmd::shared::CtimeCheck;
use crate::cmd::submodule_state::{IgnoreSubmodules, SubmoduleIgnoreConfig, inspect_submodule};
use crate::error::CliResult;
use crate::util::read_index;
use arks_index::IndexEntry;
use arks_object::{ObjectKind, RawObject};
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Stage-0 index entries by path, plus the unmerged paths.
pub fn index_entries(
    repo: &Repository,
) -> CliResult<(BTreeMap<String, IndexEntry>, BTreeSet<String>)> {
    let mut map = BTreeMap::new();
    let mut unmerged = BTreeSet::new();
    for e in read_index(repo)?.entries {
        if e.stage() == 0 {
            map.insert(e.path.clone(), e);
        } else {
            unmerged.insert(e.path.clone());
        }
    }
    Ok((map, unmerged))
}

pub fn index_side(e: &IndexEntry) -> Side {
    Side::blob(&e.path, e.mode, e.oid)
}

/// git `ie_match_stat` (core.checkStat=default); ctime as `ctime` says.
pub(crate) fn stat_clean(e: &IndexEntry, meta: &fs::Metadata, ctime: CtimeCheck) -> bool {
    crate::cmd::shared::index_stat_matches(e, meta) && is_same_file(e, meta, ctime)
}

/// Whether the file is the one that the entry was recorded from, by its change time, its number
/// and its owner.
fn is_same_file(e: &IndexEntry, meta: &fs::Metadata, ctime: CtimeCheck) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ctime.matches(
            (e.ctime_sec, e.ctime_nsec),
            (meta.ctime() as u32, meta.ctime_nsec() as u32),
        ) && e.ino == meta.ino() as u32
            && e.uid == meta.uid()
            && e.gid == meta.gid()
    }
    // Not compared on Windows, where git records the creation time as ctime.
    #[cfg(not(unix))]
    {
        let _ = (e, meta, ctime);
        true
    }
}

/// git `ie_match_stat` (core.checkStat=default) with optional racy-git guard.
pub(crate) fn stat_clean_with_mtime(
    e: &IndexEntry,
    meta: &fs::Metadata,
    index_mtime: Option<(u32, u32)>,
    ctime: CtimeCheck,
) -> bool {
    if !stat_clean(e, meta, ctime) {
        return false;
    }
    if let Some((idx_s, idx_ns)) = index_mtime
        && (e.mtime_sec, e.mtime_nsec) >= (idx_s, idx_ns)
    {
        return false;
    }
    true
}

/// Cached repository config and EOL settings shared across worktree diff entries.
#[derive(Clone, Debug)]
pub struct DiffWorktreeCtx {
    pub eol_cfg: crate::cmd::attr::EolConfig,
    pub check_filemode: bool,
    pub check_symlinks: bool,
    pub index_mtime: Option<(u32, u32)>,
    pub ctime: CtimeCheck,
    pub sub_ignore: SubmoduleIgnoreConfig,
    pub cli_ignore_submodules: Option<IgnoreSubmodules>,
}

impl DiffWorktreeCtx {
    pub fn load(repo: &Repository) -> CliResult<Self> {
        let work = repo.work_tree().unwrap_or_else(|| Path::new("."));
        Self::load_with_opts(repo, work, None)
    }

    pub fn load_with_opts(
        repo: &Repository,
        work: &Path,
        cli_ignore_submodules: Option<IgnoreSubmodules>,
    ) -> CliResult<Self> {
        // The end-of-line, file mode, symlink and submodule settings are read from the
        // common directory, as before #1161; which `config.worktree` files a linked
        // worktree should see is a separate issue (`ConfigSet::load` reads one without
        // `extensions.worktreeConfig`). `core.trustctime` is read as `CtimeCheck::load`
        // reads it everywhere (this worktree's `config.worktree` only under the extension).
        let repo_cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
        let eol_cfg = crate::cmd::attr::EolConfig::from_config(&repo_cfg);
        let check_filemode = cfg!(unix) && repo_cfg.get_bool("core.filemode").unwrap_or(true);
        let check_symlinks = repo_cfg.get_bool("core.symlinks").unwrap_or(true);
        let index_mtime = crate::cmd::shared::index_file_mtime(repo);
        let ctime = CtimeCheck::load(repo)?;
        let sub_ignore = SubmoduleIgnoreConfig::load(work, &repo_cfg);
        Ok(Self {
            eol_cfg,
            check_filemode,
            check_symlinks,
            index_mtime,
            ctime,
            sub_ignore,
            cli_ignore_submodules,
        })
    }
}

/// Fast path for index-vs-worktree diff: returns `Ok(None)` when the working-tree
/// entry matches the index entry without allocating `Side` or cloning `e.path`.
/// Returns `Ok(Some(None))` when deleted on disk, or `Ok(Some(Some(side)))` when modified.
#[allow(dead_code)]
pub fn worktree_side_if_changed(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Option<Side>>> {
    let ctx = DiffWorktreeCtx::load(repo)?;
    worktree_side_if_changed_at_with_ctx(repo, work, &ctx, false, e, refresh)
}

/// Same as [`worktree_side_if_changed`], using relative `Path::new(&e.path)` when
/// `cwd_is_work` is true to avoid per-entry `PathBuf` allocations and extra VFS lookups.
#[allow(dead_code)]
pub fn worktree_side_if_changed_at(
    repo: &Repository,
    work: &Path,
    cwd_is_work: bool,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Option<Side>>> {
    let ctx = DiffWorktreeCtx::load(repo)?;
    worktree_side_if_changed_at_with_ctx(repo, work, &ctx, cwd_is_work, e, refresh)
}

/// Same as [`worktree_side_if_changed_at`], reusing a preloaded [`DiffWorktreeCtx`].
pub fn worktree_side_if_changed_at_with_ctx(
    repo: &Repository,
    work: &Path,
    ctx: &DiffWorktreeCtx,
    cwd_is_work: bool,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Option<Side>>> {
    // Assume-unchanged entries are taken as clean, as Git's `ie_match_stat` (#1013).
    if e.is_skip_worktree() || e.is_sparse_dir() || e.is_assume_unchanged() {
        return Ok(None);
    }
    let meta = if cwd_is_work {
        fs::symlink_metadata(Path::new(&e.path))
    } else {
        fs::symlink_metadata(work.join(&e.path))
    };
    let Ok(meta) = meta else {
        return Ok(Some(None));
    };
    if e.mode == MODE_GITLINK {
        if !meta.is_dir() {
            return Ok(Some(None));
        }
        let ignore = ctx.sub_ignore.resolve(ctx.cli_ignore_submodules, &e.path);
        let sub_dir = work.join(&e.path);
        let st = inspect_submodule(&sub_dir, e.oid, ignore, 0);
        // Untracked files inside a submodule do not mark `git diff` dirty by
        // default; report them only when `--ignore-submodules=none` is explicit.
        let show_untracked =
            ctx.cli_ignore_submodules == Some(IgnoreSubmodules::None) && st.has_untracked;
        let dirty_work = st.has_modified || show_untracked;
        if !st.commit_changed && !dirty_work {
            return Ok(None);
        }
        return Ok(Some(Some(Side {
            path: e.path.clone(),
            mode: MODE_GITLINK,
            oid: Some(st.head_oid.unwrap_or(e.oid)),
            work: dirty_work.then_some(sub_dir),
        })));
    }
    let ft = meta.file_type();
    if meta.is_dir() || (!ft.is_file() && !ft.is_symlink()) {
        return Ok(Some(None));
    }
    let is_link = ft.is_symlink();
    let fallback_plain_link =
        !ctx.check_symlinks && e.mode == MODE_LINK && !is_link && ft.is_file();
    let mode = if is_link || fallback_plain_link {
        MODE_LINK
    } else if !ctx.check_filemode && (e.mode & 0o170000 == 0o100000) {
        e.mode
    } else {
        crate::cmd::shared::file_mode(&meta)
    };
    if stat_clean_with_mtime(e, &meta, ctx.index_mtime, ctx.ctime) && mode == e.mode {
        return Ok(None);
    }
    let abs = work.join(&e.path);
    let side = Side {
        path: e.path.clone(),
        mode,
        oid: None,
        work: Some(abs.clone()),
    };
    // A racily clean entry (stat data equal, but written in the same instant as
    // the index) cannot be trusted either way, so its content decides even for
    // the plumbing callers that do not refresh. Git does the same in
    // `ie_match_stat` (Documentation/technical/racy-git; #1007).
    let racily_clean = !refresh && {
        let (_, _, mtime_sec, mtime_nsec) = crate::cmd::shared::file_times(&meta);
        let size = meta.len().min(u64::from(u32::MAX)) as u32;
        e.size == size && e.mtime_sec == mtime_sec && e.mtime_nsec == mtime_nsec
    };
    if refresh || racily_clean {
        let read_path = if cwd_is_work {
            Path::new(&e.path)
        } else {
            abs.as_path()
        };
        let bytes = if is_link {
            crate::cmd::shared::read_link_git_bytes(read_path)?
        } else if fallback_plain_link {
            fs::read(read_path)?
        } else {
            let raw = fs::read(read_path)?;
            ctx.eol_cfg
                .normalize_checkin_for_entry(repo, work, &e.path, Some(&e.oid), &raw)
                .into_owned()
        };
        let oid = RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())?;
        // Match stock Git `run_diff_files`: drop only when both content and mode match.
        // Keep `side.oid = None` (unstaged zero OID in `--raw`) for mode/type changes
        // (including `120000 -> 100644` with identical bytes).
        if oid == e.oid && mode == e.mode {
            return Ok(None);
        }
    }
    Ok(Some(Some(side)))
}

/// Whether the entry was made from the file. Some commands write one without looking at the file
/// again (`clone`, `reset --hard`), and then only the content can tell: such an entry has no
/// number. Where files have none, `created` is the time of creation of the file, which an entry
/// made from it has as its first time; the others have one reading of the clock for both times.
fn is_from_a_file(e: &IndexEntry, created: Option<(u32, u32)>) -> bool {
    let first = (e.ctime_sec, e.ctime_nsec);
    match created {
        None => (e.dev, e.ino) != (0, 0),
        Some(created) => first != (e.mtime_sec, e.mtime_nsec) || first == created,
    }
}

/// Whether the file with `meta` is the one that the entry describes, by what the index records
/// of it and by its mode. The content is read only when the time cannot tell.
pub(crate) fn is_as_recorded(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    meta: &fs::Metadata,
) -> CliResult<bool> {
    let (sec, nsec, ..) = crate::cmd::shared::file_times(meta);
    is_as_recorded_of(repo, work, e, meta, (!cfg!(unix)).then_some((sec, nsec)))
}

fn is_as_recorded_of(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    meta: &fs::Metadata,
    created: Option<(u32, u32)>,
) -> CliResult<bool> {
    let mut ctx = DiffWorktreeCtx::load(repo)?;
    // The time tells nothing about a file of the second in which the index was written.
    ctx.index_mtime = ctx.index_mtime.map(|(sec, _)| (sec, 0));
    let (_, _, sec, nsec) = crate::cmd::shared::file_times(meta);
    let size = meta.len().min(u32::MAX as u64) as u32;
    let is_same = (e.size, e.mtime_sec, e.mtime_nsec) == (size, sec, nsec);
    let is_recorded = is_from_a_file(e, created);
    let has_numbers = created.is_none();
    if is_recorded && (!is_same || has_numbers && !is_same_file(e, meta, ctx.ctime)) {
        return Ok(false);
    }
    let changed = worktree_side_if_changed_at_with_ctx(repo, work, &ctx, false, e, true)?;
    Ok(changed.is_none())
}

/// Work-tree side of an index entry (`None`: file gone). With `refresh`,
/// stat-dirty files are hashed and keep the index id when unchanged.
#[allow(dead_code)]
pub fn worktree_side(
    repo: &Repository,
    work: &Path,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Side>> {
    let ctx = DiffWorktreeCtx::load(repo)?;
    worktree_side_with_ctx(repo, work, &ctx, e, refresh)
}

/// Same as [`worktree_side`], reusing a preloaded [`DiffWorktreeCtx`].
pub fn worktree_side_with_ctx(
    repo: &Repository,
    work: &Path,
    ctx: &DiffWorktreeCtx,
    e: &IndexEntry,
    refresh: bool,
) -> CliResult<Option<Side>> {
    match worktree_side_if_changed_at_with_ctx(repo, work, ctx, false, e, refresh)? {
        None => Ok(Some(index_side(e))),
        Some(changed) => Ok(changed),
    }
}

/// Flat `Side` map of a tree.
pub fn tree_sides(repo: &Repository, tree: &arks_oid::Oid) -> CliResult<BTreeMap<String, Side>> {
    Ok(super::flat_tree(repo, tree)?
        .into_iter()
        .map(|(p, (m, o))| {
            let s = Side::blob(&p, m, o);
            (p, s)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_oid::Oid;
    use arks_store::ObjectStore;
    use tempfile::TempDir;

    fn init_repo(extra_cfg: &str) -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let git_dir = tmp.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let cfg = format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n{extra_cfg}");
        fs::write(git_dir.join("config"), cfg).unwrap();
        let repo = Repository::open(&git_dir).unwrap();
        (tmp, repo)
    }

    fn put_blob(repo: &mut Repository, data: &[u8]) -> Oid {
        let fmt = repo.object_format();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, data))
            .unwrap()
    }

    fn make_entry(path: &str, mode: u32, oid: Oid, size: u32) -> IndexEntry {
        IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            size,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path: path.to_string(),
        }
    }

    /// Without numbers for files, by the times that the entry and the file have: two times, one
    /// time for creation and writing, and an entry with a reading of the clock.
    #[test]
    fn a_file_without_a_number_is_known_by_the_time_of_its_creation() {
        let (tmp, mut repo) = init_repo("");
        let path = tmp.path().join("x");
        let oid = put_blob(&mut repo, b"one\n");
        let (created, written, clock) = ((1000, 100), (1000, 700), (1000, 900));
        for (first, mtime, on_disk, touched_is_new) in [
            (created, written, written, true),
            (created, created, created, true),
            (clock, clock, written, false),
        ] {
            for (state, time, content, expected) in [
                ("untouched", on_disk, "one\n", true),
                ("touched", (2000, 0), "one\n", !touched_is_new),
                ("edited", (2000, 0), "edited\n", false),
            ] {
                fs::write(&path, content).unwrap();
                let since = std::time::Duration::new(u64::from(time.0), time.1);
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(std::time::UNIX_EPOCH + since).unwrap();
                let mut e = make_entry("x", 0o100644, oid, 4);
                (e.ctime_sec, e.ctime_nsec) = first;
                (e.mtime_sec, e.mtime_nsec) = mtime;
                let meta = fs::symlink_metadata(&path).unwrap();
                let got = is_as_recorded_of(&repo, tmp.path(), &e, &meta, Some(created));
                assert_eq!(got.unwrap(), expected, "{first:?} {mtime:?} {state}");
            }
        }
    }

    #[test]
    fn an_entry_without_a_number_is_not_made_from_a_file() {
        let mut e = make_entry("x", 0o100644, Oid::from_hex(&"1".repeat(40)).unwrap(), 4);
        assert!(!is_from_a_file(&e, None));
        e.ino = 1;
        assert!(is_from_a_file(&e, None));
    }

    /// `core.trustctime` (git-config(1)): unset and `true` count a ctime-only
    /// difference, `false` ignores it; the other stat fields still count.
    #[cfg(unix)]
    #[test]
    fn trustctime_decides_whether_a_ctime_only_difference_is_stat_dirty() {
        for (cfg, ctime_counts) in [
            ("", true),
            ("\ttrustctime = true\n", true),
            ("\ttrustctime = 2\n", true),
            ("\ttrustctime\n", true),
            ("\ttrustctime = false\n", false),
            ("\ttrustctime = 0\n", false),
            ("\ttrustctime =\n", false),
        ] {
            let (tmp, mut repo) = init_repo(cfg);
            let data = b"a\n";
            let oid = put_blob(&mut repo, data);
            let path = tmp.path().join("a.txt");
            fs::write(&path, data).unwrap();
            // Out of the current second, which `status` treats as racy.
            let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(hour_ago)
                .unwrap();
            let meta = fs::symlink_metadata(&path).unwrap();
            let ctx = DiffWorktreeCtx::load(&repo).unwrap();
            let clean = crate::cmd::working_tree::stat_entry("a.txt", oid, &meta);
            assert!(stat_clean(&clean, &meta, ctx.ctime), "{cfg:?}");
            let mut ctime_only = clean.clone();
            ctime_only.ctime_sec ^= 1;
            assert_eq!(
                !stat_clean(&ctime_only, &meta, ctx.ctime),
                ctime_counts,
                "{cfg:?}"
            );
            let mut mtime_too = ctime_only.clone();
            mtime_too.mtime_sec ^= 1;
            assert!(!stat_clean(&mtime_too, &meta, ctx.ctime), "{cfg:?}");
        }
    }

    /// An invalid boolean is fatal, with git's message (`git_config_bool`).
    #[test]
    fn invalid_trustctime_is_fatal_as_in_git() {
        let (_tmp, repo) = init_repo("\ttrustctime = maybe\n");
        match DiffWorktreeCtx::load(&repo) {
            Err(crate::error::CliError::Exit(128, m)) => assert_eq!(
                m,
                "fatal: bad boolean config value 'maybe' for 'core.trustctime'"
            ),
            other => panic!("expected fatal, got {other:?}"),
        }
    }

    #[test]
    fn filemode_false_preserves_executable_mode_on_stat_dirty_entry() {
        let (tmp, mut repo) = init_repo("\tfilemode = false\n");
        let work = tmp.path();
        let data = b"#!/bin/sh\necho hi\n";
        let oid = put_blob(&mut repo, data);
        fs::write(work.join("run.sh"), data).unwrap();
        let entry = make_entry("run.sh", 0o100755, oid, data.len() as u32);
        let ctx = DiffWorktreeCtx {
            eol_cfg: crate::cmd::attr::EolConfig::load(repo.git_dir()),
            check_filemode: false,
            check_symlinks: true,
            index_mtime: None,
            ctime: CtimeCheck::TRUSTED,
            sub_ignore: SubmoduleIgnoreConfig::default(),
            cli_ignore_submodules: None,
        };

        let res =
            worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &entry, true).unwrap();
        assert!(res.is_none(), "expected unchanged executable entry");

        // Content edit preserves 0o100755 when check_filemode is false.
        fs::write(work.join("run.sh"), b"#!/bin/sh\necho changed\n").unwrap();
        let changed = worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &entry, true)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(changed.mode, 0o100755);
        assert!(changed.work.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn filemode_true_unix_reports_mode_change_only() {
        use std::os::unix::fs::PermissionsExt;
        let (tmp, mut repo) = init_repo("\tfilemode = true\n");
        let work = tmp.path();
        let data = b"#!/bin/sh\necho hi\n";
        let oid = put_blob(&mut repo, data);
        let path = work.join("run.sh");
        fs::write(&path, data).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let entry = make_entry("run.sh", 0o100755, oid, data.len() as u32);
        let ctx = DiffWorktreeCtx::load(&repo).unwrap();
        assert!(ctx.check_filemode);

        let side = worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &entry, true)
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(side.mode, 0o100644);
        assert!(
            side.oid.is_none(),
            "unstaged mode change keeps zero new_oid in --raw"
        );
        assert!(side.work.is_some());
    }

    #[test]
    fn symlinks_false_plain_file_link_stays_clean() {
        let (tmp, mut repo) = init_repo("\tsymlinks = false\n\tfilemode = false\n");
        let work = tmp.path();
        let target = b"../../skills";
        let oid = put_blob(&mut repo, target);
        fs::write(work.join("skills"), target).unwrap();
        let entry = make_entry("skills", MODE_LINK, oid, target.len() as u32);
        let ctx = DiffWorktreeCtx::load(&repo).unwrap();
        assert!(!ctx.check_symlinks);

        let res =
            worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &entry, true).unwrap();
        assert!(res.is_none(), "expected plain-file symlink fallback clean");
    }

    #[test]
    fn eol_checkin_normalization_handles_crlf_and_index_crlf() {
        let (tmp, mut repo) = init_repo("\tautocrlf = true\n\tfilemode = false\n");
        let work = tmp.path();

        // LF blob in index, CRLF bytes on disk -> normalized OID matches -> None.
        let lf_bytes = b"line1\nline2\n";
        let lf_oid = put_blob(&mut repo, lf_bytes);
        fs::write(work.join("lf.txt"), b"line1\r\nline2\r\n").unwrap();
        let lf_entry = make_entry("lf.txt", 0o100644, lf_oid, lf_bytes.len() as u32);
        let ctx = DiffWorktreeCtx::load(&repo).unwrap();
        assert!(
            worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &lf_entry, true)
                .unwrap()
                .is_none()
        );

        // CRLF blob already stored in index (`i/crlf`) -> stays CRLF -> None.
        let crlf_bytes = b"keep\r\ncrlf\r\n";
        let crlf_oid = put_blob(&mut repo, crlf_bytes);
        fs::write(work.join("keep.txt"), crlf_bytes).unwrap();
        let crlf_entry = make_entry("keep.txt", 0o100644, crlf_oid, crlf_bytes.len() as u32);
        assert!(
            worktree_side_if_changed_at_with_ctx(&repo, work, &ctx, false, &crlf_entry, true)
                .unwrap()
                .is_none()
        );
    }
}
