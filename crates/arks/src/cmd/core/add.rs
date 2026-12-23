//! Index staging (`git add`), sparse-checkout path refusal, and pathspec helpers.

use super::apply_clean_filter;
use crate::cmd::shared::{
    effective_file_mode, file_mode, file_times, index_file_mtime, index_stat_matches_clean,
    trust_filemode,
};
use crate::error::{CliError, CliResult};
use crate::util::{
    cwd, expand_sparse_entries_matching, open_repo, read_index_raw, work_tree, write_index,
};
use arks_index::{IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject, write_loose};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

pub fn cmd_add(args: &[String]) -> CliResult<()> {
    // Every option of `git add -h` parses through the shared table.
    // FS3: hunk-level `-p`, `-e` edit, `-i` menu (plus FS1 scripted/TTY answers).
    // Cite: https://git-scm.com/docs/git-add
    use crate::cmd::opt_parse::{Mode, parse, read_pathspec_file};
    let p = parse(
        "add",
        args,
        crate::cmd::porcelain_opts::ADD,
        Mode::default(),
    )?;
    let mut pathspecs = p.args();
    pathspecs.extend(p.after_dashdash());
    if let Some(f) = p.value("pathspec-from-file") {
        if !pathspecs.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        pathspecs = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if p.on("interactive") {
        let mut a = vec!["-i".to_string()];
        a.extend(pathspecs);
        return crate::cmd::interactive_patch::cmd_add_interactive(&a);
    }
    if p.on("edit") {
        return crate::cmd::interactive_patch::cmd_add_edit(&["-e".to_string()]);
    }
    if p.on("patch") {
        let mut a = vec!["-p".to_string()];
        a.extend(pathspecs);
        return crate::cmd::interactive_patch::cmd_add_patch_hunks(&a);
    }
    let dry_run = p.on("dry-run");
    let verbose = p.on("verbose") || dry_run;
    let force = p.on("force");
    let sparse = p.on("sparse");
    let intent = p.on("intent-to-add");
    let ignore_missing = p.on("ignore-missing");
    if ignore_missing && !dry_run {
        return Err(CliError::fatal(
            "the option '--ignore-missing' requires '--dry-run'",
        ));
    }
    let renormalize = p.on("renormalize");
    // `--no-all` / `--ignore-removal`: stage additions and modifications only.
    let no_removal = p.flag("all") == Some(false) || p.on("ignore-removal");
    let all = p.on("all");
    let update = p.on("update") || renormalize;
    if all && update {
        return Err(CliError::fatal(
            "options '-A' and '-u' cannot be used together",
        ));
    }
    if p.on("refresh") {
        // Refresh only rewrites cached stat data; the staged content is unchanged.
        if pathspecs.is_empty() {
            eprintln!("Nothing specified, nothing added.");
        }
        return Ok(());
    }
    let chmod_mode: Option<u32> = match p.value("chmod").as_deref() {
        None => None,
        Some("+x") => Some(0o100755),
        Some("-x") => Some(0o100644),
        Some(other) => {
            return Err(CliError::fatal(format!(
                "--chmod param '{other}' must be either -x or +x"
            )));
        }
    };
    if pathspecs.is_empty() && !all && !update {
        open_repo()?;
        eprintln!("Nothing specified, nothing added.\nhint: Maybe you wanted to say 'git add .'?");
        return Ok(());
    }
    for p in &pathspecs {
        refuse_empty_pathspec(p)?;
    }
    let positional: Vec<&String> = pathspecs.iter().collect();
    // HOOK-005 (M20 Cx-4): nested index write under held lock (hook/agent) refuse-closed.
    // Keep LOCK-001/LOCK-004 + retry guidance so Cm-2/Cx-2 regressions stay honest.
    {
        let repo = open_repo()?;
        // FS-007 opt-in refuse when .git under sync root (ARKS_HOST_ENV_REFUSE_SYNC=1).
        // IDX-004 (M20 Cx-5): split-index sharedindex.lock race refuse.
        let shared = repo.git_dir().join("sharedindex.lock");
        if shared.is_file() {
            return Err(CliError::Msg(format!(
                "{} (IDX-004 — split-index / sharedindex.lock contention refuse; no parallel shared-index dialect)",
                shared.display()
            )));
        }
        // MISC-008 (M20 Cx-7): sparse cone rewrite vs concurrent materialize.
        let sparse_lock = repo.git_dir().join("info/sparse-checkout.lock");
        if sparse_lock.is_file() {
            return Err(CliError::Msg(format!(
                "{} (MISC-008 — parallel sparse-checkout cone vs materialize refuse; lease ≠ skip)",
                sparse_lock.display()
            )));
        }
        // MISC-019 (M20 Cx-5): concurrent gitattributes install.
        if let Ok(wt) = work_tree(&repo) {
            let attr_lock = wt.join(".gitattributes.lock");
            if attr_lock.is_file() {
                return Err(CliError::Msg(format!(
                    "{} (MISC-019 — concurrent .gitattributes install refuse; lease ≠ skip)",
                    attr_lock.display()
                )));
            }
        }
        let lock = arks_index::index_lock_path(&repo.index_path());
        if lock.is_file() {
            return Err(CliError::Msg(format!(
                "{} (index locked; LOCK-001 exclusive create; LOCK-004 porcelain die-class; HOOK-005 nested index write refuse; retry after the holder finishes — no skip)",
                lock.display()
            )));
        }
    }
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let trust_fm = trust_filemode(&repo);
    let cwd_is_work = cwd().ok().as_deref() == Some(work.as_path());
    // The lock is taken before the index is read and kept until it is written,
    // so two `add` runs cannot start from the same index and drop each other's
    // entry (#1015). A dry run writes nothing and takes no lock.
    let _index_lock = if dry_run {
        None
    } else {
        Some(arks_index::hold_index_lock(&repo.index_path())?)
    };
    let mut index = read_index_raw(&repo)?;

    // Globs and pathspec magic are resolved to the literal paths they select
    // (#1014, #1017); everything below works on literal paths.
    let resolved =
        super::add_pathspec::resolve(&work, &index.entries, &positional, !force, ignore_missing)?;
    let positional: Vec<&String> = match &resolved {
        Some(paths) if paths.is_empty() => return Ok(()),
        Some(paths) => paths.iter().collect(),
        None => positional,
    };

    if sparse && index.has_sparse_dirs() && (all || update || positional.is_empty()) {
        let _ = crate::util::expand_index_if_sparse(&repo, &mut index)?;
    } else if !positional.is_empty()
        && (index.has_sparse_dirs() || index.entries.iter().any(IndexEntry::is_skip_worktree))
    {
        let mut sparse_refused: Vec<String> = Vec::new();
        let mut dirs_to_expand: HashSet<String> = HashSet::new();
        let mut expand_all_sparse = false;
        for p in &positional {
            let rel = pathspec_rel(&work, p)?;
            if rel.is_empty() {
                if sparse && index.has_sparse_dirs() {
                    expand_all_sparse = true;
                }
                continue;
            }
            let rel_prefix = format!("{rel}/");
            let mut hit_sparse_dir = false;
            for e in &index.entries {
                if e.is_sparse_dir() {
                    let dir_no_slash = e.path.trim_end_matches('/');
                    if rel == dir_no_slash || rel.starts_with(e.path.as_str()) {
                        hit_sparse_dir = true;
                        if sparse {
                            dirs_to_expand.insert(e.path.clone());
                        } else {
                            sparse_refused.push((*p).clone());
                        }
                        break;
                    }
                    if sparse && e.path.starts_with(&rel_prefix) {
                        dirs_to_expand.insert(e.path.clone());
                    }
                }
            }
            if !hit_sparse_dir && !sparse {
                let prefix = format!("{rel}/");
                let start = index
                    .entries
                    .partition_point(|e| e.path.as_str() < rel.as_str());
                let mut any_matching = false;
                let mut all_skipped = true;
                for e in index.entries.iter().skip(start) {
                    if e.path == rel || e.path.starts_with(&prefix) {
                        if e.stage() == 0 {
                            any_matching = true;
                            if !e.is_skip_worktree() {
                                all_skipped = false;
                                break;
                            }
                        }
                    } else if e.path.as_bytes() > prefix.as_bytes() {
                        break;
                    }
                }
                if any_matching && all_skipped {
                    sparse_refused.push((*p).clone());
                }
            }
        }
        if !sparse_refused.is_empty() {
            return Err(sparse_path_refusal(&sparse_refused));
        }
        if expand_all_sparse {
            let _ = crate::util::expand_index_if_sparse(&repo, &mut index)?;
        } else if !dirs_to_expand.is_empty() {
            let _ =
                expand_sparse_entries_matching(&repo, &mut index, |d| dirs_to_expand.contains(d))?;
        }
    }
    let mut tracked_idxs: Vec<usize> = Vec::new();
    let mut new_paths: Vec<String> = Vec::new();
    let mut select_all_tracked = false;

    let stage0_exact = |entries: &[IndexEntry], rel: &str| -> Option<usize> {
        let start = entries.partition_point(|e| e.path.as_str() < rel);
        let mut i = start;
        while i < entries.len() && entries[i].path == rel {
            if entries[i].stage() == 0 {
                return Some(i);
            }
            i += 1;
        }
        None
    };

    if all || update {
        let mut specs: Vec<String> = Vec::with_capacity(positional.len());
        for p in &positional {
            specs.push(pathspec_rel(&work, p)?);
        }
        let unfiltered = specs.is_empty() || specs.iter().any(|s| s.is_empty());
        if all {
            let mut untracked = Vec::new();
            crate::cmd::shared::collect_untracked_sorted(
                &work,
                &work,
                &index.entries,
                &mut untracked,
                true,
            )?;
            if unfiltered {
                new_paths.extend(untracked);
            } else {
                new_paths.extend(
                    untracked
                        .into_iter()
                        .filter(|x| crate::cmd::log_format::path_in_specs(x, &specs)),
                );
            }
        }
        if unfiltered {
            select_all_tracked = true;
            // Unmerged paths have no stage-0 entry; `-u` resolves them from the
            // working tree like `-A` does (git-add(1) `-u`; #1003).
            let mut prev_unmerged = "";
            for e in &index.entries {
                if e.stage() != 0 && e.path != prev_unmerged {
                    prev_unmerged = &e.path;
                    if stage0_exact(&index.entries, &e.path).is_none() {
                        new_paths.push(e.path.clone());
                    }
                }
            }
        } else {
            for (idx, e) in index.entries.iter().enumerate() {
                if !crate::cmd::log_format::path_in_specs(&e.path, &specs) {
                    continue;
                }
                if e.stage() == 0 {
                    tracked_idxs.push(idx);
                } else if stage0_exact(&index.entries, &e.path).is_none() {
                    new_paths.push(e.path.clone());
                }
            }
        }
    }

    // Pathspecs (git-add §DESCRIPTION): a directory (including `.` = the whole
    // tree) adds untracked files below it and stages modifications and
    // removals of tracked files below it.
    let mut ignore = crate::cmd::ignore::Ignore::new(&work);
    let mut ignored_named: Vec<String> = Vec::new();
    for p in &positional {
        let rel = pathspec_rel(&work, p)?;
        if is_forbidden_dotgit_path(&rel) {
            return Err(CliError::fatal(format!("Invalid path '{rel}'")));
        }
        let abs = if rel.is_empty() {
            work.clone()
        } else {
            work.join(&rel)
        };
        let mut matched_tracked = false;
        let mut has_exact_stage0 = false;
        if rel.is_empty() {
            select_all_tracked = true;
            matched_tracked = index.entries.iter().any(|e| e.stage() == 0);
            if !update {
                let mut prev_unmerged = "";
                for e in &index.entries {
                    if e.stage() != 0 && e.path != prev_unmerged {
                        prev_unmerged = &e.path;
                        if stage0_exact(&index.entries, &e.path).is_none() {
                            new_paths.push(e.path.clone());
                        }
                    }
                }
            }
        } else {
            let prefix = format!("{rel}/");
            let start = index
                .entries
                .partition_point(|e| e.path.as_str() < rel.as_str());
            for (idx, e) in index.entries.iter().enumerate().skip(start) {
                if e.path == rel {
                    if e.stage() == 0 {
                        matched_tracked = true;
                        has_exact_stage0 = true;
                        if !select_all_tracked {
                            tracked_idxs.push(idx);
                        }
                    } else if !update && stage0_exact(&index.entries, &e.path).is_none() {
                        new_paths.push(e.path.clone());
                    }
                } else if e.path.starts_with(&prefix) {
                    if e.stage() == 0 {
                        matched_tracked = true;
                        if !select_all_tracked {
                            tracked_idxs.push(idx);
                        }
                    } else if !update && stage0_exact(&index.entries, &e.path).is_none() {
                        new_paths.push(e.path.clone());
                    }
                } else if e.path.as_bytes() > prefix.as_bytes() {
                    break;
                }
            }
        }
        // A path in an untracked repository belongs to that one: nothing is staged for it.
        if !matched_tracked
            && fs::symlink_metadata(&abs).is_ok()
            && let Some(repository) =
                crate::cmd::shared::untracked_repository_at(&work, &rel, &index.entries)
        {
            let dir = repository.trim_end_matches('/');
            let excluded = ignore.matching_with_parents(dir, true);
            if !force && excluded.is_some_and(|m| m.excluded) {
                ignored_named.push(dir.to_string());
            } else if !update && rel == dir {
                new_paths.push(repository);
            }
            continue;
        }
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
            if !update {
                crate::cmd::shared::collect_untracked_sorted(
                    &work,
                    &abs,
                    &index.entries,
                    &mut new_paths,
                    !force,
                )?;
            }
        } else if fs::symlink_metadata(&abs).is_err() && !matched_tracked {
            if ignore_missing {
                continue;
            }
            return Err(CliError::fatal(format!(
                "pathspec '{p}' did not match any files"
            )));
        } else if !has_exact_stage0 {
            if !force && ignore.is_ignored(&rel, false) {
                ignored_named.push(rel.clone());
            } else if !update {
                new_paths.push(rel.clone());
            }
        }
    }

    if select_all_tracked {
        tracked_idxs.clear();
        tracked_idxs.reserve(index.entries.len());
        for (idx, e) in index.entries.iter().enumerate() {
            if e.stage() == 0 && !e.is_sparse_dir() && (!e.is_skip_worktree() || sparse) {
                tracked_idxs.push(idx);
            }
        }
    } else {
        tracked_idxs.sort_unstable();
        tracked_idxs.dedup();
    }
    new_paths.sort();
    new_paths.dedup();
    if !new_paths.is_empty() && !index.entries.is_empty() {
        new_paths.retain(|p| stage0_exact(&index.entries, p).is_none());
        if !sparse && index.has_sparse_dirs() {
            new_paths.retain(|p| {
                !index
                    .entries
                    .iter()
                    .any(|e| e.is_sparse_dir() && p.starts_with(e.path.as_str()))
            });
        }
    }

    if !ignored_named.is_empty() {
        let mut msg =
            String::from("The following paths are ignored by one of your .gitignore files:\n");
        for r in &ignored_named {
            msg.push_str(r);
            msg.push('\n');
        }
        msg.push_str("hint: Use -f if you really want to add them.");
        return Err(CliError::Exit(1, msg));
    }

    let repositories = {
        let warn = p.flag("warn-embedded-repo") != Some(false);
        super::add_repository::entries(&repo, &work, &mut new_paths, warn, intent)?
    };
    let mut updates: HashMap<String, IndexEntry> = HashMap::new();
    let mut removals: HashSet<String> = HashSet::new();
    // Gitlinks: a populated submodule is recorded as the commit it has
    // checked out, never as its files (git-add, gitsubmodules(7)). A gitlink
    // whose directory is gone still goes through the removal path below.
    tracked_idxs.retain(|&idx| {
        let e = &index.entries[idx];
        if e.mode != 0o160000 {
            return true;
        }
        let abs = work.join(&e.path);
        if !fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
            return true;
        }
        if let Some(head) = crate::cmd::submodule_state::open_submodule_repo(&abs)
            .and_then(|sub| sub.head_oid().ok())
            && head != e.oid
        {
            let mut bumped = e.clone();
            bumped.oid = head;
            updates.insert(bumped.path.clone(), bumped);
        }
        false
    });
    let mut dirty: Vec<String> = Vec::new();
    let mut intents: Vec<String> = Vec::new();

    // Parallel stat classification of tracked stage-0 entries (ce_match_stat
    // short-circuit; gitformat-index). Uses relative paths when cwd == work.
    if !tracked_idxs.is_empty() {
        let entries = &index.entries;
        let index_mtime = index_file_mtime(&repo);
        let workers = parallel_workers(tracked_idxs.len());
        let classify_slice = |slice: &[usize]| -> (Vec<String>, Vec<String>) {
            let mut local_dirty = Vec::new();
            let mut local_removals = Vec::new();
            for &idx in slice {
                let existing = &entries[idx];
                // Assume-unchanged entries are taken as clean, as Git's
                // `ie_match_stat`; neither staged nor removed (#1013).
                if existing.is_sparse_dir()
                    || (existing.is_skip_worktree() && !sparse)
                    || existing.is_assume_unchanged()
                {
                    continue;
                }
                let meta_res = if cwd_is_work {
                    fs::symlink_metadata(Path::new(&existing.path))
                } else {
                    fs::symlink_metadata(work.join(&existing.path))
                };
                let Ok(meta) = meta_res else {
                    if !no_removal && !existing.is_skip_worktree() {
                        local_removals.push(existing.path.clone());
                    }
                    continue;
                };
                let is_link = meta.file_type().is_symlink();
                if !is_link && !meta.file_type().is_file() {
                    if !no_removal && !existing.is_skip_worktree() {
                        local_removals.push(existing.path.clone());
                    }
                    continue;
                }
                if chmod_mode.is_none() && !renormalize {
                    let expected_mode = if is_link {
                        0o120000
                    } else if !trust_fm && (existing.mode & 0o170000) == 0o100000 {
                        existing.mode
                    } else {
                        file_mode(&meta)
                    };
                    if existing.mode == expected_mode
                        && index_stat_matches_clean(existing, &meta, index_mtime)
                    {
                        continue;
                    }
                }
                local_dirty.push(existing.path.clone());
            }
            (local_dirty, local_removals)
        };

        if workers <= 1 {
            let (d, r) = classify_slice(&tracked_idxs);
            dirty.extend(d);
            removals.extend(r);
        } else {
            let chunk = tracked_idxs.len().div_ceil(workers);
            let mut parts: Vec<(Vec<String>, Vec<String>)> = Vec::with_capacity(workers);
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for slice in tracked_idxs.chunks(chunk) {
                    handles.push(scope.spawn(move || classify_slice(slice)));
                }
                for h in handles {
                    parts.push(h.join().expect("add stat worker"));
                }
            });
            for (d, r) in parts {
                dirty.extend(d);
                removals.extend(r);
            }
        }
    }

    // Classify untracked / unmerged candidate paths (on `-u` only unmerged
    // paths reach this list).
    if !new_paths.is_empty() {
        let workers = parallel_workers(new_paths.len());
        let classify_new = |slice: &[String]| -> Vec<String> {
            let mut keep = Vec::new();
            for rel in slice {
                let meta_res = if cwd_is_work {
                    fs::symlink_metadata(Path::new(rel))
                } else {
                    fs::symlink_metadata(work.join(rel))
                };
                let Ok(meta) = meta_res else {
                    continue;
                };
                if !meta.file_type().is_symlink() && !meta.file_type().is_file() {
                    continue;
                }
                keep.push(rel.clone());
            }
            keep
        };
        let valid_new = if workers <= 1 {
            classify_new(&new_paths)
        } else {
            let chunk = new_paths.len().div_ceil(workers);
            let mut out = Vec::with_capacity(new_paths.len());
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for slice in new_paths.chunks(chunk) {
                    handles.push(scope.spawn(move || classify_new(slice)));
                }
                for h in handles {
                    out.extend(h.join().expect("add new-path stat worker"));
                }
            });
            out
        };
        // An unmerged path without a file is resolved as deleted.
        if (all || update) && !intent {
            removals.extend(
                new_paths
                    .iter()
                    .filter(|p| crate::cmd::shared::index_contains_path(&index.entries, p))
                    .filter(|p| fs::symlink_metadata(work.join(p)).is_err())
                    .cloned(),
            );
        }
        if intent {
            intents.extend(valid_new);
        } else {
            dirty.extend(valid_new);
        }
    }

    let named_repositories: Vec<String> = repositories.shown();
    let without_commit = repositories.without_commit;
    let stops = without_commit.as_deref().filter(|_| !p.on("ignore-errors"));
    updates.extend(
        repositories
            .entries
            .into_iter()
            .map(|e| (e.path.clone(), e)),
    );

    // `--dry-run` / `--verbose`: name each path, in path order.
    if verbose {
        let added = dirty.iter().chain(&intents).chain(&named_repositories);
        super::add_shown::name_paths(&index.entries, added, removals.iter(), stops);
    }
    if stops.is_some() {
        return super::add_repository::refuse(without_commit.as_deref(), true);
    }
    if dry_run {
        return super::add_repository::refuse(without_commit.as_deref(), false);
    }
    for rel in intents {
        // `-N`: an empty-blob entry flagged intent-to-add (index v3 extended flag).
        let meta = fs::symlink_metadata(work.join(&rel))?;
        let mut e = crate::cmd::working_tree::stat_entry(
            &rel,
            RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?,
            &meta,
        );
        e.size = 0;
        e.flags |= arks_index::CE_EXTENDED;
        e.flags_extended = Some(INTENT_TO_ADD);
        updates.insert(rel, e);
    }
    if !dirty.is_empty() {
        let objects_dir = repo.store().objects_dir().to_path_buf();
        let common_dir = repo.common_dir().to_path_buf();
        let eol_cfg = crate::cmd::attr::EolConfig::load(&common_dir);
        let format = repo.object_format();
        let entry_meta_of = |rel: &str| -> (Option<arks_oid::Oid>, Option<u32>) {
            let idx = stage0_exact(&index.entries, rel);
            let oid = if renormalize {
                None
            } else {
                idx.map(|i| index.entries[i].oid)
            };
            let mode = idx.map(|i| index.entries[i].mode);
            (oid, mode)
        };
        let workers = parallel_workers(dirty.len());
        if workers <= 1 {
            for rel in dirty {
                let (existing_oid, existing_mode) = entry_meta_of(&rel);
                let entry = stage_blob_entry(
                    &repo,
                    &work,
                    &objects_dir,
                    &eol_cfg,
                    &rel,
                    existing_oid.as_ref(),
                    existing_mode,
                    trust_fm,
                    chmod_mode,
                    format,
                )?;
                updates.insert(rel, entry);
            }
        } else {
            let chunk = dirty.len().div_ceil(workers);
            let mut staged: Vec<IndexEntry> = Vec::with_capacity(dirty.len());
            let mut worker_err: Option<CliError> = None;
            let entries_ref = &index.entries;
            let repo_ref = &repo;
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for piece in dirty.chunks(chunk) {
                    let objects_dir = &objects_dir;
                    let eol_cfg = &eol_cfg;
                    let work = &work;
                    handles.push(scope.spawn(move || -> CliResult<Vec<IndexEntry>> {
                        let mut local = Vec::with_capacity(piece.len());
                        for rel in piece {
                            let idx = stage0_exact(entries_ref, rel);
                            let existing_oid = if renormalize {
                                None
                            } else {
                                idx.map(|i| entries_ref[i].oid)
                            };
                            let existing_mode = idx.map(|i| entries_ref[i].mode);
                            local.push(stage_blob_entry(
                                repo_ref,
                                work,
                                objects_dir,
                                eol_cfg,
                                rel,
                                existing_oid.as_ref(),
                                existing_mode,
                                trust_fm,
                                chmod_mode,
                                format,
                            )?);
                        }
                        Ok(local)
                    }));
                }
                for h in handles {
                    match h.join() {
                        Ok(Ok(local)) => staged.extend(local),
                        Ok(Err(e)) => {
                            worker_err = Some(e);
                            break;
                        }
                        Err(_) => {
                            worker_err = Some(CliError::Msg("add: worker panicked".into()));
                            break;
                        }
                    }
                }
            });
            if let Some(e) = worker_err {
                return Err(e);
            }
            for entry in staged {
                updates.insert(entry.path.clone(), entry);
            }
        }
    }
    if !updates.is_empty() || !removals.is_empty() {
        if index.has_sparse_dirs() && !updates.is_empty() {
            let _ = expand_sparse_entries_matching(&repo, &mut index, |d| {
                updates.keys().any(|k| k.starts_with(d))
            })?;
        }
        index.entries.retain(|e| {
            if updates.contains_key(&e.path) {
                return false;
            }
            if removals.contains(&e.path) {
                return false;
            }
            true
        });
        index.entries.extend(updates.into_values());
        sort_entries(&mut index.entries);
        if index.entries.iter().any(|e| e.flags_extended.is_some()) && index.version < 3 {
            index.version = 3;
        }
        write_index(&repo, &index)?;
    }
    super::add_repository::refuse(without_commit.as_deref(), false)
}

fn sparse_path_refusal(paths: &[String]) -> CliError {
    let mut msg = String::from(
        "The following paths and/or pathspecs matched paths that exist\n\
         outside of your sparse-checkout definition, so will not be\n\
         updated in the index:\n",
    );
    for p in paths {
        msg.push_str(p);
        msg.push('\n');
    }
    msg.push_str(
        "hint: If you intend to update such entries, try one of the following:\n\
         hint: * Use the --sparse option.\n\
         hint: * Disable or modify the sparsity rules.\n\
         hint: Disable this message with \"git config advice.updateSparsePath false\"",
    );
    CliError::Exit(1, msg)
}

/// On-disk extended flag of an intent-to-add entry (gitformat-index).
pub(crate) const INTENT_TO_ADD: u16 = 0x2000;

/// Refuse an empty pathspec as Git does. It is most often a variable that was
/// not set, and would otherwise mean the whole tree.
pub(crate) fn refuse_empty_pathspec(p: &str) -> CliResult<()> {
    if p.is_empty() {
        return Err(CliError::fatal(
            "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
        ));
    }
    Ok(())
}

/// Worktree-relative form of a cwd-relative pathspec (`.` at the top gives
/// `""`, the whole tree). An empty pathspec is refused.
pub(crate) fn pathspec_rel(work: &Path, p: &str) -> CliResult<String> {
    refuse_empty_pathspec(p)?;
    path_rel(work, p)
}

/// Worktree-relative form of a cwd-relative path that is not a pathspec.
/// Never dereferences a symlink leaf inside the worktree so `add`/`restore`/`status`
/// address the symlink entry (`120000`) rather than its target.
pub(crate) fn path_rel(work: &Path, p: &str) -> CliResult<String> {
    let cwd = cwd()?;
    let canon = |x: &Path| x.canonicalize().unwrap_or_else(|_| x.to_path_buf());
    let work_c = canon(work);
    let p_path = Path::new(p);
    let abs_c = if p_path.is_absolute() {
        let mut lex = PathBuf::new();
        for comp in p_path.components() {
            match comp {
                std::path::Component::ParentDir => {
                    lex.pop();
                }
                std::path::Component::CurDir => {}
                other => lex.push(other),
            }
        }
        if lex.strip_prefix(&work_c).is_ok() {
            lex
        } else {
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            let mut cur = lex.as_path();
            while let Some(name) = cur.file_name() {
                if fs::symlink_metadata(cur).is_ok_and(|m| !m.file_type().is_symlink()) {
                    break;
                }
                tail.push(name.to_os_string());
                match cur.parent() {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
            let mut out = canon(cur);
            for comp in tail.into_iter().rev() {
                out.push(comp);
            }
            out
        }
    } else {
        let mut out = canon(&cwd);
        for comp in p_path.components() {
            match comp {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other),
            }
        }
        out
    };
    let rel = abs_c.strip_prefix(&work_c).map_err(|_| {
        CliError::fatal(format!(
            "{p}: '{p}' is outside repository at '{}'",
            work_c.display()
        ))
    })?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

fn parallel_workers(n: usize) -> usize {
    if n < 32 {
        return 1;
    }
    thread::available_parallelism()
        .map(|p| p.get().clamp(2, 8))
        .unwrap_or(4)
        .min(n)
}

#[allow(clippy::too_many_arguments)]
fn stage_blob_entry(
    repo: &arks_repo::Repository,
    work: &Path,
    objects_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    rel: &str,
    existing_oid: Option<&arks_oid::Oid>,
    existing_mode: Option<u32>,
    trust_fm: bool,
    chmod_mode: Option<u32>,
    format: arks_store::ObjectFormat,
) -> CliResult<IndexEntry> {
    if is_forbidden_dotgit_path(rel) {
        return Err(CliError::fatal(format!("Invalid path '{rel}'")));
    }
    let abs = work.join(rel);
    let meta = fs::symlink_metadata(&abs)?;
    let is_link = meta.file_type().is_symlink();
    let (payload, mode) = if is_link {
        let bytes = crate::cmd::shared::read_link_git_bytes(&abs)?;
        (bytes, 0o120000u32)
    } else {
        let mut payload = fs::read(&abs)?;
        // FS6 closest: honor configured `filter.<name>.clean` when `.gitattributes` sets filter=.
        if let Some(filtered) = apply_clean_filter(work, rel, &payload)? {
            payload = filtered;
        }
        // Apply gitattributes(5) checkin EOL normalization (CRLF -> LF for text files),
        // honoring has_cr_in_index unless `--renormalize` cleared `existing_oid`.
        let norm = eol_cfg.normalize_checkin_eol_for_entry(repo, work, rel, existing_oid, &payload);
        // `core.safecrlf=true`: an irreversible conversion is refused.
        if let Some((mode, from, to)) =
            eol_cfg.safecrlf_violation(work, repo.common_dir(), rel, &payload, norm.as_ref())
        {
            if mode == crate::cmd::attr::SafeCrlf::Fail {
                return Err(CliError::fatal(format!(
                    "{from} would be replaced by {to} in {rel}"
                )));
            }
            eprintln!(
                "warning: in the working copy of '{rel}', {from} will be replaced by {to} the next time Git touches it"
            );
        }
        if let std::borrow::Cow::Owned(norm) = norm {
            payload = norm;
        }
        // `ident`: `$Id: <object name> $` is stored as `$Id$`.
        if payload.windows(4).any(|w| w == b"$Id:")
            && matches!(
                crate::cmd::attr::Attributes::load(work, repo.common_dir(), rel)
                    .for_path(rel)
                    .get("ident"),
                Some(crate::cmd::attr::AttrValue::Set)
            )
        {
            payload = crate::cmd::attr::collapse_ident_keywords(&payload);
        }
        (
            payload,
            effective_file_mode(&meta, existing_mode, trust_fm, chmod_mode),
        )
    };
    let size = if is_link {
        payload.len().min(u32::MAX as usize) as u32
    } else {
        meta.len().min(u32::MAX as u64) as u32
    };
    let obj = RawObject::new(ObjectKind::Blob, payload);
    let oid = write_loose(objects_dir, format, &obj)?;
    let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = file_times(&meta);
    #[cfg(unix)]
    let (dev, ino, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let (dev, ino, uid, gid) = (0, 0, 0, 0);
    Ok(IndexEntry {
        ctime_sec,
        ctime_nsec,
        mtime_sec,
        mtime_nsec,
        dev,
        ino,
        mode,
        uid,
        gid,
        size,
        oid,
        flags: (rel.len().min(0x0fff)) as u16,
        flags_extended: None,
        path: rel.to_owned(),
    })
}

/// Returns true when a repository-relative path contains a `.git` component
/// (including ASCII case-folding, trailing Windows dots/spaces, and Windows
/// 8.3 `git~1` aliases — CVE-2014-9390 / `git-fsck` `hasDotgit`).
pub(crate) fn is_forbidden_dotgit_path(rel: &str) -> bool {
    rel.split(['/', '\\']).any(|comp| {
        let trimmed = comp.trim_end_matches(['.', ' ']);
        trimmed.eq_ignore_ascii_case(".git") || trimmed.eq_ignore_ascii_case("git~1")
    })
}

#[cfg(test)]
mod tests {
    use super::is_forbidden_dotgit_path;

    #[test]
    fn dotgit_path_validator_blocks_git_dirs_and_allows_dotfiles() {
        for bad in [
            ".git",
            ".git/config",
            ".GIT/HEAD",
            "sub/.git/hooks/post-checkout",
            ".git./config",
            ".git /config",
            "git~1/config",
            "sub/GIT~1/index",
        ] {
            assert!(is_forbidden_dotgit_path(bad), "expected forbidden: {bad}");
        }
        for good in [
            ".gitignore",
            ".gitattributes",
            ".gitmodules",
            ".github/workflows/ci.yml",
            "src/git.rs",
            "docs/.gitkeep",
        ] {
            assert!(!is_forbidden_dotgit_path(good), "expected allowed: {good}");
        }
    }
}
