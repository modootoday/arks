//! Two-way tree switch for `checkout` / `switch` / fast-forward `merge`.
//!
//! Git semantics (git-checkout §DESCRIPTION, git-read-tree §Two Tree Merge): moving
//! from the HEAD tree `H` to a target tree `T` keeps local index / working-tree changes
//! for every path that `H` and `T` agree on, updates paths that change between them,
//! and refuses (changing nothing) when a changed path has local modifications or an
//! untracked file would be overwritten.
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §O.

use crate::cmd::shared::{file_mode, file_times, index_stat_matches};
use crate::error::{CliError, CliResult};
use crate::util::{read_index, write_index};
use arks_index::{Index, IndexEntry, sort_entries};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TreeFile {
    pub oid: Oid,
    pub mode: u32,
}

/// Flatten a commit's tree into `path → (oid, mode)` (gitlinks included as mode 160000).
pub(crate) fn commit_files(
    repo: &Repository,
    commit: &Oid,
) -> CliResult<HashMap<String, TreeFile>> {
    let obj = repo.get_object(commit)?;
    let tree = match obj.kind {
        ObjectKind::Commit => Commit::decode(&obj.payload)?.tree,
        ObjectKind::Tree => *commit,
        _ => {
            return Err(CliError::Msg(format!(
                "{} is not a commit",
                commit.to_hex()
            )));
        }
    };
    let mut out = HashMap::new();
    walk(repo, &tree, "", &mut out)?;
    Ok(out)
}

fn walk(
    repo: &Repository,
    tree: &Oid,
    prefix: &str,
    out: &mut HashMap<String, TreeFile>,
) -> CliResult<()> {
    let obj = repo.get_object(tree)?;
    let kind = match repo.object_format() {
        arks_store::ObjectFormat::Sha256 => OidKind::Sha256,
        _ => OidKind::Sha1,
    };
    for e in Tree::decode(&obj.payload, kind)?.entries {
        let path = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}/{}", e.name)
        };
        if e.mode == TreeMode::Tree {
            walk(repo, &e.oid, &path, out)?;
        } else {
            out.insert(
                path,
                TreeFile {
                    oid: e.oid,
                    mode: e.mode.as_str().parse::<u32>().ok().map_or(0o100644, octal),
                },
            );
        }
    }
    Ok(())
}

fn octal(decimal_digits: u32) -> u32 {
    u32::from_str_radix(&decimal_digits.to_string(), 8).unwrap_or(0o100644)
}

fn tree_oid_of(repo: &Repository, oid: &Oid) -> CliResult<Oid> {
    let obj = repo.store().get_shared(oid)?;
    match obj.kind {
        ObjectKind::Commit => crate::cmd::shared::commit_tree_fast(repo, oid),
        ObjectKind::Tree => Ok(*oid),
        _ => Err(CliError::Msg(format!("{} is not a commit", oid.to_hex()))),
    }
}

/// Switch the index and working tree from `from` (HEAD, `None` = unborn) to `to`.
/// Returns the carried local changes as `X\tpath` lines (git prints them on stdout).
pub(crate) fn two_way_switch(
    repo: &Repository,
    work: &Path,
    from: Option<&Oid>,
    to: &Oid,
) -> CliResult<Vec<String>> {
    let from_tree = match from {
        Some(o) => Some(tree_oid_of(repo, o)?),
        None => None,
    };
    let to_tree = tree_oid_of(repo, to)?;
    let mut index = read_index(repo)?;
    if index.entries.iter().any(|e| e.stage() != 0) {
        return Err(CliError::Msg(
            "you need to resolve your current index first".into(),
        ));
    }
    let format = repo.object_format();
    let common_dir = repo.common_dir().to_path_buf();
    let eol_cfg = crate::cmd::attr::EolConfig::load(&common_dir);
    let has_intent = index.entries.iter().any(|e| {
        e.flags_extended
            .is_some_and(|f| f & crate::cmd::core::INTENT_TO_ADD != 0)
    });
    let index_matched_from = !has_intent
        && from_tree.is_some()
        && index.cache_tree(repo.oid_kind()).is_some_and(|ct| {
            ct.is_valid() && ct.oid == from_tree && ct.entry_count as usize == index.entries.len()
        });

    // Subtree-pruning diff between H and T: skips every unchanged directory in O(changed).
    let pairs = crate::cmd::diffcore::tree_pairs(
        repo,
        from_tree.as_ref(),
        Some(&to_tree),
        true,
        false,
        &[],
    )?;

    let mut conflicts = Vec::new();
    let mut untracked = Vec::new();
    let mut updates: Vec<(String, Option<TreeFile>)> = Vec::with_capacity(pairs.len());
    let mut index_matches_to = index_matched_from;

    for pair in &pairs {
        let p = pair.path();
        let hv = pair
            .old
            .as_ref()
            .and_then(|s| s.oid.map(|oid| TreeFile { oid, mode: s.mode }));
        let tv = pair
            .new
            .as_ref()
            .and_then(|s| s.oid.map(|oid| TreeFile { oid, mode: s.mode }));
        if hv == tv {
            continue;
        }
        let iv = index
            .entries
            .binary_search_by(|e| e.path.as_bytes().cmp(p.as_bytes()))
            .ok()
            .map(|i| &index.entries[i]);
        let index_matches = |want: Option<TreeFile>| match (iv, want) {
            (None, None) => true,
            (Some(e), Some(f)) => e.oid == f.oid,
            _ => false,
        };
        if !index_matches(hv) {
            if index_matches(tv) && worktree_clean(work, &common_dir, &eol_cfg, p, iv, format)? {
                continue; // index already holds the target content
            }
            index_matches_to = false;
            conflicts.push(p.to_owned());
            continue;
        }
        if iv.is_some() {
            if !worktree_clean(work, &common_dir, &eol_cfg, p, iv, format)? {
                index_matches_to = false;
                conflicts.push(p.to_owned());
                continue;
            }
        } else if tv.is_some() && work.join(p).exists() {
            let same = fs::read(work.join(p)).ok().and_then(|b| {
                let norm = eol_cfg.normalize_checkin(work, &common_dir, p, &b);
                RawObject::new(ObjectKind::Blob, norm.into_owned())
                    .oid(format)
                    .ok()
            }) == tv.map(|f| f.oid);
            if !same {
                untracked.push(p.to_owned());
                continue;
            }
        }
        updates.push((p.to_owned(), tv));
    }

    if !conflicts.is_empty() || !untracked.is_empty() {
        let mut msg = String::new();
        if !conflicts.is_empty() {
            msg.push_str(
                "Your local changes to the following files would be overwritten by checkout:\n",
            );
            for c in &conflicts {
                msg.push_str(&format!("\t{c}\n"));
            }
            msg.push_str("Please commit your changes or stash them before you switch branches.\n");
        }
        if !untracked.is_empty() {
            msg.push_str(
                "The following untracked working tree files would be overwritten by checkout:\n",
            );
            for c in &untracked {
                msg.push_str(&format!("\t{c}\n"));
            }
            msg.push_str("Please move or remove them before you switch branches.\n");
        }
        msg.push_str("Aborting");
        return Err(CliError::Msg(msg));
    }

    let mut removals: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut inserts: Vec<IndexEntry> = Vec::new();
    let mut replaced_existing = false;
    for (p, tv) in updates {
        let abs = work.join(&p);
        match tv {
            None => {
                let _ = fs::remove_file(&abs);
                removals.insert(p);
                remove_empty_parents(work, &abs);
            }
            Some(f) => {
                if let Some(parent) = abs.parent() {
                    if !parent.is_dir() {
                        fs::create_dir_all(parent)?;
                    }
                }
                let blob = repo.store().get_shared(&f.oid)?;
                if abs.is_dir() {
                    return Err(CliError::Msg(format!("{p}: directory in the way")));
                }
                let _ = fs::remove_file(&abs);
                if f.mode == 0o120000 {
                    #[cfg(unix)]
                    {
                        let target = String::from_utf8_lossy(&blob.payload).to_string();
                        std::os::unix::fs::symlink(target, &abs)?;
                    }
                    #[cfg(not(unix))]
                    fs::write(&abs, &blob.payload)?;
                } else {
                    let out = eol_cfg.normalize_checkout(work, &common_dir, &p, &blob.payload);
                    fs::write(&abs, out.as_ref())?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perm = if f.mode == 0o100755 { 0o755 } else { 0o644 };
                        fs::set_permissions(&abs, fs::Permissions::from_mode(perm))?;
                    }
                }
                let meta = fs::symlink_metadata(&abs)?;
                let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = file_times(&meta);
                #[cfg(unix)]
                let (dev, ino, uid, gid) = {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
                };
                #[cfg(not(unix))]
                let (dev, ino, uid, gid) = (0, 0, 0, 0);
                let new_entry = IndexEntry {
                    ctime_sec,
                    ctime_nsec,
                    mtime_sec,
                    mtime_nsec,
                    dev,
                    ino,
                    mode: if f.mode == 0o120000 {
                        f.mode
                    } else {
                        file_mode(&meta)
                    },
                    uid,
                    gid,
                    size: if f.mode == 0o120000 {
                        blob.payload.len().min(u32::MAX as usize) as u32
                    } else {
                        meta.len().min(u32::MAX as u64) as u32
                    },
                    oid: f.oid,
                    flags: (p.len().min(0x0fff)) as u16,
                    flags_extended: None,
                    path: p.clone(),
                };
                if let Ok(pos) = index
                    .entries
                    .binary_search_by(|e| e.path.as_bytes().cmp(p.as_bytes()))
                {
                    index.entries[pos] = new_entry;
                    replaced_existing = true;
                } else {
                    inserts.push(new_entry);
                }
            }
        }
    }
    let _ = replaced_existing;
    if !removals.is_empty() {
        index.entries.retain(|e| !removals.contains(&e.path));
    }
    if !inserts.is_empty() {
        index.entries.extend(inserts);
        sort_entries(&mut index.entries);
    }

    let cwd_is_work = crate::util::cwd().ok().as_deref() == Some(work);
    let (carried, write_cache_tree) = if index_matches_to {
        // Index entries are guaranteed to equal `to_tree`. When `-q` is active,
        // carried-change summary lines are suppressed (matches stock git checkout -q).
        let carried = if crate::util::quiet() {
            Vec::new()
        } else {
            carried_worktree_only(
                work,
                &common_dir,
                &eol_cfg,
                cwd_is_work,
                &index.entries,
                format,
            )?
        };
        let ct = crate::write_tree::build_cache_tree_from_tree(repo, &to_tree, String::new())?;
        (carried, Some(ct))
    } else {
        let t = commit_files(repo, to)?;
        let (carried, has_staged_diff) = carried_changes_full(
            work,
            &common_dir,
            &eol_cfg,
            cwd_is_work,
            &t,
            &index.entries,
            format,
        )?;
        let ct = if !has_staged_diff && !has_intent {
            Some(crate::write_tree::build_cache_tree_from_tree(
                repo,
                &to_tree,
                String::new(),
            )?)
        } else {
            None
        };
        (carried, ct)
    };

    let out_index = Index {
        version: index.version,
        entries: index.entries,
        extensions: Vec::new(),
    };
    if let Some(ct) = write_cache_tree {
        crate::util::write_index_with_cache_tree(repo, &out_index, &ct)?;
    } else {
        write_index(repo, &out_index)?;
    }
    Ok(carried)
}

/// Working-tree file matches the index entry (stat shortcut, else content hash).
fn worktree_clean(
    work: &Path,
    common_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    p: &str,
    entry: Option<&IndexEntry>,
    format: arks_store::ObjectFormat,
) -> CliResult<bool> {
    worktree_clean_at(work, common_dir, eol_cfg, false, p, entry, format)
}

fn worktree_clean_at(
    work: &Path,
    common_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    cwd_is_work: bool,
    p: &str,
    entry: Option<&IndexEntry>,
    format: arks_store::ObjectFormat,
) -> CliResult<bool> {
    let Some(e) = entry else {
        return Ok(if cwd_is_work {
            !Path::new(p).exists()
        } else {
            !work.join(p).exists()
        });
    };
    let meta = if cwd_is_work {
        fs::symlink_metadata(Path::new(p))
    } else {
        fs::symlink_metadata(work.join(p))
    };
    let Ok(meta) = meta else {
        return Ok(false);
    };
    if index_stat_matches(e, &meta) {
        return Ok(true);
    }
    let abs = if cwd_is_work {
        std::path::PathBuf::from(p)
    } else {
        work.join(p)
    };
    let bytes = if meta.file_type().is_symlink() {
        fs::read_link(&abs)?
            .to_string_lossy()
            .into_owned()
            .into_bytes()
    } else {
        let raw = fs::read(&abs)?;
        eol_cfg
            .normalize_checkin(work, common_dir, p, &raw)
            .into_owned()
    };
    Ok(RawObject::new(ObjectKind::Blob, bytes).oid(format)? == e.oid)
}

/// Fast parallel check of carried working-tree modifications when index == target tree.
fn carried_worktree_only(
    work: &Path,
    common_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    cwd_is_work: bool,
    entries: &[IndexEntry],
    format: arks_store::ObjectFormat,
) -> CliResult<Vec<String>> {
    if entries.len() < 256 {
        let mut out = Vec::new();
        for e in entries {
            if !worktree_clean_at(
                work,
                common_dir,
                eol_cfg,
                cwd_is_work,
                &e.path,
                Some(e),
                format,
            )? {
                out.push(format!("M\t{}", e.path));
            }
        }
        return Ok(out);
    }
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, 4);
    let chunk_len = entries.len().div_ceil(workers);
    let mut results: Vec<CliResult<Vec<String>>> = Vec::with_capacity(workers);
    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in entries.chunks(chunk_len) {
            handles.push(s.spawn(move || -> CliResult<Vec<String>> {
                let mut local = Vec::new();
                for e in chunk {
                    if !worktree_clean_at(
                        work,
                        common_dir,
                        eol_cfg,
                        cwd_is_work,
                        &e.path,
                        Some(e),
                        format,
                    )? {
                        local.push(format!("M\t{}", e.path));
                    }
                }
                Ok(local)
            }));
        }
        for h in handles {
            results.push(h.join().expect("checkout carried worker"));
        }
    });
    let mut out = Vec::new();
    for r in results {
        out.extend(r?);
    }
    Ok(out)
}

fn carried_changes_full(
    work: &Path,
    common_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    cwd_is_work: bool,
    t: &HashMap<String, TreeFile>,
    entries: &[IndexEntry],
    format: arks_store::ObjectFormat,
) -> CliResult<(Vec<String>, bool)> {
    let idx: HashMap<&str, &IndexEntry> = entries.iter().map(|e| (e.path.as_str(), e)).collect();
    let mut keys: BTreeSet<&str> = t.keys().map(String::as_str).collect();
    keys.extend(idx.keys().copied());
    let mut out = Vec::new();
    let mut has_staged_diff = false;
    let mut check_wt: Vec<(&str, &IndexEntry)> = Vec::new();
    for k in keys {
        match (t.get(k), idx.get(k)) {
            (Some(_), None) => {
                has_staged_diff = true;
                out.push(format!("D\t{k}"));
            }
            (None, Some(_)) => {
                has_staged_diff = true;
                out.push(format!("A\t{k}"));
            }
            (Some(f), Some(e)) => {
                if f.oid != e.oid {
                    has_staged_diff = true;
                    out.push(format!("M\t{k}"));
                } else {
                    check_wt.push((k, *e));
                }
            }
            (None, None) => {}
        }
    }
    if check_wt.len() >= 256 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        let chunk_len = check_wt.len().div_ceil(workers);
        let mut results: Vec<CliResult<Vec<String>>> = Vec::with_capacity(workers);
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(workers);
            for chunk in check_wt.chunks(chunk_len) {
                handles.push(s.spawn(move || -> CliResult<Vec<String>> {
                    let mut local = Vec::new();
                    for &(k, e) in chunk {
                        if !worktree_clean_at(
                            work,
                            common_dir,
                            eol_cfg,
                            cwd_is_work,
                            k,
                            Some(e),
                            format,
                        )? {
                            local.push(format!("M\t{k}"));
                        }
                    }
                    Ok(local)
                }));
            }
            for h in handles {
                results.push(h.join().expect("checkout carried worker"));
            }
        });
        for r in results {
            out.extend(r?);
        }
        out.sort_by(|a, b| a[2..].cmp(&b[2..]));
    } else {
        for (k, e) in check_wt {
            if !worktree_clean_at(work, common_dir, eol_cfg, cwd_is_work, k, Some(e), format)? {
                out.push(format!("M\t{k}"));
            }
        }
        if has_staged_diff {
            out.sort_by(|a, b| a[2..].cmp(&b[2..]));
        }
    }
    Ok((out, has_staged_diff))
}

fn remove_empty_parents(work: &Path, file: &Path) {
    let mut cur = file.parent();
    while let Some(dir) = cur {
        if dir == work || fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}
