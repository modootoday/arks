//! Working-tree / index path ops: restore, reset, diff, rm, mv, clean.

use crate::cmd::branch::restore_paths_mode;
use crate::cmd::shared::{CtimeCheck, head_blob_map, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, rel_path_from_worktree, work_tree, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
pub fn cmd_restore(args: &[String]) -> CliResult<()> {
    // Every option of `git restore -h`. Cite: https://git-scm.com/docs/git-restore
    use crate::cmd::opt_parse::{Mode, parse, read_pathspec_file};
    let p = parse(
        "restore",
        args,
        crate::cmd::porcelain_opts::RESTORE,
        Mode::default(),
    )?;
    if let Some(style) = p.value("conflict")
        && !matches!(style.as_str(), "merge" | "diff3" | "zdiff3")
    {
        return Err(CliError::fatal(format!("unknown conflict style '{style}'")));
    }
    let staged = p.on("staged");
    let worktree = p.on("worktree") || !staged;
    let source = p.value("source");
    let mut paths = p.args();
    paths.extend(p.after_dashdash());
    if let Some(f) = p.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if p.on("patch") {
        return crate::cmd::interactive_patch::cmd_restore_patch(
            p.value("source").as_deref(),
            p.on("staged"),
            p.on("worktree"),
            &paths,
        );
    }
    if paths.is_empty() {
        return Err(CliError::fatal("you must specify path(s) to restore"));
    }
    let stage = if p.on("ours") {
        Some(2)
    } else if p.on("theirs") {
        Some(3)
    } else {
        None
    };
    if (stage.is_some() || p.on("merge")) && staged {
        return Err(CliError::fatal(
            "'--merge', '--ours' and '--theirs' cannot be used with '--staged'",
        ));
    }
    let refs: Vec<&String> = paths.iter().collect();
    if let Some(st) = stage
        && crate::cmd::branch::checkout_stage_paths(&refs, st)?
    {
        return Ok(());
    }
    if source.is_none()
        && let Some(diff3) = crate::cmd::branch::remerge_request(&p, &open_repo()?)
        && crate::cmd::branch::checkout_merge_paths(&refs, diff3)? > 0
    {
        return Ok(());
    }
    // `--overlay` keeps paths missing from the source; restore defaults to no overlay.
    let overlay = p.on("overlay");
    restore_paths_mode(&refs, staged, worktree, source.as_deref(), overlay)
}

pub fn cmd_reset(args: &[String]) -> CliResult<()> {
    // git-reset: `[--soft|--mixed|--hard|--merge|--keep] [<commit>]` and
    // `[<tree-ish>] [--] <pathspec>...`; every option of `git reset -h`.
    // Cloud drop-in §O: pathspec form, detached HEAD, tree modes, git output lines.
    // Cite: https://git-scm.com/docs/git-reset
    use crate::cmd::opt_parse::{Item, Mode, parse, read_pathspec_file};
    let p = parse(
        "reset",
        args,
        crate::cmd::porcelain_opts::RESET,
        Mode::default(),
    )?;
    let quiet = p.on("quiet");
    let mut mode = "mixed";
    for it in &p.items {
        if let Item::Opt {
            key, neg: false, ..
        } = it
            && matches!(*key, "soft" | "mixed" | "hard" | "merge" | "keep")
        {
            mode = key;
        }
    }
    if p.on("patch") {
        let mut a = vec!["-p".to_string()];
        a.extend(p.args());
        a.push("--".to_string());
        a.extend(p.after_dashdash());
        return crate::cmd::interactive_patch::cmd_reset_patch(&a);
    }
    let intent = p.on("intent-to-add");
    let quiet = quiet || p.on("no-refresh");
    let opts = p.args();
    let mut paths = p.after_dashdash();
    if let Some(f) = p.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    let mut repo = open_repo()?;
    let positional: Vec<&String> = opts.iter().collect();
    let mut rev = "HEAD".to_string();
    for (i, p) in positional.iter().enumerate() {
        if i == 0 && resolve_rev(&repo, p).is_ok() {
            rev = (*p).clone();
        } else {
            paths.push((*p).clone());
        }
    }
    // MISC-005 (M19 Cx-2): parallel reset --hard contends on index.lock.
    if mode != "soft" {
        let mut lock = repo.index_path().into_os_string();
        lock.push(".lock");
        if std::path::PathBuf::from(lock).is_file() {
            return Err(CliError::Msg(
                "Unable to create index.lock (MISC-005 — parallel reset honors exclusive lock; no skip)"
                    .into(),
            ));
        }
    }
    let target = resolve_rev(&repo, &rev)?;
    let target_files = crate::cmd::switch_tree::commit_files(&repo, &target)?;
    let work = work_tree(&repo)?;
    if !paths.is_empty() {
        if mode != "mixed" {
            return Err(CliError::Msg(format!("Cannot do {mode} reset with paths.")));
        }
        let specs: Vec<String> = paths
            .iter()
            .map(|p| pathspec(&work, p))
            .collect::<CliResult<_>>()?;
        let mut index = read_index(&repo)?;
        let (mut kept, dropped): (Vec<IndexEntry>, Vec<IndexEntry>) = index
            .entries
            .drain(..)
            .partition(|e| !path_matches(&e.path, &specs));
        for (path, f) in &target_files {
            if path_matches(path, &specs) {
                kept.push(index_entry_for(&repo, path, f.oid, f.mode)?);
            }
        }
        if intent {
            kept.extend(intent_entries(&repo, &dropped, &target_files)?);
        }
        sort_entries(&mut kept);
        index.entries = kept;
        index.extensions.clear();
        write_index(&repo, &index)?;
        if !quiet {
            print_unstaged(&repo, &work)?;
        }
        return Ok(());
    }
    if mode == "keep" || mode == "merge" {
        keep_or_merge_check(&repo, &work, &target, mode == "keep", &rev)?;
    }
    let prior_index = read_index(&repo).map(|i| i.entries).unwrap_or_default();
    let old = repo.head_oid().ok();
    // Apply worktree/index transitions BEFORE advancing HEAD so a refused checkout
    // (e.g. symlink directory escape or conflict) never leaves HEAD silently moved.
    match mode {
        "keep" => {
            crate::cmd::switch_tree::two_way_switch(&repo, &work, old.as_ref(), &target)?;
        }
        "merge" => {
            merge_reset_tree(&repo, &work, &target)?;
        }
        "hard" => {
            reset_tree_paths(&repo, &work, &target, &prior_index, &rev)?;
        }
        _ => {}
    }
    match repo.head_target()? {
        RefTarget::Symbolic(name) => {
            repo.refs_mut().update(&name, &target, old.as_ref())?;
        }
        RefTarget::Direct(_) => {
            repo.refs_mut().update("HEAD", &target, old.as_ref())?;
        }
    }
    if let Some(o) = old {
        let _ = repo.refs_mut().update("ORIG_HEAD", &o, None);
    }
    {
        let msg = format!("reset: moving to {rev}");
        let _ = match repo.head_target()? {
            RefTarget::Symbolic(name) => {
                crate::reflog::append_head_and_branch(&repo, &name, old.as_ref(), &target, &msg)
            }
            RefTarget::Direct(_) => {
                crate::reflog::append_reflog(&repo, "HEAD", old.as_ref(), &target, &msg)
            }
        };
    }
    // A reset that rewrites the index ends a merge, cherry-pick or revert in
    // progress; a `MERGE_HEAD` left behind would turn the next ordinary commit
    // into a merge commit (#1003; git-reset(1), git-merge(1) `--abort`).
    if mode != "soft" {
        for f in [
            "MERGE_HEAD",
            "MERGE_MSG",
            "MERGE_MODE",
            "AUTO_MERGE",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
        ] {
            let _ = fs::remove_file(repo.git_dir().join(f));
        }
    }
    if mode == "soft" || mode == "keep" || mode == "merge" {
        return Ok(());
    }
    if mode == "hard" {
        if !quiet {
            let subject = crate::cmd::log_format::read_commit(&repo, &target)
                .map(|c| c.subject().to_string())
                .unwrap_or_default();
            println!("HEAD is now at {} {subject}", &target.to_hex()[..7]);
        }
        return Ok(());
    }
    // mixed: index from target tree (modes kept); worktree untouched.
    let mut entries = Vec::new();
    for (path, f) in &target_files {
        entries.push(index_entry_for(&repo, path, f.oid, f.mode)?);
    }
    if intent {
        entries.extend(intent_entries(&repo, &prior_index, &target_files)?);
    }
    // An entry the reset leaves as it was keeps its skip-worktree and
    // assume-unchanged bits, as Git (#1013).
    let prior_bits: HashMap<&str, &IndexEntry> = prior_index
        .iter()
        .filter(|e| e.stage() == 0 && (e.is_skip_worktree() || e.is_assume_unchanged()))
        .map(|e| (e.path.as_str(), e))
        .collect();
    for e in &mut entries {
        if let Some(old) = prior_bits.get(e.path.as_str())
            && old.oid == e.oid
            && old.mode == e.mode
        {
            *e = (*old).clone();
        }
    }
    sort_entries(&mut entries);
    let version = if entries.iter().any(|e| e.flags_extended.is_some()) {
        3
    } else {
        2
    };
    write_index(
        &repo,
        &Index {
            version,
            entries,
            extensions: Vec::new(),
        },
    )?;
    if !quiet {
        print_unstaged(&repo, &work)?;
    }
    Ok(())
}

/// `reset -N`: paths dropped from the index by the reset stay as
/// intent-to-add entries (empty blob, extended flag).
fn intent_entries(
    repo: &Repository,
    dropped: &[IndexEntry],
    target: &HashMap<String, crate::cmd::switch_tree::TreeFile>,
) -> CliResult<Vec<IndexEntry>> {
    let empty = RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?;
    let mut out: Vec<IndexEntry> = Vec::new();
    for e in dropped.iter().filter(|e| e.stage() == 0) {
        if target.contains_key(&e.path) {
            continue;
        }
        let mut n = e.clone();
        n.oid = empty;
        n.size = 0;
        n.flags = (e.path.len().min(0x0fff)) as u16 | arks_index::CE_EXTENDED;
        n.flags_extended = Some(crate::cmd::core::INTENT_TO_ADD);
        out.push(n);
    }
    Ok(out)
}

/// `reset --keep` / `--merge` refuse (changing nothing) when a path the reset
/// rewrites has local changes: stat-dirty index entries are "not uptodate",
/// staged changes would be overwritten (`--keep`).
fn keep_or_merge_check(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    keep: bool,
    rev: &str,
) -> CliResult<()> {
    let ctime = CtimeCheck::load(repo)?;
    let head = match repo.head_oid() {
        Ok(h) => crate::cmd::switch_tree::commit_files(repo, &h)?,
        Err(_) => HashMap::new(),
    };
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    let idx: HashMap<&str, &IndexEntry> = index
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.as_str(), e))
        .collect();
    let mut paths: Vec<&String> = head.keys().chain(tgt.keys()).collect();
    paths.sort();
    paths.dedup();
    let fail = |p: &str, why: &str| {
        CliError::Exit(
            128,
            format!(
                "error: Entry '{p}' {why}. Cannot merge.\nfatal: Could not reset index file to revision '{rev}'."
            ),
        )
    };
    for p in paths {
        let (h, t) = (head.get(p).map(|f| f.oid), tgt.get(p).map(|f| f.oid));
        let i = idx.get(p.as_str()).map(|e| e.oid);
        let rewrites = if keep { h != t } else { i != t };
        if !rewrites {
            continue;
        }
        if let Some(e) = idx.get(p.as_str()) {
            // A skip-worktree entry has no file by design (sparse checkout).
            let clean = fs::symlink_metadata(work.join(p))
                .map(|m| strict_stat_matches(e, &m, ctime))
                .unwrap_or(e.is_skip_worktree());
            if !clean {
                return Err(fail(p, "not uptodate"));
            }
        }
        if keep && i != h {
            return Err(fail(p, "would be overwritten by merge"));
        }
    }
    Ok(())
}

/// git's default stat comparison (core.checkStat=default): size, mtime,
/// ctime as `core.trustctime` says, inode, device, owner and file mode.
fn strict_stat_matches(e: &IndexEntry, meta: &fs::Metadata, ctime: CtimeCheck) -> bool {
    let fresh = stat_entry(&e.path, e.oid, meta);
    ctime.matches(
        (e.ctime_sec, e.ctime_nsec),
        (fresh.ctime_sec, fresh.ctime_nsec),
    ) && (
        fresh.size,
        fresh.mtime_sec,
        fresh.mtime_nsec,
        fresh.ino,
        fresh.dev,
        fresh.uid,
        fresh.gid,
    ) == (
        e.size,
        e.mtime_sec,
        e.mtime_nsec,
        e.ino,
        e.dev,
        e.uid,
        e.gid,
    ) && (fresh.mode == e.mode || e.mode == 0o120000)
}

/// The tree half of `reset --merge`: the index becomes `target`; working-tree
/// files are rewritten only where the index and `target` differ.
///
/// Also what aborting or skipping a stopped merge / cherry-pick / revert uses,
/// so uncommitted edits in paths the operation never touched survive (#1002;
/// git-merge(1) `--abort`, git-reset(1) `--merge`).
pub(crate) fn merge_reset_tree(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let tgt = crate::cmd::switch_tree::commit_files(repo, target)?;
    let index = read_index(repo)?;
    // Unmerged paths are known to the index too: one the target does not
    // have (deleted by us, their version left in the tree) is removed.
    let unmerged: Vec<String> = index
        .entries
        .iter()
        .filter(|e| e.stage() != 0)
        .map(|e| e.path.clone())
        .collect();
    let idx: HashMap<String, IndexEntry> = index
        .entries
        .into_iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e))
        .collect();
    // Validate untracked symlink ancestors before removing or writing anything.
    for p in tgt.keys() {
        let mut cur = work.to_path_buf();
        let mut parts = p.split('/').peekable();
        let mut prefix = String::new();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            cur.push(part);
            if idx.contains_key(&prefix) && !tgt.contains_key(&prefix) {
                continue;
            }
            if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CliError::Msg(format!(
                    "refusing to traverse symlink directory '{part}' for '{p}'"
                )));
            }
        }
    }
    let mut entries = Vec::new();
    for p in idx.keys().chain(unmerged.iter()) {
        if !tgt.contains_key(p) {
            let abs = work.join(p);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                fs::remove_file(&abs)?;
            }
        }
    }
    for (p, f) in &tgt {
        match idx.get(p) {
            Some(e) if e.oid == f.oid && e.mode == f.mode => entries.push(e.clone()),
            _ => {
                crate::cmd::switch_tree::ensure_safe_parent_dir(work, p)?;
                let abs = work.join(p);
                if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_symlink()) {
                    let _ = fs::remove_file(&abs);
                }
                let payload = repo.get_object(&f.oid)?.payload;
                if f.mode == 0o120000 {
                    let _ = fs::remove_file(&abs);
                    #[cfg(unix)]
                    {
                        use std::os::unix::ffi::OsStrExt;
                        let target = std::ffi::OsStr::from_bytes(&payload);
                        std::os::unix::fs::symlink(target, &abs)?;
                    }
                    #[cfg(not(unix))]
                    fs::write(&abs, &payload)?;
                } else {
                    fs::write(&abs, &payload)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perm = if f.mode == 0o100755 { 0o755 } else { 0o644 };
                        fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
                    }
                }
                let meta = fs::symlink_metadata(&abs)?;
                let mut e = stat_entry(p, f.oid, &meta);
                e.mode = f.mode;
                if f.mode == 0o120000 {
                    e.size = payload.len().min(u32::MAX as usize) as u32;
                }
                entries.push(e);
            }
        }
    }
    sort_entries(&mut entries);
    write_index(
        repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )
}

/// Make the index and working tree match `target` (the tree half of
/// `reset --hard`): tracked paths absent from `target` are removed, every
/// tracked file is rewritten, untracked files are left alone.
pub(crate) fn hard_reset_tree(repo: &Repository, work: &Path, target: &Oid) -> CliResult<()> {
    let prior = read_index(repo).map(|i| i.entries).unwrap_or_default();
    reset_tree_paths(repo, work, target, &prior, &target.to_hex())
}

/// Stage-0 entries that carry the skip-worktree or assume-unchanged bit
/// outside a sparse checkout (a sparse checkout puts its own bits back).
fn protected_entries<'a>(repo: &Repository, prior: &'a [IndexEntry]) -> Vec<&'a IndexEntry> {
    if crate::cmd::sparse_checkout::is_sparse(repo) {
        return Vec::new();
    }
    prior
        .iter()
        .filter(|e| e.stage() == 0 && (e.is_skip_worktree() || e.is_assume_unchanged()))
        .collect()
}

fn reset_tree_paths(
    repo: &Repository,
    work: &Path,
    target: &Oid,
    prior: &[IndexEntry],
    rev: &str,
) -> CliResult<()> {
    let prior_paths: Vec<String> = prior.iter().map(|e| e.path.clone()).collect();
    let prior_paths = prior_paths.as_slice();
    let target_files = crate::cmd::switch_tree::commit_files(repo, target)?;
    // Git leaves an entry with the skip-worktree or assume-unchanged bit to the
    // user: a reset that would change its content refuses, otherwise the bit
    // stays and a skip-worktree file is not touched (#1013).
    let protected = protected_entries(repo, prior);
    for e in &protected {
        if target_files
            .get(&e.path)
            .is_none_or(|f| f.oid != e.oid || f.mode != e.mode)
        {
            return Err(CliError::Exit(
                128,
                format!(
                    "error: Entry '{}' not uptodate. Cannot merge.
fatal: Could not reset index file to revision '{rev}'.",
                    e.path
                ),
            ));
        }
    }
    let kept_files: Vec<(String, Option<Vec<u8>>)> = protected
        .iter()
        .filter(|e| e.is_skip_worktree())
        .map(|e| (e.path.clone(), fs::read(work.join(&e.path)).ok()))
        .collect();
    let prior_set: HashSet<&str> = prior_paths.iter().map(String::as_str).collect();
    // Fail closed BEFORE removing prior paths or writing index if any target path
    // would traverse an untracked symlink ancestor inside the worktree.
    for path in target_files.keys() {
        let mut cur = work.to_path_buf();
        let mut parts = path.split('/').peekable();
        let mut prefix = String::new();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            cur.push(part);
            if prior_set.contains(prefix.as_str()) && !target_files.contains_key(&prefix) {
                continue;
            }
            if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(CliError::Msg(format!(
                    "refusing to traverse symlink directory '{part}' for '{path}'"
                )));
            }
        }
    }
    // Prior tracked paths absent from the target are removed (incl. staged new files).
    for p in prior_paths {
        if !target_files.contains_key(p) {
            let abs = work.join(p);
            if fs::symlink_metadata(&abs)
                .is_ok_and(|m| m.file_type().is_file() || m.file_type().is_symlink())
            {
                let _ = fs::remove_file(&abs);
            }
        }
    }
    // Zero-stat index forces a rewrite of every tracked file below.
    let mut entries = Vec::new();
    for (path, f) in &target_files {
        let mut e = index_entry_for(repo, path, f.oid, f.mode)?;
        e.size = u32::MAX;
        entries.push(e);
    }
    sort_entries(&mut entries);
    write_index(
        repo,
        &Index {
            version: 2,
            entries,
            extensions: Vec::new(),
        },
    )?;
    arks_remote::checkout_commit(repo, work, target)?;
    if !protected.is_empty() {
        for (path, bytes) in &kept_files {
            let abs = work.join(path);
            match bytes {
                Some(b) => fs::write(&abs, b)?,
                None => {
                    let _ = fs::remove_file(&abs);
                }
            }
        }
        let bits: HashMap<&str, &IndexEntry> =
            protected.iter().map(|e| (e.path.as_str(), *e)).collect();
        let mut index = read_index(repo)?;
        for e in &mut index.entries {
            let Some(old) = bits.get(e.path.as_str()) else {
                continue;
            };
            if old.is_assume_unchanged() {
                e.flags |= arks_index::CE_VALID;
            }
            if old.is_skip_worktree() {
                // The file is the user's: keep the old entry, bit and stat included.
                *e = (*old).clone();
            }
        }
        if index.version < 3 && index.entries.iter().any(|e| e.flags_extended.is_some()) {
            index.version = 3;
        }
        write_index(repo, &index)?;
    }
    Ok(())
}

/// Index entry for a working-tree file whose blob is `oid`, with stat data
/// from `meta` (so later status reads take the stat fast path).
pub(crate) fn stat_entry(path: &str, oid: Oid, meta: &fs::Metadata) -> IndexEntry {
    let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = crate::cmd::shared::file_times(meta);
    #[cfg(unix)]
    let (dev, ino, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let (dev, ino, uid, gid) = (0, 0, 0, 0);
    let mode = if meta.file_type().is_symlink() {
        0o120000
    } else {
        crate::cmd::shared::file_mode(meta)
    };
    IndexEntry {
        ctime_sec,
        ctime_nsec,
        mtime_sec,
        mtime_nsec,
        dev,
        ino,
        mode,
        uid,
        gid,
        size: meta.len().min(u32::MAX as u64) as u32,
        oid,
        flags: (path.len().min(0x0fff)) as u16,
        flags_extended: None,
        path: path.to_owned(),
    }
}

/// Zero-stat index entry for a tree blob (stat refresh happens on later reads).
fn index_entry_for(repo: &Repository, path: &str, oid: Oid, mode: u32) -> CliResult<IndexEntry> {
    // A gitlink names a commit of the submodule, which this object store
    // does not hold.
    let size = if mode == 0o160000 {
        0
    } else {
        repo.get_object(&oid)?.payload.len().min(u32::MAX as usize) as u32
    };
    Ok(IndexEntry {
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
        path: path.to_owned(),
    })
}

/// git-reset (mixed) report: `Unstaged changes after reset:` + `M`/`D` lines.
fn print_unstaged(repo: &Repository, work: &Path) -> CliResult<()> {
    let index = read_index(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let mut lines = Vec::new();
    for e in index.entries.iter().filter(|e| e.stage() == 0) {
        let abs = work.join(&e.path);
        if e.flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0)
        {
            lines.push(format!("A\t{}", e.path));
            continue;
        }
        match fs::metadata(&abs) {
            Err(_) => lines.push(format!("D\t{}", e.path)),
            Ok(m) => {
                if crate::cmd::shared::index_stat_matches(e, &m) {
                    continue;
                }
                let oid = eol_cfg.worktree_blob_oid(
                    repo,
                    work,
                    &e.path,
                    Some(&e.oid),
                    &fs::read(&abs)?,
                )?;
                if oid != e.oid {
                    lines.push(format!("M\t{}", e.path));
                }
            }
        }
    }
    if !lines.is_empty() {
        println!("Unstaged changes after reset:");
        for l in lines {
            println!("{l}");
        }
    }
    Ok(())
}

pub fn cmd_rm(args: &[String]) -> CliResult<()> {
    // git-rm: every option of `git rm -h`, directory pathspecs, the
    // up-to-date safety checks, and `rm '<path>'` output per removed entry.
    // Cite: https://git-scm.com/docs/git-rm
    use crate::cmd::opt_parse::{Mode, parse, read_pathspec_file};
    let p = parse("rm", args, crate::cmd::porcelain_opts::RM, Mode::default())?;
    let cached = p.on("cached");
    let recursive = p.on("-r");
    let force = p.on("force");
    let quiet = p.on("quiet");
    let dry_run = p.on("dry-run");
    let ignore_unmatch = p.on("ignore-unmatch");
    let mut paths = p.args();
    paths.extend(p.after_dashdash());
    if let Some(f) = p.value("pathspec-from-file") {
        if !paths.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        paths = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if paths.is_empty() {
        return Err(CliError::fatal(
            "No pathspec was given. Which files should I remove?",
        ));
    }
    let mut repo = open_repo()?;
    let work = work_tree(&repo)?;
    let mut index = read_index(&repo)?;
    let mut targets: Vec<String> = Vec::new();
    for p in &paths {
        let rel = crate::cmd::core::pathspec_rel(&work, p)?;
        let prefix = if rel.is_empty() {
            String::new()
        } else {
            format!("{rel}/")
        };
        let glob = [rel.clone()];
        let mut hits: Vec<String> = index
            .entries
            .iter()
            .filter(|e| {
                e.path == rel
                    || rel.is_empty()
                    || e.path.starts_with(&prefix)
                    || (rel.contains(['*', '?', '['])
                        && crate::cmd::log_format::path_in_specs(&e.path, &glob))
            })
            .map(|e| e.path.clone())
            .collect();
        hits.dedup();
        if hits.is_empty() {
            if ignore_unmatch {
                continue;
            }
            return Err(CliError::fatal(format!(
                "pathspec '{p}' did not match any files"
            )));
        }
        if rel.contains(['*', '?', '[']) && !hits.contains(&rel) {
            targets.extend(hits);
            continue;
        }
        if !recursive && !hits.contains(&rel) {
            return Err(CliError::fatal(format!(
                "not removing '{p}' recursively without -r"
            )));
        }
        targets.extend(hits);
    }
    targets.sort();
    targets.dedup();
    if !force {
        let head = head_blob_map(&repo)?;
        let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
        let mut staged_diff = Vec::new();
        let mut local_mod = Vec::new();
        let mut both = Vec::new();
        for t in &targets {
            let Some(e) = index
                .entries
                .iter()
                .find(|e| &e.path == t && e.stage() == 0)
            else {
                continue;
            };
            let abs = work.join(t);
            let wt_differs = if e.mode == 0o160000 {
                // A submodule with another commit checked out, modified or
                // untracked files is not removed without -f.
                crate::cmd::submodule_state::inspect_submodule(
                    &abs,
                    e.oid,
                    crate::cmd::submodule_state::IgnoreSubmodules::None,
                    0,
                )
                .is_dirty()
            } else {
                abs.is_file() && {
                    let meta = fs::metadata(&abs)?;
                    !crate::cmd::shared::index_stat_matches(e, &meta)
                        && eol_cfg.worktree_blob_oid(
                            &repo,
                            &work,
                            t,
                            Some(&e.oid),
                            &fs::read(&abs)?,
                        )? != e.oid
                }
            };
            let idx_differs = head.get(t) != Some(&e.oid);
            if idx_differs && wt_differs {
                both.push(t.clone());
            } else if !cached && idx_differs {
                staged_diff.push(t.clone());
            } else if !cached && wt_differs {
                local_mod.push(t.clone());
            }
        }
        let report = |list: &[String], what: &str, hint: &str| -> Option<String> {
            if list.is_empty() {
                return None;
            }
            let (one, many) = (
                format!("the following file {what}"),
                format!("the following files {what}"),
            );
            let mut m = format!("error: {}:\n", if list.len() == 1 { one } else { many });
            for p in list {
                m.push_str(&format!("    {p}\n"));
            }
            m.push_str(hint);
            Some(m)
        };
        let msgs: Vec<String> = [
            report(
                &both,
                &format!(
                    "{} staged content different from both the\nfile and the HEAD",
                    if both.len() == 1 { "has" } else { "have" }
                ),
                "(use -f to force removal)",
            ),
            report(
                &staged_diff,
                &format!(
                    "{} changes staged in the index",
                    if staged_diff.len() == 1 {
                        "has"
                    } else {
                        "have"
                    }
                ),
                "(use --cached to keep the file, or -f to force removal)",
            ),
            report(
                &local_mod,
                &format!(
                    "{} local modifications",
                    if local_mod.len() == 1 { "has" } else { "have" }
                ),
                "(use --cached to keep the file, or -f to force removal)",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !msgs.is_empty() {
            return Err(CliError::Exit(1, msgs.join("\n")));
        }
    }
    // Submodules among the targets. Their work tree is removed only when
    // the git directory lives outside it (under `.git/modules`), so no
    // history can be lost.
    let submodules: Vec<String> = index
        .entries
        .iter()
        .filter(|e| e.mode == 0o160000 && targets.contains(&e.path))
        .map(|e| e.path.clone())
        .collect();
    if !cached {
        for t in &submodules {
            if work.join(t).join(".git").is_dir() {
                return Err(CliError::fatal(format!(
                    "could not remove '{t}': the submodule keeps its git directory in its work tree; run 'git submodule absorbgitdirs' first"
                )));
            }
        }
    }
    for t in &targets {
        if !quiet {
            println!("rm '{t}'");
        }
    }
    if dry_run {
        return Ok(());
    }
    index.entries.retain(|e| !targets.contains(&e.path));
    if !cached {
        for t in &submodules {
            let abs = work.join(t);
            if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
                fs::remove_dir_all(&abs)?;
            }
            crate::cmd::submodule::context::restage_gitmodules(
                &mut repo, &work, &mut index, t, None,
            )?;
        }
    }
    write_index(&repo, &index)?;
    if !cached {
        for t in &targets {
            // A removed submodule leaves its parent directory, as in Git.
            if submodules.contains(t) {
                continue;
            }
            let abs = work.join(t);
            if abs.is_file() || abs.is_symlink() {
                fs::remove_file(&abs)?;
            }
            // Remove now-empty leading directories (git `remove_dir_recursively` class).
            let mut dir = abs.parent().map(Path::to_path_buf);
            while let Some(d) = dir {
                if d == work || fs::remove_dir(&d).is_err() {
                    break;
                }
                dir = d.parent().map(Path::to_path_buf);
            }
        }
    }
    Ok(())
}

pub fn cmd_mv(args: &[String]) -> CliResult<()> {
    // git-mv(1): `mv [-v] [-f] [-n] [-k] <source>... <destination>`; tracked
    // files and directories move in the work tree and the index.
    // Cite: https://git-scm.com/docs/git-mv
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse("mv", args, crate::cmd::porcelain_opts::MV, Mode::default())?;
    let verbose = p.on("verbose");
    let dry_run = p.on("dry-run");
    let force = p.on("force");
    let keep_going = p.on("-k");
    let mut argv = p.args();
    argv.extend(p.after_dashdash());
    if argv.len() < 2 {
        return Err(CliError::Exit(
            129,
            "usage: git mv [<options>] <source>... <destination>".into(),
        ));
    }
    let mut repo = open_repo()?;
    let work = work_tree(&repo)?;
    let mut index = read_index(&repo)?;
    // Submodules move as one entry: the gitlink, the work tree, the link to
    // the git directory and the `.gitmodules` path (git-mv).
    let gitlinks: HashSet<String> = index
        .entries
        .iter()
        .filter(|e| e.mode == 0o160000)
        .map(|e| e.path.clone())
        .collect();
    let mut moved_submodules: Vec<(String, String)> = Vec::new();
    let dest_arg = argv.pop().unwrap_or_default();
    let rel_of = |a: &str| -> CliResult<String> {
        let path = Path::new(a);
        if path.is_absolute() {
            rel_path_from_worktree(&work, path)
        } else {
            let rel = crate::cmd::core::path_rel(&work, a)?;
            Ok(rel)
        }
    };
    let dest_rel = rel_of(&dest_arg)?;
    let same_case_target = argv.len() == 1
        && rel_of(&argv[0]).ok().is_some_and(|s| {
            !s.is_empty()
                && s != dest_rel
                && s.eq_ignore_ascii_case(&dest_rel)
                && paths_refer_to_same_entry(&work.join(&s), &work.join(&dest_rel))
        });
    let dest_is_dir = argv.len() > 1 || (!same_case_target && work.join(&dest_rel).is_dir());
    if argv.len() > 1 && !work.join(&dest_rel).is_dir() {
        return Err(CliError::fatal(format!(
            "destination '{dest_arg}' is not a directory"
        )));
    }
    // (source, destination, is_dir, same_entry) after the checks git makes.
    let mut moves: Vec<(String, String, bool, bool)> = Vec::new();
    let mut targets: HashSet<String> = HashSet::new();
    for src_arg in &argv {
        let src = rel_of(src_arg)?;
        let dst = if dest_is_dir {
            let base = src.rsplit('/').next().unwrap_or(&src).to_string();
            if dest_rel.is_empty() {
                base
            } else {
                format!("{dest_rel}/{base}")
            }
        } else {
            dest_rel.clone()
        };
        let abs_src = work.join(&src);
        let abs_dst = work.join(&dst);
        let same_entry = src != dst
            && src.eq_ignore_ascii_case(&dst)
            && paths_refer_to_same_entry(&abs_src, &abs_dst);
        let prefix = format!("{src}/");
        let is_submodule = gitlinks.contains(&src);
        let tracked_dir = is_submodule || index.entries.iter().any(|e| e.path.starts_with(&prefix));
        let err = if fs::symlink_metadata(&abs_src).is_err() {
            Some("bad source")
        } else if abs_src.is_dir() && !tracked_dir {
            Some("source directory is empty")
        } else if !abs_src.is_dir() && !index.entries.iter().any(|e| e.path == src) {
            Some("not under version control")
        } else if src == dst || dst.starts_with(&prefix) {
            Some("can not move directory into itself")
        } else if !same_entry && abs_dst.exists() && (abs_src.is_dir() || !force) {
            Some("destination exists")
        } else {
            None
        };
        if let Some(why) = err {
            if keep_going {
                continue;
            }
            return Err(CliError::fatal(format!(
                "{why}, source={src}, destination={dst}"
            )));
        }
        let clash = claim_targets(&index, (&src, &abs_src), (&dst, &abs_dst), &mut targets);
        if let Some(why) = clash {
            if !keep_going {
                return Err(CliError::fatal(why));
            } else if !abs_src.is_dir() {
                continue;
            }
        }
        moves.push((src, dst, abs_src.is_dir() && !is_submodule, same_entry));
    }
    for (src, dst, is_dir, _) in &moves {
        if dry_run {
            println!("Checking rename of '{src}' to '{dst}'");
        }
        if verbose || dry_run {
            println!("Renaming {src} to {dst}");
        }
        if *is_dir && (verbose || dry_run) {
            let prefix = format!("{src}/");
            for e in index.entries.iter().filter(|e| e.path.starts_with(&prefix)) {
                println!("Renaming {} to {dst}/{}", e.path, &e.path[prefix.len()..]);
            }
        }
    }
    if dry_run {
        return Ok(());
    }
    for (src, dst, is_dir, same_entry) in &moves {
        let abs_src = work.join(src);
        let abs_dst = work.join(dst);
        if let Some(parent) = abs_dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if !*is_dir && !*same_entry && abs_dst.is_file() {
            fs::remove_file(&abs_dst)?;
        }
        let submodule_gitdir = gitlinks
            .contains(src)
            .then(|| crate::cmd::submodule::context::absorbed_gitdir(&abs_src))
            .flatten();
        if let Err(e) = fs::rename(&abs_src, &abs_dst) {
            if *same_entry
                && matches!(
                    e.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                )
            {
                let pid = std::process::id();
                let parent = abs_src.parent().unwrap_or(&work);
                let mut tmp = parent.join(format!(".arks-mv-{pid}.tmp"));
                let mut n = 0u32;
                while tmp.exists() {
                    n += 1;
                    tmp = parent.join(format!(".arks-mv-{pid}-{n}.tmp"));
                }
                fs::rename(&abs_src, &tmp)?;
                fs::rename(&tmp, &abs_dst)?;
            } else {
                return Err(e.into());
            }
        }
        if gitlinks.contains(src) {
            if let Some(gitdir) = &submodule_gitdir {
                crate::cmd::submodule::lifecycle::link_worktree(&abs_dst, gitdir)?;
            }
            moved_submodules.push((src.clone(), dst.clone()));
        }
        if *is_dir {
            let prefix = format!("{src}/");
            for e in index
                .entries
                .iter_mut()
                .filter(|e| e.path.starts_with(&prefix))
            {
                let rest = e.path[prefix.len()..].to_string();
                e.path = format!("{dst}/{rest}");
                e.flags = (e.flags & !0x0fff) | (e.path.len().min(0x0fff)) as u16;
            }
        } else {
            if !*same_entry {
                index.entries.retain(|e| &e.path != dst);
            }
            if let Some(e) = index.entries.iter_mut().find(|e| &e.path == src) {
                e.path = dst.clone();
                e.flags = (e.flags & !0x0fff) | (dst.len().min(0x0fff)) as u16;
            }
        }
    }
    for (src, dst) in &moved_submodules {
        crate::cmd::submodule::context::restage_gitmodules(
            &mut repo,
            &work,
            &mut index,
            src,
            Some(dst),
        )?;
    }
    sort_entries(&mut index.entries);
    write_index(&repo, &index)?;
    Ok(())
}

/// Record the new paths `mv` gives to `src`, and name the first that another
/// source has already. As in Git, the files of a directory count one by one,
/// and the target of a file counts only while it does not exist.
fn claim_targets(
    index: &Index,
    (src, abs_src): (&str, &Path),
    (dst, abs_dst): (&str, &Path),
    targets: &mut HashSet<String>,
) -> Option<String> {
    let is_dir = abs_src.is_dir();
    if !is_dir && abs_dst.exists() {
        return None;
    }
    let mut clash = None;
    // The stages of an unmerged path are one file.
    for same in index.entries.chunk_by(|a, b| a.path == b.path) {
        let e = &same[0];
        let Some(rest) = e.path.strip_prefix(src) else {
            continue;
        };
        let moves = if is_dir {
            rest.starts_with('/')
        } else {
            rest.is_empty()
        };
        let target = format!("{dst}{rest}");
        if moves && !targets.insert(target.clone()) && clash.is_none() {
            clash = Some(format!(
                "multiple sources for the same target, source={}, destination={target}",
                e.path
            ));
        }
    }
    clash
}

/// Returns `true` when `abs_src` and `abs_dst` resolve to the same underlying directory entry
/// (e.g. a case-only rename on a case-insensitive filesystem like Windows NTFS).
fn paths_refer_to_same_entry(abs_src: &Path, abs_dst: &Path) -> bool {
    let (Ok(m1), Ok(m2)) = (fs::symlink_metadata(abs_src), fs::symlink_metadata(abs_dst)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m1.dev() == m2.dev() && m1.ino() == m2.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (m1, m2);
        matches!(
            (fs::canonicalize(abs_src), fs::canonicalize(abs_dst)),
            (Ok(a), Ok(b)) if a == b
        )
    }
}

pub fn cmd_clean(args: &[String]) -> CliResult<()> {
    // git-clean: `-n`/`--dry-run`, `-f`, `-d`, `-x`, `-q`, pathspecs; cleans
    // below the current directory; without `-d` or a pathspec, untracked
    // directories are left alone. clean.requireForce defaults to true.
    // Cite: https://git-scm.com/docs/git-clean
    // Ignore rules (gitignore(5)) apply unless `-x`; `-X` removes only ignored files.
    use crate::cmd::clean::{Remover, Selection, exclude_line};
    use crate::cmd::ignore::Ignore;
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse(
        "clean",
        args,
        crate::cmd::porcelain_opts::CLEAN,
        Mode::default(),
    )?;
    let force = p.count("force");
    let dry_run = p.on("dry-run");
    let interactive = p.on("interactive");
    let dirs = p.on("-d");
    let quiet = p.on("quiet");
    let excludes: Vec<String> = p
        .values("exclude")
        .iter()
        .map(|e| exclude_line(e))
        .collect();
    let only_ignored = p.on("-X");
    if p.on("-x") && only_ignored {
        return Err(CliError::fatal(
            "options '-x' and '-X' cannot be used together",
        ));
    }
    let mut paths = p.args();
    paths.extend(p.after_dashdash());
    // Read as a plain name, `:!keep` would not protect `keep`.
    if let Some(spec) = paths.iter().find(|s| s.len() > 1 && s.starts_with(':')) {
        return Err(CliError::fatal(format!(
            "pathspec magic in '{spec}' is not supported by clean"
        )));
    }
    let repo = open_repo()?;
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let require_force = cfg
        .get("clean.requireForce")
        .map(|v| {
            !matches!(
                v.to_ascii_lowercase().as_str(),
                "false" | "no" | "off" | "0"
            )
        })
        .unwrap_or(true);
    if force == 0 && !dry_run && !interactive && require_force {
        return Err(CliError::fatal(
            "clean.requireForce defaults to true and neither -i, -n, nor -f given; refusing to clean",
        ));
    }
    let work = work_tree(&repo)?;
    let index = read_index(&repo)?;
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let cwd_rel = crate::util::cwd()
        .ok()
        .and_then(|c| {
            canon(&c)
                .strip_prefix(canon(&work))
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .unwrap_or_default();
    let mut specs: Vec<String> = Vec::new();
    for p in &paths {
        // As in Git, a path that leaves the work tree on its way is outside,
        // even when it comes back in.
        let mut depth = cwd_rel.split('/').filter(|c| !c.is_empty()).count();
        for part in Path::new(p).components() {
            match part {
                std::path::Component::Normal(_) => depth += 1,
                std::path::Component::ParentDir if depth > 0 => depth -= 1,
                std::path::Component::ParentDir if !Path::new(p).is_absolute() => {
                    return Err(CliError::fatal(format!(
                        "{p}: '{p}' is outside repository at '{}'",
                        canon(&work).display()
                    )));
                }
                _ => {}
            }
        }
        let mut rel = crate::cmd::core::pathspec_rel(&work, p)?;
        // A trailing slash selects a directory, not a link to one; `.` and
        // `..` are read as if they had one.
        let last = p.rsplit('/').next().unwrap_or(p);
        if matches!(last, "" | "." | "..") && !rel.is_empty() {
            rel.push('/');
        }
        specs.push(rel);
    }
    if paths.is_empty() {
        specs.push(cwd_rel.clone());
    }
    // With `-x` only the `-e` patterns still protect a file.
    let rules = if p.on("-x") {
        Ignore::explicit(&work)
    } else {
        Ignore::new(&work)
    };
    let selected = Selection {
        work: &work,
        rules: rules.with_cli_patterns(&excludes),
        only_ignored,
        directories: dirs || !paths.is_empty(),
        nested_repositories: force > 1,
        specs,
    }
    .entries(&index.entries);
    // As in Git, a path that cannot be examined ends the command before
    // anything is deleted.
    for entry in &selected {
        entry.examine(&work)?;
    }
    let display = |p: &str| -> String {
        if cwd_rel.is_empty() {
            return p.to_string();
        }
        let pre: Vec<&str> = cwd_rel.split('/').collect();
        let comps: Vec<&str> = p.split('/').collect();
        let mut common = 0;
        while common < pre.len() && common + 1 < comps.len() && pre[common] == comps[common] {
            common += 1;
        }
        let shown = format!(
            "{}{}",
            "../".repeat(pre.len() - common),
            comps[common..].join("/")
        );
        if shown.is_empty() {
            "./".to_string()
        } else {
            shown
        }
    };
    if interactive {
        // `clean -i`: list the candidates, then the command menu; answers come
        // from stdin and end of input quits.
        let items: Vec<String> = selected.iter().map(|e| display(&e.name(&work))).collect();
        if items.is_empty() {
            return Ok(());
        }
        println!(
            "Would remove the following item{}:",
            if items.len() == 1 { "" } else { "s" }
        );
        for i in &items {
            println!("  {i}");
        }
        println!("*** Commands ***");
        println!("    1: clean                2: filter by pattern    3: select by numbers");
        println!("    4: ask each             5: quit                 6: help");
        print!("What now> ");
        let mut line = String::new();
        let n = std::io::stdin().read_line(&mut line).unwrap_or(0);
        if n == 0 || matches!(line.trim(), "5" | "q" | "quit") {
            println!("Bye.");
            return Ok(());
        }
        if !matches!(line.trim(), "1" | "c" | "clean") {
            return Err(CliError::NotImplemented(
                "clean -i: only 'clean' and 'quit' are implemented".into(),
            ));
        }
    }
    let mut remover = Remover {
        dry_run,
        quiet,
        current_dir: work.join(&cwd_rel),
        failed: false,
    };
    for entry in &selected {
        remover.remove(entry, &display(&entry.name(&work)));
    }
    if remover.failed {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// Worktree-relative pathspec (cwd-relative input), `/`-separated, no trailing slash.
fn pathspec(work: &Path, p: &str) -> CliResult<String> {
    crate::cmd::core::refuse_empty_pathspec(p)?;
    let abs = std::env::current_dir()
        .map(|c| c.join(p))
        .unwrap_or_else(|_| std::path::PathBuf::from(p));
    let rel = abs
        .strip_prefix(work)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| p.replace('\\', "/"));
    let rel = rel
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string();
    Ok(if rel == "." { String::new() } else { rel })
}

/// Same pathspec rules as `log` (prefix match or whole-path glob).
fn path_matches(path: &str, specs: &[String]) -> bool {
    crate::cmd::log_format::path_in_specs(path, specs)
}

/// Tracked paths as they are in the working tree (missing files omitted).
/// Hashes without writing objects; stat-clean entries reuse the index OID.
pub(crate) fn worktree_map(repo: &Repository, work: &Path) -> CliResult<HashMap<String, Oid>> {
    let index = read_index(repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let repo_cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let check_symlinks = repo_cfg.get_bool("core.symlinks").unwrap_or(true);
    let mut out = HashMap::new();
    for e in index.entries.iter().filter(|e| e.stage() == 0) {
        let abs = work.join(&e.path);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let ft = meta.file_type();
        if e.mode == 0o160000 {
            if ft.is_dir() {
                out.insert(e.path.clone(), e.oid);
            }
            continue;
        }
        let is_link = ft.is_symlink();
        let fallback_plain_link = !check_symlinks && e.mode == 0o120000 && !is_link && ft.is_file();
        if !ft.is_file() && !is_link {
            continue;
        }
        if crate::cmd::shared::index_stat_matches(e, &meta) {
            out.insert(e.path.clone(), e.oid);
            continue;
        }
        let oid = if is_link {
            let bytes = crate::cmd::shared::read_link_git_bytes(&abs)?;
            RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())?
        } else if fallback_plain_link {
            let bytes = fs::read(&abs)?;
            RawObject::new(ObjectKind::Blob, bytes).oid(repo.object_format())?
        } else {
            let raw = fs::read(&abs)?;
            eol_cfg.worktree_blob_oid(repo, work, &e.path, Some(&e.oid), &raw)?
        };
        out.insert(e.path.clone(), oid);
    }
    Ok(out)
}
