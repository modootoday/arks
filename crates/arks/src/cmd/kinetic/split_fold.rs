#![forbid(unsafe_code)]
//! `arks split` and `arks fold` — split a revision by paths or fold adjacent revisions
//! while preserving `ChangeUid` lineage in `K-Store` and restacking descendants.

use crate::cmd::ignore::Ignore;
use crate::cmd::kinetic::{
    build_revset_ctx, colocated, commit_subject, default_actor, default_signature,
    flatten_tree_local, load_snapshot_policy, load_view_and_dag, load_view_and_dag_readonly,
    materialize_commit_to_worktree, open_kinetic_and_sync, resolve_single_rev, set_workspace_head,
    tui, wants_help_flag,
};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_kinetic::{
    ChangeUid, ConflictExpr, KineticCommitSpec, KineticDag, KineticEnvelope, KineticStore,
    MutationCause, MutationEdge, RefState, RepoView, ResolverRegistry, SameChangePolicy,
    SecretGuardMode, Visibility, detect_secret, extract_change_id_trailer, list_remote_head_refs,
    merge_trees_algebraic, resolve_symbolic_ref_target, write_flat_tree,
};
use arks_object::{Commit, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_revset::evaluate;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

fn normalize_split_path(raw: &str) -> CliResult<String> {
    if raw.contains('\0') {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: NUL byte is not allowed"
        )));
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: absolute paths are not allowed"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => continue,
            ".." => {
                return Err(CliError::Msg(format!(
                    "invalid split path `{raw}`: parent directory traversal (`..`) is not allowed"
                )));
            }
            seg => parts.push(seg),
        }
    }
    if parts.is_empty() {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: path must not be empty"
        )));
    }
    Ok(parts.join("/"))
}

fn validate_split_target(rev_commit: &Commit, rev_env: &KineticEnvelope) -> CliResult<()> {
    if rev_env.conflict_ref.is_some() {
        return Err(CliError::Msg(
            "cannot split a revision with unresolved algebraic conflicts; run `arks conflict resolve` first"
                .into(),
        ));
    }
    if rev_commit.parents.len() > 1 {
        return Err(CliError::Msg(
            "cannot split a multi-parent merge commit; split individual parent revisions instead"
                .into(),
        ));
    }
    Ok(())
}

fn validate_fold_targets(
    from_oid: &Oid,
    from_c: &Commit,
    from_env: &KineticEnvelope,
    into_oid: &Oid,
    into_c: &Commit,
    into_env: &KineticEnvelope,
) -> CliResult<()> {
    if from_env.conflict_ref.is_some() || into_env.conflict_ref.is_some() {
        return Err(CliError::Msg(
            "cannot fold a revision with unresolved algebraic conflicts; run `arks conflict resolve` first"
                .into(),
        ));
    }
    if from_c.parents.len() > 1 {
        return Err(CliError::Msg(
            "cannot fold a multi-parent merge commit; fold individual parent revisions instead"
                .into(),
        ));
    }
    let is_adjacent = from_c.parents.len() == 1 && from_c.parents[0] == *into_oid;
    if into_c.parents.len() > 1 && (!is_adjacent || into_c.parents.contains(from_oid)) {
        return Err(CliError::Msg(
            "cannot non-adjacently fold into a multi-parent merge commit without dropping merge parents; fold an adjacent child or rebase first"
                .into(),
        ));
    }
    Ok(())
}

fn check_no_file_dir_collision(flat: &BTreeMap<String, (TreeMode, Oid)>) -> CliResult<()> {
    for path in flat.keys() {
        let mut cursor = path.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if flat.contains_key(parent) {
                return Err(CliError::Msg(format!(
                    "split would create a file/directory path collision between `{parent}` and `{path}`; include both paths together in the same split half"
                )));
            }
            cursor = parent;
        }
    }
    Ok(())
}

fn is_binary_blob(bytes: &[u8]) -> bool {
    let probe_len = bytes.len().min(8192);
    bytes[..probe_len].contains(&0)
}

fn compute_blob_diff_summary(
    old_bytes: Option<&[u8]>,
    new_bytes: Option<&[u8]>,
) -> (usize, usize, Vec<String>) {
    if old_bytes.is_some_and(is_binary_blob) || new_bytes.is_some_and(is_binary_blob) {
        return (0, 0, vec!["(binary file changed)".to_string()]);
    }
    let old_text = old_bytes
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let new_text = new_bytes
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let mut preview = Vec::new();
    if prefix > 0
        && let Some(ctx_line) = old_lines.get(prefix - 1)
    {
        preview.push(format!(" {ctx_line}"));
    }

    let (added, deleted) = if old_mid.len().saturating_mul(new_mid.len()) <= 40_000 {
        let rows = old_mid.len() + 1;
        let cols = new_mid.len() + 1;
        let mut dp = vec![0u32; rows * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let mut i = 0usize;
        let mut j = 0usize;
        let mut add_cnt = 0usize;
        let mut del_cnt = 0usize;
        while i < old_mid.len() || j < new_mid.len() {
            if i < old_mid.len() && j < new_mid.len() && old_mid[i] == new_mid[j] {
                if preview.len() < 10 {
                    preview.push(format!(" {}", old_mid[i]));
                }
                i += 1;
                j += 1;
            } else if j < new_mid.len()
                && (i == old_mid.len() || dp[i * cols + (j + 1)] >= dp[(i + 1) * cols + j])
            {
                add_cnt += 1;
                if preview.len() < 10 {
                    preview.push(format!("+{}", new_mid[j]));
                }
                j += 1;
            } else {
                del_cnt += 1;
                if preview.len() < 10 {
                    preview.push(format!("-{}", old_mid[i]));
                }
                i += 1;
            }
        }
        (add_cnt, del_cnt)
    } else {
        for line in old_mid.iter().take(4) {
            preview.push(format!("-{line}"));
        }
        for line in new_mid.iter().take(4) {
            preview.push(format!("+{line}"));
        }
        (new_mid.len(), old_mid.len())
    };

    if suffix > 0
        && preview.len() < 10
        && let Some(ctx_line) = old_lines.get(old_lines.len() - suffix)
    {
        preview.push(format!(" {ctx_line}"));
    }
    (added, deleted, preview)
}

fn build_split_candidates(
    repo: &Repository,
    parent_flat: &BTreeMap<String, (TreeMode, Oid)>,
    full_flat: &BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<Vec<tui::SplitCandidate>> {
    let mut all_paths: BTreeSet<&String> = BTreeSet::new();
    all_paths.extend(parent_flat.keys());
    all_paths.extend(full_flat.keys());

    let mut candidates = Vec::new();
    for path in all_paths {
        let old_entry = parent_flat.get(path).copied();
        let new_entry = full_flat.get(path).copied();
        if old_entry == new_entry {
            continue;
        }
        let status = match (old_entry, new_entry) {
            (None, Some(_)) => tui::SplitStatus::Added,
            (Some(_), None) => tui::SplitStatus::Deleted,
            (Some(_), Some(_)) => tui::SplitStatus::Modified,
            (None, None) => continue,
        };
        let is_gitlink = old_entry.is_some_and(|(m, _)| m == TreeMode::Gitlink)
            || new_entry.is_some_and(|(m, _)| m == TreeMode::Gitlink);
        let (lines_added, lines_deleted, diff_preview) = if is_gitlink {
            (0, 0, vec!["(submodule gitlink)".to_string()])
        } else {
            let old_bytes = match old_entry {
                Some((_, oid)) => Some(repo.get_object(&oid)?.payload),
                None => None,
            };
            let new_bytes = match new_entry {
                Some((_, oid)) => Some(repo.get_object(&oid)?.payload),
                None => None,
            };
            compute_blob_diff_summary(old_bytes.as_deref(), new_bytes.as_deref())
        };
        candidates.push(tui::SplitCandidate {
            path: path.clone(),
            status,
            lines_added,
            lines_deleted,
            diff_preview,
        });
    }
    Ok(candidates)
}

fn count_changed_files_for_commit(
    repo: &Repository,
    oid_kind: OidKind,
    commit: &Commit,
) -> CliResult<usize> {
    let parent_flat = match commit.parents.first() {
        Some(p) => {
            let pc = Commit::decode(&repo.get_object(p)?.payload)?;
            flatten_tree_local(repo, oid_kind, pc.tree)?
        }
        None => BTreeMap::new(),
    };
    let cur_flat = flatten_tree_local(repo, oid_kind, commit.tree)?;
    let mut all_paths: BTreeSet<&String> = BTreeSet::new();
    all_paths.extend(parent_flat.keys());
    all_paths.extend(cur_flat.keys());
    let changed = all_paths
        .into_iter()
        .filter(|p| parent_flat.get(*p) != cur_flat.get(*p))
        .count();
    Ok(changed)
}

fn synthesize_change_uid_readonly(
    repo: &Repository,
    kstore: Option<&KineticStore>,
    oid: &Oid,
    commit: &Commit,
) -> CliResult<ChangeUid> {
    if let Some(ks) = kstore {
        let env = ks
            .get_or_synth_envelope(repo, oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        return Ok(env.change_uid);
    }
    if let Some(note) = arks_kinetic::notes_history::read_commit_history_note(repo, oid)
        && let Ok(uid) = ChangeUid::parse_base32(&note.change_uid)
    {
        return Ok(uid);
    }
    Ok(extract_change_id_trailer(&commit.message)
        .unwrap_or_else(|| ChangeUid::synthetic_for_commit(oid)))
}

#[allow(clippy::too_many_arguments)]
fn build_fold_candidates(
    repo: &Repository,
    kstore: Option<&KineticStore>,
    dag: &KineticDag,
    view: &RepoView,
    oid_kind: OidKind,
    wc_oid: Option<Oid>,
    mutable_oids: &[Oid],
    mutable_set: &BTreeSet<String>,
) -> CliResult<Vec<tui::FoldCandidate>> {
    let mut bookmarks_by_oid: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rname, state) in &view.refs {
        if let Some(short) = rname.strip_prefix("refs/heads/") {
            for t in state.targets() {
                bookmarks_by_oid
                    .entry(t.to_string())
                    .or_default()
                    .push(short.to_string());
            }
        }
    }

    let mut stack_rank: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut walk = wc_oid;
    let mut rank = 0usize;
    while let Some(cur_oid) = walk {
        let hex = cur_oid.to_hex();
        if !mutable_set.contains(&hex) || stack_rank.contains_key(&hex) {
            break;
        }
        stack_rank.insert(hex, rank);
        rank += 1;
        walk = repo
            .get_object(&cur_oid)
            .ok()
            .and_then(|raw| Commit::decode(&raw.payload).ok())
            .and_then(|c| c.parents.first().copied());
    }

    let mut items: Vec<(usize, u32, tui::FoldCandidate)> = Vec::with_capacity(mutable_oids.len());
    for &oid in mutable_oids {
        let hex = oid.to_hex();
        let raw = repo.get_object(&oid)?;
        let commit = Commit::decode(&raw.payload)?;
        let uid = synthesize_change_uid_readonly(repo, kstore, &oid, &commit)?.to_base32();
        let parent_oid = commit.parents.first().map(Oid::to_hex);
        let parent_is_mutable = parent_oid
            .as_deref()
            .is_some_and(|p| mutable_set.contains(p));
        let file_count = count_changed_files_for_commit(repo, oid_kind, &commit)?;
        let is_wc = wc_oid == Some(oid);
        let generation = dag.node(&hex).map(|n| n.generation).unwrap_or(0);
        let s_rank = stack_rank.get(&hex).copied().unwrap_or(usize::MAX);
        let bookmarks = bookmarks_by_oid.remove(&hex).unwrap_or_default();
        items.push((
            s_rank,
            generation,
            tui::FoldCandidate {
                oid_short: hex[..8.min(hex.len())].to_string(),
                oid: hex,
                change_uid: format!("k-{}", &uid[..8.min(uid.len())]),
                summary: commit_subject(&commit.message),
                file_count,
                parent_oid,
                parent_is_mutable,
                is_working_copy: is_wc,
                bookmarks,
            },
        ));
    }

    items.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.oid.cmp(&b.2.oid))
    });
    Ok(items.into_iter().map(|(_, _, c)| c).collect())
}

enum RoBlobEntry {
    Tree(TreeMode, Oid),
    Dirty(TreeMode, Vec<u8>),
}

#[allow(clippy::too_many_arguments)]
fn walk_worktree_readonly(
    repo: &Repository,
    dir: &Path,
    prefix: &str,
    commit_flat: &BTreeMap<String, (TreeMode, Oid)>,
    policy: &arks_kinetic::SnapshotPolicy,
    ignore: &mut Ignore,
    out: &mut BTreeMap<String, RoBlobEntry>,
    dirty: &mut bool,
) {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return,
    };
    let mut names: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        names.push((fname, entry.path()));
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, full) in names {
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let Ok(meta) = fs::symlink_metadata(&full) else {
            continue;
        };
        let ftype = meta.file_type();
        if ftype.is_dir() {
            if let Some(&(TreeMode::Gitlink, oid)) = commit_flat.get(&rel) {
                if let Some(head) = arks_kinetic::resolve_submodule_head(&full, repo.oid_kind())
                    && head != oid
                {
                    out.insert(rel, RoBlobEntry::Tree(TreeMode::Gitlink, head));
                    *dirty = true;
                } else {
                    out.insert(rel, RoBlobEntry::Tree(TreeMode::Gitlink, oid));
                }
                continue;
            }
            if full.join(".git").exists() {
                continue;
            }
            let dir_prefix = format!("{rel}/");
            let has_tracked = commit_flat.keys().any(|k| k.starts_with(&dir_prefix));
            if !has_tracked && ignore.is_ignored(&rel, true) {
                continue;
            }
            walk_worktree_readonly(repo, &full, &rel, commit_flat, policy, ignore, out, dirty);
            continue;
        }

        let prev_entry = commit_flat.get(&rel).copied();
        if prev_entry.is_none() && ignore.is_ignored(&rel, false) {
            continue;
        }

        let (mode, bytes) = if ftype.is_symlink() && policy.respect_symlinks {
            let Ok(target) = fs::read_link(&full) else {
                continue;
            };
            #[cfg(unix)]
            let raw_bytes = {
                use std::os::unix::ffi::OsStrExt;
                target.as_os_str().as_bytes().to_vec()
            };
            #[cfg(not(unix))]
            let raw_bytes = target.to_string_lossy().as_bytes().to_vec();
            (TreeMode::Symlink, raw_bytes)
        } else if ftype.is_file() || ftype.is_symlink() {
            if prev_entry.is_none()
                && !policy.explicitly_tracked.contains(&rel)
                && meta.len() > policy.max_file_bytes
            {
                continue;
            }
            let Ok(mut raw_bytes) = fs::read(&full) else {
                continue;
            };
            if prev_entry.is_none()
                && policy.secret_guard == SecretGuardMode::Block
                && detect_secret(&rel, &raw_bytes).is_some()
            {
                continue;
            }
            if policy.autocrlf && !is_binary_blob(&raw_bytes) && raw_bytes.contains(&b'\r') {
                let prev_had_crlf = prev_entry
                    .and_then(|(_, oid)| repo.get_object(&oid).ok())
                    .is_some_and(|obj| obj.payload.windows(2).any(|w| w == b"\r\n"));
                if !prev_had_crlf {
                    let mut lf = Vec::with_capacity(raw_bytes.len());
                    let mut idx = 0usize;
                    while idx < raw_bytes.len() {
                        if raw_bytes[idx] == b'\r' && raw_bytes.get(idx + 1) == Some(&b'\n') {
                            idx += 1;
                            continue;
                        }
                        lf.push(raw_bytes[idx]);
                        idx += 1;
                    }
                    raw_bytes = lf;
                }
            }
            let file_mode = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if policy.respect_filemode {
                        if (meta.permissions().mode() & 0o111) != 0 {
                            TreeMode::Executable
                        } else {
                            TreeMode::File
                        }
                    } else {
                        prev_entry
                            .map(|(m, _)| m)
                            .filter(|&m| m == TreeMode::Executable || m == TreeMode::File)
                            .unwrap_or(TreeMode::File)
                    }
                }
                #[cfg(not(unix))]
                {
                    prev_entry
                        .map(|(m, _)| m)
                        .filter(|&m| m == TreeMode::Executable || m == TreeMode::File)
                        .unwrap_or(TreeMode::File)
                }
            };
            (file_mode, raw_bytes)
        } else {
            continue;
        };

        let matched_prev = prev_entry.and_then(|(prev_mode, prev_oid)| {
            if prev_mode != mode {
                return None;
            }
            let digest = arks_hash::hash_object(repo.object_format(), "blob", &bytes).ok()?;
            (digest.as_bytes() == prev_oid.as_bytes()).then_some((prev_mode, prev_oid))
        });
        if let Some((pm, poid)) = matched_prev {
            out.insert(rel, RoBlobEntry::Tree(pm, poid));
        } else {
            out.insert(rel, RoBlobEntry::Dirty(mode, bytes));
            *dirty = true;
        }
    }
}

fn scan_worktree_readonly(
    repo: &Repository,
    commit_flat: &BTreeMap<String, (TreeMode, Oid)>,
    wt: &Path,
) -> (BTreeMap<String, RoBlobEntry>, bool) {
    let policy = load_snapshot_policy(repo);
    let mut ignore = Ignore::new(wt);
    let mut out: BTreeMap<String, RoBlobEntry> = BTreeMap::new();
    let mut dirty = false;
    walk_worktree_readonly(
        repo,
        wt,
        "",
        commit_flat,
        &policy,
        &mut ignore,
        &mut out,
        &mut dirty,
    );

    // Preserve out-of-cone sparse-checkout entries and tracked gitlinks without false deletions.
    if let Ok(index) = read_index(repo) {
        for entry in &index.entries {
            if entry.flags_extended.is_some_and(|f| (f & 0x4000) != 0)
                && !out.contains_key(&entry.path)
                && let Some(&(mode, oid)) = commit_flat.get(&entry.path)
            {
                out.insert(entry.path.clone(), RoBlobEntry::Tree(mode, oid));
            }
        }
    }
    for (path, &(mode, oid)) in commit_flat {
        if mode == TreeMode::Gitlink && !out.contains_key(path) {
            out.insert(path.clone(), RoBlobEntry::Tree(mode, oid));
        }
    }
    if commit_flat.keys().any(|k| !out.contains_key(k)) {
        dirty = true;
    }
    (out, dirty)
}

fn build_split_candidates_from_ro(
    repo: &Repository,
    base_flat: &BTreeMap<String, (TreeMode, Oid)>,
    target_flat: &BTreeMap<String, RoBlobEntry>,
) -> CliResult<Vec<tui::SplitCandidate>> {
    let mut all_paths: BTreeSet<&String> = BTreeSet::new();
    all_paths.extend(base_flat.keys());
    all_paths.extend(target_flat.keys());

    let mut candidates = Vec::new();
    for path in all_paths {
        let old_entry = base_flat.get(path).copied();
        let new_entry = target_flat.get(path);
        match (old_entry, new_entry) {
            (Some((om, oo)), Some(RoBlobEntry::Tree(nm, no))) if om == *nm && oo == *no => {
                continue;
            }
            (Some((om, oo)), Some(RoBlobEntry::Dirty(nm, bytes)))
                if om == *nm
                    && arks_hash::hash_object(repo.object_format(), "blob", bytes)
                        .is_ok_and(|d| d.as_bytes() == oo.as_bytes()) =>
            {
                continue;
            }
            _ => {}
        }
        let status = match (old_entry, new_entry) {
            (None, Some(_)) => tui::SplitStatus::Added,
            (Some(_), None) => tui::SplitStatus::Deleted,
            (Some(_), Some(_)) => tui::SplitStatus::Modified,
            (None, None) => continue,
        };
        let is_gitlink = old_entry.is_some_and(|(m, _)| m == TreeMode::Gitlink)
            || matches!(
                new_entry,
                Some(RoBlobEntry::Tree(TreeMode::Gitlink, _))
                    | Some(RoBlobEntry::Dirty(TreeMode::Gitlink, _))
            );
        let (lines_added, lines_deleted, diff_preview) = if is_gitlink {
            (0, 0, vec!["(submodule gitlink)".to_string()])
        } else {
            let old_bytes = match old_entry {
                Some((_, oid)) => Some(repo.get_object(&oid)?.payload),
                None => None,
            };
            let new_bytes = match new_entry {
                Some(RoBlobEntry::Tree(_, oid)) => Some(repo.get_object(oid)?.payload),
                Some(RoBlobEntry::Dirty(_, bytes)) => Some(bytes.clone()),
                None => None,
            };
            compute_blob_diff_summary(old_bytes.as_deref(), new_bytes.as_deref())
        };
        candidates.push(tui::SplitCandidate {
            path: path.clone(),
            status,
            lines_added,
            lines_deleted,
            diff_preview,
        });
    }
    Ok(candidates)
}

/// Strictly read-only pre-TUI candidate builder for `arks split -i`.
/// Never enables Kinetic, snapshots `@`, saves DAGs, or commits K-Journal ops.
fn gather_split_candidates_readonly(target_expr: &str) -> CliResult<Vec<tui::SplitCandidate>> {
    let ro_repo = open_repo()?;
    let oid_kind = ro_repo.oid_kind();
    let ro_kstore_opt = KineticStore::open_readonly(ro_repo.common_dir())
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let (rev_commit, rev_env, is_wc_target, is_explicit_draft) = if let Some(ref ro_kstore) =
        ro_kstore_opt
    {
        let (_, ro_view, ro_dag) = load_view_and_dag_readonly(&ro_repo, ro_kstore)?;
        let live_head_ref = colocated::current_symbolic_head(&ro_repo);
        let live_head_oid = ro_repo.head_oid().ok();
        let live_head_hex = live_head_oid.map(|o| o.to_hex());
        let head_drifted = ro_view.head_ref != live_head_ref || ro_view.head_oid != live_head_hex;
        let ro_wc_oid = if head_drifted {
            live_head_oid
        } else {
            colocated::current_wc_oid_for_repo(&ro_repo, &ro_view)
        };
        let rev_oid = if target_expr == "@" && head_drifted {
            live_head_oid.ok_or_else(|| CliError::Msg("cannot split: unborn HEAD".into()))?
        } else {
            resolve_single_rev(target_expr, &ro_repo, ro_kstore, &ro_dag, &ro_view)?
        };
        let rev_commit = Commit::decode(&ro_repo.get_object(&rev_oid)?.payload)?;
        let rev_env = ro_kstore
            .get_or_synth_envelope(&ro_repo, &rev_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let is_wc = target_expr == "@" || ro_wc_oid == Some(rev_oid);
        let is_draft =
            !head_drifted && ro_kstore.is_explicit_draft(&rev_oid) && ro_wc_oid == Some(rev_oid);
        (rev_commit, rev_env, is_wc, is_draft)
    } else {
        let rev_oid = if target_expr == "@" || target_expr == "HEAD" {
            ro_repo
                .head_oid()
                .map_err(|_| CliError::Msg("cannot split: unborn HEAD".into()))?
        } else if target_expr == "@-" {
            resolve_rev(&ro_repo, "HEAD^")?
        } else {
            resolve_rev(&ro_repo, target_expr)?
        };
        let rev_commit = Commit::decode(&ro_repo.get_object(&rev_oid)?.payload)?;
        let uid = synthesize_change_uid_readonly(&ro_repo, None, &rev_oid, &rev_commit)?;
        let rev_env = KineticEnvelope::new_draft(&rev_oid, uid);
        let is_wc = target_expr == "@" || ro_repo.head_oid().ok() == Some(rev_oid);
        (rev_commit, rev_env, is_wc, false)
    };

    validate_split_target(&rev_commit, &rev_env)?;

    let parent_flat = match rev_commit.parents.first() {
        Some(p) => {
            let pc = Commit::decode(&ro_repo.get_object(p)?.payload)?;
            flatten_tree_local(&ro_repo, oid_kind, pc.tree)?
        }
        None => BTreeMap::new(),
    };
    let commit_flat = flatten_tree_local(&ro_repo, oid_kind, rev_commit.tree)?;

    if is_wc_target
        && let Ok(wt) = work_tree(&ro_repo)
        && wt.is_dir()
    {
        let (wt_entries, wt_dirty) = scan_worktree_readonly(&ro_repo, &commit_flat, &wt);
        if wt_dirty {
            let base_flat = if is_explicit_draft {
                &parent_flat
            } else {
                &commit_flat
            };
            return build_split_candidates_from_ro(&ro_repo, base_flat, &wt_entries);
        }
    }

    build_split_candidates(&ro_repo, &parent_flat, &commit_flat)
}

fn detect_classic_trunk_oid(repo: &Repository, view: &RepoView) -> Option<Oid> {
    for remote_head in list_remote_head_refs(repo) {
        if let Some(sym_target) = resolve_symbolic_ref_target(repo, &remote_head)
            && let Ok(oid) = repo.refs().resolve(&sym_target)
        {
            return Some(oid);
        }
        if let Ok(oid) = repo.refs().resolve(&remote_head) {
            return Some(oid);
        }
    }
    for candidate in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if let Some(state) = view.refs.get(candidate)
            && let Some(oid) = state.targets().first().and_then(|h| Oid::from_hex(h).ok())
        {
            return Some(oid);
        }
        if let Ok(oid) = repo.refs().resolve(candidate) {
            return Some(oid);
        }
    }
    None
}

/// Strictly read-only pre-TUI candidate builder for `arks fold -i`.
/// Never enables Kinetic, snapshots `@`, saves DAGs, or commits K-Journal ops.
fn gather_fold_candidates_readonly() -> CliResult<(Vec<tui::FoldCandidate>, Option<Oid>, bool)> {
    let ro_repo = open_repo()?;
    let oid_kind = ro_repo.oid_kind();
    let ro_kstore_opt = KineticStore::open_readonly(ro_repo.common_dir())
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if let Some(ro_kstore) = ro_kstore_opt {
        let (_, ro_view, ro_dag) = load_view_and_dag_readonly(&ro_repo, &ro_kstore)?;
        let wc_oid = colocated::current_wc_oid_for_repo(&ro_repo, &ro_view);
        let is_draft = wc_oid.is_some_and(|w| ro_kstore.is_explicit_draft(&w));
        let mutable_oids = {
            let ctx = build_revset_ctx(&ro_repo, &ro_kstore, &ro_dag, &ro_view);
            evaluate("mutable()", &ctx).unwrap_or_default()
        };
        let mutable_set: BTreeSet<String> = mutable_oids.iter().map(Oid::to_hex).collect();
        let candidates = build_fold_candidates(
            &ro_repo,
            Some(&ro_kstore),
            &ro_dag,
            &ro_view,
            oid_kind,
            wc_oid,
            &mutable_oids,
            &mutable_set,
        )?;
        return Ok((candidates, wc_oid, is_draft));
    }

    // Classic repository (Kinetic disabled): synthesize read-only view and DAG in RAM.
    let mut ro_view = RepoView {
        head_ref: colocated::current_symbolic_head(&ro_repo),
        head_oid: ro_repo.head_oid().ok().map(|o| o.to_hex()),
        ..RepoView::default()
    };
    let mut tip_set: BTreeMap<String, Oid> = BTreeMap::new();
    if let Ok(h) = ro_repo.head_oid() {
        tip_set.insert(h.to_hex(), h);
    }
    if let Ok(all_refs) = ro_repo.refs().list_refs("refs/") {
        for (name, oid) in all_refs {
            if name.starts_with("refs/heads/") || name.starts_with("refs/remotes/") {
                ro_view.refs.insert(name, RefState::Resolved(oid.to_hex()));
                tip_set.insert(oid.to_hex(), oid);
            }
        }
    }
    let tips: Vec<Oid> = tip_set.into_values().collect();
    let ro_dag =
        KineticDag::build_from_repo(&ro_repo, &tips).map_err(|e| CliError::Msg(e.to_string()))?;
    let mut immutable_set: BTreeSet<String> = BTreeSet::new();
    if let Some(trunk_oid) = detect_classic_trunk_oid(&ro_repo, &ro_view) {
        let mut queue = VecDeque::from([trunk_oid.to_hex()]);
        while let Some(hex) = queue.pop_front() {
            if !immutable_set.insert(hex.clone()) {
                continue;
            }
            if let Some(node) = ro_dag.node(&hex) {
                for &p_idx in &node.parents {
                    if let Some(p_node) = ro_dag.nodes.get(p_idx as usize)
                        && !immutable_set.contains(&p_node.oid)
                    {
                        queue.push_back(p_node.oid.clone());
                    }
                }
            }
        }
    }
    let mut mutable_oids: Vec<Oid> = Vec::new();
    let mut mutable_set: BTreeSet<String> = BTreeSet::new();
    for node in &ro_dag.nodes {
        if !immutable_set.contains(&node.oid)
            && let Ok(oid) = Oid::from_hex(&node.oid)
        {
            mutable_oids.push(oid);
            mutable_set.insert(node.oid.clone());
        }
    }
    let wc_oid = ro_repo.head_oid().ok();
    let candidates = build_fold_candidates(
        &ro_repo,
        None,
        &ro_dag,
        &ro_view,
        oid_kind,
        wc_oid,
        &mutable_oids,
        &mutable_set,
    )?;
    Ok((candidates, wc_oid, false))
}

pub fn cmd_split(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks split [-r <rev>] [-i|--interactive] [--paths <p1,p2> | <path>...] [-m <msg1>] [--second <msg2>] [--json]\n\n\
             Split a revision by path into two stacked revisions preserving ChangeUid lineage (also `arks kinetic split`)."
        );
        return Ok(());
    }

    let mut target_expr = String::from("@");
    let mut first_paths: Vec<String> = Vec::new();
    let mut msg1: Option<String> = None;
    let mut msg2: Option<String> = None;
    let mut interactive = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" | "--rev" if i + 1 < args.len() => {
                target_expr = args[i + 1].clone();
                i += 2;
            }
            "-i" | "--interactive" => {
                interactive = true;
                i += 1;
            }
            "--paths" if i + 1 < args.len() => {
                for p in args[i + 1].split(',') {
                    let t = p.trim();
                    if !t.is_empty() {
                        first_paths.push(t.to_string());
                    }
                }
                i += 2;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg1 = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--second" if i + 1 < args.len() => {
                msg2 = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                first_paths.extend(args[i + 1..].iter().cloned());
                break;
            }
            s if !s.starts_with('-') => {
                first_paths.push(s.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks split`"
                )));
            }
        }
    }

    if first_paths.is_empty() && !interactive {
        return Err(CliError::Usage(
            "usage: arks split [-r <rev>] [-i|--interactive] [--paths <p1,p2> | <path>...] [-m <msg1>] [--second <msg2>] [--json]"
                .into(),
        ));
    }

    let use_interactive = interactive && first_paths.is_empty();
    if use_interactive {
        tui::ensure_interactive_available(tui::TuiFlow::Split, json_out)?;
    }

    colocated::preflight_mutation("split")?;

    if use_interactive {
        let candidates = gather_split_candidates_readonly(&target_expr)?;
        if candidates.is_empty() {
            return Err(CliError::Msg(
                "target revision has no file changes to split".into(),
            ));
        }
        if candidates.len() < 2 {
            return Err(CliError::Msg(
                "interactive `arks split -i` requires at least 2 changed files to split".into(),
            ));
        }
        let Some(chosen) = tui::run_split_tui(&candidates, json_out)? else {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "cancelled": true
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!("split cancelled");
            }
            return Ok(());
        };
        first_paths = chosen;
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch_at_wc = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(&repo, &w));
    let rev_oid = resolve_single_rev(&target_expr, &repo, &kstore, &dag, &view)?;
    let rev_commit = Commit::decode(&repo.get_object(&rev_oid)?.payload)?;
    let rev_env = kstore
        .get_or_synth_envelope(&repo, &rev_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    validate_split_target(&rev_commit, &rev_env)?;

    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let fmt = repo.object_format();

    let parent_flat = match rev_commit.parents.first() {
        Some(p) => {
            let pc = Commit::decode(&repo.get_object(p)?.payload)?;
            flatten_tree_local(&repo, oid_kind, pc.tree)?
        }
        None => BTreeMap::new(),
    };
    let full_flat = flatten_tree_local(&repo, oid_kind, rev_commit.tree)?;

    let mut normalized_paths: Vec<String> = Vec::with_capacity(first_paths.len());
    for raw in &first_paths {
        normalized_paths.push(normalize_split_path(raw)?);
    }

    let matched_any = normalized_paths
        .iter()
        .any(|norm| parent_flat.get(norm) != full_flat.get(norm));
    if !matched_any {
        return Err(CliError::Msg(format!(
            "split path(s) [{}] matched zero changed files in revision {}",
            normalized_paths.join(", "),
            &rev_oid.to_hex()[..8]
        )));
    }

    let mut first_flat = parent_flat;
    // Apply only selected normalized paths into the first split commit.
    for norm in &normalized_paths {
        if let Some(&entry) = full_flat.get(norm) {
            first_flat.insert(norm.clone(), entry);
        } else {
            first_flat.remove(norm);
        }
    }

    check_no_file_dir_collision(&first_flat)?;

    let first_tree =
        write_flat_tree(&mut repo, fmt, &first_flat).map_err(|e| CliError::Msg(e.to_string()))?;
    let actor = default_actor();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);

    let mut preds1 = rev_env.predecessors.clone();
    preds1.push(MutationEdge {
        old_commit_oid: rev_oid.to_hex(),
        cause: MutationCause::Split,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    let rev_had_gpgsig = rev_commit.gpgsig.is_some();
    let (c1_oid, c1_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: first_tree,
            parents: rev_commit.parents,
            author: rev_commit.author.clone(),
            committer: sig.clone(),
            message: msg1.unwrap_or_else(|| format!("split(1): {}", rev_commit.message)),
            change_uid: rev_env.change_uid,
            predecessors: preds1,
            conflict_manifest: None,
            provenance: rev_env.provenance.clone(),
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&rev_oid, rev_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c1_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &c1_oid);

    let uid2 = ChangeUid::generate();
    let (c2_oid, c2_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: rev_commit.tree,
            parents: vec![c1_oid],
            author: rev_commit.author,
            committer: sig,
            message: msg2.unwrap_or_else(|| format!("split(2): {}", rev_commit.message)),
            change_uid: uid2,
            predecessors: vec![MutationEdge {
                old_commit_oid: rev_oid.to_hex(),
                cause: MutationCause::Split,
                timestamp_ms: arks_kinetic::atomic::now_ms(),
                actor: actor.clone(),
            }],
            conflict_manifest: None,
            provenance: rev_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        None,
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c2_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &c2_oid);

    let u1 = c1_env.change_uid.to_base32();
    let u2 = c2_env.change_uid.to_base32();
    view.record_change_commit(&u1, &c1_oid.to_hex(), Some(&rev_oid.to_hex()));
    view.record_change_commit(&u2, &c2_oid.to_hex(), None);

    // Restack all mutable descendants onto c2_oid (safe across branching stacks).
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    let resolvers = ResolverRegistry::default();
    let (rewrites, new_wc, _) = crate::cmd::kinetic::restack_mutable_descendants(
        &mut repo,
        &kstore,
        &mut view,
        &dag,
        &mutable_set,
        rev_oid,
        c2_oid,
        &actor,
        &resolvers,
        emit_trailer,
        wc_oid,
    )?;

    if let Some(nwc) = new_wc {
        let wc_env = kstore
            .get_or_synth_envelope(&repo, &nwc)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        set_workspace_head(&mut view, &ws_id, &nwc, Some(wc_env.change_uid.to_base32()));
        if Some(nwc) != wc_oid {
            let _index = super::user_staging::hold_index(&repo)?;
            materialize_commit_to_worktree(&repo, &nwc, wc_oid.as_ref())?;
            colocated::sync_colocated_head_and_index(
                &mut repo,
                &nwc,
                head_branch_at_wc.as_deref(),
            )?;
            colocated::record_colocated_head_in_view(&repo, &mut view);
        }
    }

    crate::cmd::kinetic::apply_bookmarks_after_rewrites_in_view(
        &mut repo, &kstore, &mut view, &rewrites,
    )?;

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
            vec!["arks".into(), "split".into()],
            format!(
                "split into k-{} and k-{}",
                &u1[..8.min(u1.len())],
                &u2[..8.min(u2.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "first_commit_oid": c1_oid.to_hex(),
                "first_change_uid": u1,
                "second_commit_oid": c2_oid.to_hex(),
                "second_change_uid": u2
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Split into k-{} ({}) -> k-{} ({})",
            &u1[..8.min(u1.len())],
            &c1_oid.to_hex()[..8],
            &u2[..8.min(u2.len())],
            &c2_oid.to_hex()[..8]
        );
    }
    Ok(())
}

pub fn cmd_fold(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks fold [-i|--interactive] [--from <rev>] [--into <rev>] [-m <msg>] [--json]\n\n\
             Fold revisions (default `@` into `@-`) preserving ChangeUid lineage and restacking descendants (also `arks kinetic fold`)."
        );
        return Ok(());
    }

    let mut from_expr = String::from("@");
    let mut into_expr = String::from("@-");
    let mut msg_override: Option<String> = None;
    let mut interactive = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-i" | "--interactive" => {
                interactive = true;
                i += 1;
            }
            "--from" if i + 1 < args.len() => {
                from_expr = args[i + 1].clone();
                i += 2;
            }
            "--into" if i + 1 < args.len() => {
                into_expr = args[i + 1].clone();
                i += 2;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg_override = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks fold`"
                )));
            }
        }
    }

    if interactive {
        tui::ensure_interactive_available(tui::TuiFlow::Fold, json_out)?;
    }

    colocated::preflight_mutation("fold")?;

    let mut pre_tui_wc_draft: Option<String> = None;
    if interactive {
        let (candidates, ro_wc_oid, wc_is_draft) = gather_fold_candidates_readonly()?;
        let Some((chosen_from, chosen_into)) = tui::run_fold_tui(&candidates, json_out)? else {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "cancelled": true
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!("fold cancelled");
            }
            return Ok(());
        };
        if wc_is_draft {
            pre_tui_wc_draft = ro_wc_oid.map(|o| o.to_hex());
        }
        from_expr = chosen_from;
        into_expr = chosen_into;
    }

    let (mut repo, kstore, snap_report) = open_kinetic_and_sync(true)?;
    if let (Some(old_wc_hex), Some(rep)) = (pre_tui_wc_draft.as_deref(), snap_report.as_ref())
        && rep.changed
        && rep.commit_oid != old_wc_hex
    {
        if from_expr == old_wc_hex {
            from_expr = rep.commit_oid.clone();
        }
        if into_expr == old_wc_hex {
            into_expr = rep.commit_oid.clone();
        }
    }

    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch_at_wc = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(&repo, &w));

    let mutable_oids = {
        let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
        evaluate("mutable()", &ctx).unwrap_or_default()
    };
    let mutable_set: BTreeSet<String> = mutable_oids.iter().map(Oid::to_hex).collect();

    let from_oid = resolve_single_rev(&from_expr, &repo, &kstore, &dag, &view)?;
    let into_oid = resolve_single_rev(&into_expr, &repo, &kstore, &dag, &view)?;

    if from_oid == into_oid {
        return Err(CliError::Msg("cannot fold a revision into itself".into()));
    }

    if !mutable_set.contains(&from_oid.to_hex()) {
        return Err(CliError::Msg(format!(
            "cannot fold immutable revision `{}`",
            &from_oid.to_hex()[..8]
        )));
    }
    if !mutable_set.contains(&into_oid.to_hex()) {
        return Err(CliError::Msg(format!(
            "cannot fold into immutable revision `{}`",
            &into_oid.to_hex()[..8]
        )));
    }

    let from_c = Commit::decode(&repo.get_object(&from_oid)?.payload)?;
    let into_c = Commit::decode(&repo.get_object(&into_oid)?.payload)?;
    let into_env = kstore
        .get_or_synth_envelope(&repo, &into_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let from_env = kstore
        .get_or_synth_envelope(&repo, &from_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    validate_fold_targets(&from_oid, &from_c, &from_env, &into_oid, &into_c, &into_env)?;

    let actor = default_actor();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let resolvers = ResolverRegistry::default();

    let is_adjacent = from_c.parents.len() == 1 && from_c.parents[0] == into_oid;
    let from_is_desc_of_into = dag.is_ancestor(&into_oid.to_hex(), &from_oid.to_hex());

    let (folded_tree, folded_conflict) = if is_adjacent {
        (from_c.tree, None)
    } else {
        let Some(&from_parent) = from_c.parents.first() else {
            return Err(CliError::Msg(
                "cannot fold root commit into a non-adjacent revision".into(),
            ));
        };
        let from_parent_expr = kstore
            .commit_tree_expr(&repo, &from_parent)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let from_expr_tree = kstore
            .commit_tree_expr(&repo, &from_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let into_expr_tree = kstore
            .commit_tree_expr(&repo, &into_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let merged_expr = ConflictExpr::merge(&from_parent_expr, &into_expr_tree, &from_expr_tree);
        let fmt = repo.object_format();
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            fmt,
            &merged_expr,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
        (outcome.git_tree_oid, outcome.conflict_manifest)
    };

    let combined_msg = msg_override
        .unwrap_or_else(|| format!("{}\n\n{}\n", into_c.message.trim(), from_c.message.trim()));

    let mut preds = into_env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: into_oid.to_hex(),
        cause: MutationCause::Fold,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    preds.push(MutationEdge {
        old_commit_oid: from_oid.to_hex(),
        cause: MutationCause::Fold,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });

    let into_had_gpgsig = into_c.gpgsig.is_some();
    let (folded_oid, folded_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: folded_tree,
            parents: into_c.parents,
            author: into_c.author,
            committer: sig,
            message: combined_msg,
            change_uid: into_env.change_uid,
            predecessors: preds,
            conflict_manifest: folded_conflict,
            provenance: into_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&into_oid, into_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &folded_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &folded_oid);

    let folded_uid = folded_env.change_uid.to_base32();
    view.record_change_commit(&folded_uid, &folded_oid.to_hex(), Some(&into_oid.to_hex()));
    let fuid = from_env.change_uid.to_base32();
    if let Some(list) = view.change_index.get_mut(&fuid) {
        list.retain(|o| o != &from_oid.to_hex());
    }
    view.visible_heads.remove(&from_oid.to_hex());

    // Collect ALL mutable descendants of `into_oid` and `from_oid` in topological order
    // so intermediate commits and branches are preserved and restacked cleanly.
    let mut desc_hexes: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(into_oid.to_hex());
    queue.push_back(from_oid.to_hex());
    while let Some(cur) = queue.pop_front() {
        for child in dag.children_of(&cur) {
            if mutable_set.contains(&child) && desc_hexes.insert(child.clone()) {
                queue.push_back(child);
            }
        }
    }
    desc_hexes.remove(&into_oid.to_hex());
    if is_adjacent {
        desc_hexes.remove(&from_oid.to_hex());
    }

    let mut ordered_descs: Vec<String> = desc_hexes.into_iter().collect();
    ordered_descs.sort_by_key(|h| (dag.node(h).map(|n| n.generation).unwrap_or(0), h.clone()));

    let mut rewritten_map: std::collections::HashMap<Oid, Oid> = std::collections::HashMap::new();
    rewritten_map.insert(into_oid, folded_oid);
    if is_adjacent {
        rewritten_map.insert(from_oid, folded_oid);
    }
    let mut restacked_count = 0usize;

    for desc_hex in ordered_descs {
        let Ok(desc_oid) = Oid::from_hex(&desc_hex) else {
            continue;
        };
        if desc_oid == from_oid {
            // Non-adjacent fold: `from_oid`'s delta is already inside `folded_oid`,
            // so collapse `from_oid` to its (possibly restacked) first parent.
            if let Some(&fp) = from_c.parents.first() {
                let replacement = rewritten_map.get(&fp).copied().unwrap_or(fp);
                rewritten_map.insert(from_oid, replacement);
            } else {
                rewritten_map.insert(from_oid, folded_oid);
            }
            continue;
        }
        let desc_commit = Commit::decode(&repo.get_object(&desc_oid)?.payload)?;
        let Some(&old_parent) = desc_commit
            .parents
            .iter()
            .find(|p| rewritten_map.contains_key(p))
        else {
            continue;
        };
        let Some(&new_parent) = rewritten_map.get(&old_parent) else {
            continue;
        };
        if new_parent == old_parent {
            continue;
        }
        let (rebased, renv, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &desc_oid,
                &old_parent,
                &new_parent,
                &actor,
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                emit_trailer,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(&mut repo, &rebased)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &rebased);
        view.record_change_commit(
            &renv.change_uid.to_base32(),
            &rebased.to_hex(),
            Some(&desc_oid.to_hex()),
        );
        rewritten_map.insert(desc_oid, rebased);
        restacked_count += 1;
    }

    if !rewritten_map.contains_key(&from_oid) {
        let replacement = from_c
            .parents
            .first()
            .and_then(|fp| rewritten_map.get(fp).copied().or(Some(*fp)))
            .unwrap_or(folded_oid);
        rewritten_map.insert(from_oid, replacement);
    }

    let new_wc = match wc_oid {
        Some(w) if w == from_oid => {
            if from_is_desc_of_into {
                rewritten_map.get(&from_oid).copied().unwrap_or(folded_oid)
            } else {
                folded_oid
            }
        }
        Some(w) => rewritten_map.get(&w).copied().unwrap_or(w),
        None => folded_oid,
    };

    let rewrites: Vec<(Oid, Oid)> = rewritten_map.into_iter().collect();
    let _index = super::user_staging::hold_index(&repo)?;
    materialize_commit_to_worktree(&repo, &new_wc, wc_oid.as_ref())?;
    colocated::sync_colocated_head_and_index(&mut repo, &new_wc, head_branch_at_wc.as_deref())?;
    colocated::record_colocated_head_in_view(&repo, &mut view);

    let new_wc_env = kstore
        .get_or_synth_envelope(&repo, &new_wc)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    set_workspace_head(
        &mut view,
        &ws_id,
        &new_wc,
        Some(new_wc_env.change_uid.to_base32()),
    );

    crate::cmd::kinetic::apply_bookmarks_after_rewrites_in_view(
        &mut repo, &kstore, &mut view, &rewrites,
    )?;

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
            vec!["arks".into(), "fold".into()],
            format!(
                "fold into k-{} (restacked {restacked_count})",
                &folded_uid[..8.min(folded_uid.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": folded_oid.to_hex(),
                "change_uid": folded_uid,
                "from_oid": from_oid.to_hex(),
                "into_oid": into_oid.to_hex(),
                "working_copy_oid": new_wc.to_hex(),
                "restacked_descendants": restacked_count
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Folded into k-{} ({}); restacked {} descendant(s)",
            &folded_uid[..8.min(folded_uid.len())],
            &folded_oid.to_hex()[..8],
            restacked_count
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::Signature;

    fn test_oid(n: u64) -> Oid {
        Oid::from_hex(&format!("{n:040x}")).unwrap()
    }

    fn test_commit(parents: Vec<Oid>) -> Commit {
        let sig = Signature {
            name: "Dev".to_string(),
            email: "dev@example.com".to_string(),
            timestamp: 1_700_000_000,
            timezone: "+0000".to_string(),
        };
        Commit {
            tree: test_oid(999),
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "test commit\n".to_string(),
        }
    }

    fn test_envelope(oid: &Oid, conflict_ref: Option<&str>) -> KineticEnvelope {
        let mut env = KineticEnvelope::new_draft(oid, ChangeUid::generate());
        env.conflict_ref = conflict_ref.map(ToOwned::to_owned);
        env
    }

    #[test]
    fn normalize_split_path_strips_prefixes_slashes_and_rejects_traversal() {
        assert_eq!(normalize_split_path("./a/b.txt").unwrap(), "a/b.txt");
        assert_eq!(
            normalize_split_path("././dir///sub//file.rs/").unwrap(),
            "dir/sub/file.rs"
        );
        assert_eq!(
            normalize_split_path(r"dir\sub\file.rs").unwrap(),
            "dir/sub/file.rs"
        );
        assert_eq!(normalize_split_path(r".\a\\.\\b.txt").unwrap(), "a/b.txt");
        assert_eq!(
            normalize_split_path("file..v2.txt").unwrap(),
            "file..v2.txt"
        );
        assert_eq!(normalize_split_path(".hidden").unwrap(), ".hidden");

        for invalid in [
            "",
            ".",
            "./",
            "./.",
            "///",
            "..",
            "../secret.txt",
            "a/../b.txt",
            "a/..",
            "/abs/path.txt",
            r"\abs\path.txt",
            "bad\0name.txt",
        ] {
            assert!(
                normalize_split_path(invalid).is_err(),
                "expected `{invalid:?}` to be rejected"
            );
        }
    }

    #[test]
    fn check_no_file_dir_collision_rejects_nested_file_under_file() {
        let mut clean = BTreeMap::new();
        clean.insert("dir/a.txt".to_string(), (TreeMode::File, test_oid(1)));
        clean.insert("dir/b.txt".to_string(), (TreeMode::File, test_oid(2)));
        clean.insert("root.txt".to_string(), (TreeMode::File, test_oid(3)));
        assert!(check_no_file_dir_collision(&clean).is_ok());

        let mut colliding = BTreeMap::new();
        colliding.insert("foo".to_string(), (TreeMode::File, test_oid(1)));
        colliding.insert("foo/bar/baz.txt".to_string(), (TreeMode::File, test_oid(2)));
        let err = check_no_file_dir_collision(&colliding)
            .unwrap_err()
            .to_string();
        assert!(err.contains("file/directory path collision"));
    }

    #[test]
    fn validate_split_target_fails_closed_on_conflicts_and_merge_commits() {
        let rev_oid = test_oid(10);
        let p1 = test_oid(1);
        let p2 = test_oid(2);

        let clean_root = test_commit(vec![]);
        let clean_linear = test_commit(vec![p1]);
        let clean_env = test_envelope(&rev_oid, None);
        assert!(validate_split_target(&clean_root, &clean_env).is_ok());
        assert!(validate_split_target(&clean_linear, &clean_env).is_ok());

        let conflicted_env = test_envelope(&rev_oid, Some("deadbeef"));
        let conflict_err = validate_split_target(&clean_linear, &conflicted_env)
            .unwrap_err()
            .to_string();
        assert!(conflict_err.contains("unresolved algebraic conflicts"));
        assert!(conflict_err.contains("arks conflict resolve"));

        let merge_commit = test_commit(vec![p1, p2]);
        let merge_err = validate_split_target(&merge_commit, &clean_env)
            .unwrap_err()
            .to_string();
        assert!(merge_err.contains("multi-parent merge commit"));
    }

    #[test]
    fn validate_fold_targets_fails_closed_on_conflicts_and_merge_commits() {
        let p1 = test_oid(1);
        let p2 = test_oid(2);
        let into_oid = test_oid(10);
        let from_oid = test_oid(20);
        let other_oid = test_oid(30);

        let into_linear = test_commit(vec![p1]);
        let from_adjacent = test_commit(vec![into_oid]);
        let into_clean_env = test_envelope(&into_oid, None);
        let from_clean_env = test_envelope(&from_oid, None);

        // Normal adjacent fold succeeds.
        assert!(
            validate_fold_targets(
                &from_oid,
                &from_adjacent,
                &from_clean_env,
                &into_oid,
                &into_linear,
                &into_clean_env,
            )
            .is_ok()
        );

        // Adjacent fold of a single-parent child onto a merge target preserves all merge parents.
        let into_merge = test_commit(vec![p1, p2]);
        assert!(
            validate_fold_targets(
                &from_oid,
                &from_adjacent,
                &from_clean_env,
                &into_oid,
                &into_merge,
                &into_clean_env,
            )
            .is_ok()
        );

        // Conflicted source fails closed.
        let from_conflicted_env = test_envelope(&from_oid, Some("conflict_src"));
        let err_src_conflict = validate_fold_targets(
            &from_oid,
            &from_adjacent,
            &from_conflicted_env,
            &into_oid,
            &into_linear,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_src_conflict.contains("unresolved algebraic conflicts"));
        assert!(err_src_conflict.contains("arks conflict resolve"));

        // Conflicted target fails closed.
        let into_conflicted_env = test_envelope(&into_oid, Some("conflict_dst"));
        let err_dst_conflict = validate_fold_targets(
            &from_oid,
            &from_adjacent,
            &from_clean_env,
            &into_oid,
            &into_linear,
            &into_conflicted_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_dst_conflict.contains("unresolved algebraic conflicts"));

        // Multi-parent merge source fails closed.
        let from_merge = test_commit(vec![into_oid, p2]);
        let err_from_merge = validate_fold_targets(
            &from_oid,
            &from_merge,
            &from_clean_env,
            &into_oid,
            &into_linear,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_from_merge.contains("multi-parent merge commit"));

        // Non-adjacent fold into a multi-parent merge target fails closed.
        let from_non_adjacent = test_commit(vec![other_oid]);
        let err_into_merge = validate_fold_targets(
            &from_oid,
            &from_non_adjacent,
            &from_clean_env,
            &into_oid,
            &into_merge,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_into_merge.contains("multi-parent merge commit"));
    }
}
