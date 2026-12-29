//! Kinetic First-Class Bookmarks (`arks bookmark`):
//! `ChangeUid`-tracked branch pointers with bidirectional `refs/heads/<name>`
//! synchronization, `RefState::Conflicted` external divergence preservation,
//! remote tracking config (`branch.<name>.remote` / `branch.<name>.merge`),
//! and `K-Journal` reversibility.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.1–§3.2.

use crate::envelope::ChangeUid;
use crate::error::KineticError;
use crate::journal::{BookmarkTrackView, RefState, RepoView};
use crate::store::KineticStore;
use arks_config::ConfigLock;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_refs::{RefTarget, is_valid_refname};
use arks_repo::{Repository, ancestor_set};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const HEADS_PREFIX: &str = "refs/heads/";

/// Remote tracking configuration for a bookmark (`branch.<name>.remote` / `merge`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BookmarkTrackSpec {
    pub remote: String,
    pub merge: String,
}

impl From<&BookmarkTrackView> for BookmarkTrackSpec {
    fn from(v: &BookmarkTrackView) -> Self {
        Self {
            remote: v.remote.clone(),
            merge: v.merge.clone(),
        }
    }
}

/// Inspectable state of a first-class Kinetic bookmark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkInfo {
    pub name: String,
    pub refname: String,
    pub state: RefState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicted_targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracking: Option<BookmarkTrackSpec>,
    #[serde(default)]
    pub diverged_from_git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_ref_oid: Option<String>,
}

/// Summary returned by [`reconcile_bookmarks_with_refs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkReconcileReport {
    pub updated: Vec<String>,
    pub deleted: Vec<String>,
    pub conflicted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// Summary returned by [`advance_bookmarks_for_change_rewrite`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookmarkRewriteReport {
    pub advanced: Vec<String>,
    pub conflicted: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// Validate a short bookmark name against strict Git refname rules (`git-check-ref-format`).
///
/// Rejects empty names, `"HEAD"`, `"@"`, leading `'-'`, `"refs/..."` prefixes, `..`,
/// control characters, whitespace, leading/trailing `/`, `.lock` components, `@{`, `\`,
/// and Git revision meta-characters (`~`, `^`, `:`, `?`, `*`, `[`).
pub fn validate_bookmark_name(name: &str) -> Result<String, KineticError> {
    if name.is_empty()
        || name == "HEAD"
        || name == "@"
        || name.starts_with('-')
        || name == "refs"
        || name.starts_with("refs/")
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid bookmark name `{name}`"
        )));
    }
    if name.contains("..")
        || name.contains('\\')
        || name.contains("@{")
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid bookmark name `{name}`"
        )));
    }
    for ch in name.chars() {
        if ch.is_control()
            || ch.is_whitespace()
            || matches!(ch, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        {
            return Err(KineticError::InvalidFormat(format!(
                "invalid character in bookmark name `{name}`"
            )));
        }
    }
    for comp in name.split('/') {
        if comp.is_empty()
            || comp.starts_with('.')
            || comp.ends_with('.')
            || comp.ends_with(".lock")
        {
            return Err(KineticError::InvalidFormat(format!(
                "invalid path component `{comp}` in bookmark name `{name}`"
            )));
        }
    }
    let full = format!("{HEADS_PREFIX}{name}");
    if !is_valid_refname(&full) {
        return Err(KineticError::InvalidFormat(format!(
            "invalid Git branch refname `{full}`"
        )));
    }
    Ok(name.to_string())
}

/// Normalize an optional `refs/heads/` prefix and validate the resulting short bookmark name.
pub fn normalize_bookmark_name(input: &str) -> Result<String, KineticError> {
    let short = input.strip_prefix(HEADS_PREFIX).unwrap_or(input);
    validate_bookmark_name(short)
}

/// Return the canonical Git branch refname `refs/heads/<name>` after strict validation.
pub fn bookmark_refname(name: &str) -> Result<String, KineticError> {
    let valid = validate_bookmark_name(name)?;
    Ok(format!("{HEADS_PREFIX}{valid}"))
}

fn validate_remote_name(remote: &str) -> Result<String, KineticError> {
    if remote.is_empty()
        || remote == "."
        || remote == ".."
        || remote.contains('/')
        || remote.contains('\\')
        || remote.contains("..")
        || remote.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(KineticError::InvalidFormat(format!(
            "invalid remote name `{remote}`"
        )));
    }
    Ok(remote.to_string())
}

fn resolve_commit_oid(repo: &Repository, oid: &Oid) -> Result<Oid, KineticError> {
    let mut cur = *oid;
    for _ in 0..16 {
        let raw = repo.get_object(&cur)?;
        match raw.kind {
            ObjectKind::Commit => return Ok(cur),
            ObjectKind::Tag => {
                let text = std::str::from_utf8(&raw.payload).map_err(|_| {
                    KineticError::InvalidFormat(format!("non-UTF8 tag `{}`", cur.to_hex()))
                })?;
                let target_hex = text
                    .lines()
                    .take_while(|line| !line.is_empty())
                    .find_map(|line| line.strip_prefix("object ").map(str::trim))
                    .ok_or_else(|| {
                        KineticError::InvalidFormat(format!(
                            "tag `{}` missing object header",
                            cur.to_hex()
                        ))
                    })?;
                cur = Oid::from_hex(target_hex)?;
            }
            other => {
                return Err(KineticError::InvalidOp(format!(
                    "target `{}` is {:?}, expected commit",
                    cur.to_hex(),
                    other
                )));
            }
        }
    }
    Err(KineticError::InvalidOp(format!(
        "tag dereference depth exceeded for `{}`",
        oid.to_hex()
    )))
}

fn is_commit_reachable_ancestor(
    repo: &Repository,
    ancestor_hex: &str,
    tip_oid: &Oid,
) -> Result<bool, KineticError> {
    let Ok(anc_oid) = Oid::from_hex(ancestor_hex) else {
        return Ok(false);
    };
    if anc_oid == *tip_oid {
        return Ok(true);
    }
    let ancs = ancestor_set(repo, *tip_oid)?;
    Ok(ancs.contains(&anc_oid))
}

fn gc_unused_visible_heads(view: &mut RepoView, candidates: impl IntoIterator<Item = String>) {
    let mut referenced: BTreeSet<String> = BTreeSet::new();
    for state in view.refs.values() {
        for t in state.targets() {
            referenced.insert(t.to_string());
        }
    }
    for ws in view.workspaces.values() {
        referenced.insert(ws.commit_oid.clone());
    }
    if let Some(ref h) = view.head_oid {
        referenced.insert(h.clone());
    }
    for old in candidates {
        if !referenced.contains(&old) {
            view.visible_heads.remove(&old);
        }
    }
}

fn build_bookmark_info(
    name: &str,
    refname: &str,
    state: RefState,
    change_uid: Option<String>,
    tracking: Option<BookmarkTrackSpec>,
    git_ref_oid: Option<String>,
) -> BookmarkInfo {
    let (target_oid, conflicted_targets, diverged_from_git) = match &state {
        RefState::Resolved(oid_hex) => {
            let diverged = git_ref_oid.as_deref() != Some(oid_hex.as_str());
            (Some(oid_hex.clone()), Vec::new(), diverged)
        }
        RefState::Conflicted(targets) => (None, targets.clone(), true),
    };
    BookmarkInfo {
        name: name.to_string(),
        refname: refname.to_string(),
        state,
        target_oid,
        conflicted_targets,
        change_uid,
        tracking,
        diverged_from_git,
        git_ref_oid,
    }
}

/// Create a new Kinetic bookmark at `target_oid`, syncing `RepoView.refs`,
/// `RepoView.bookmark_changes`, and `refs/heads/<name>`.
pub fn create_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    target_oid: &Oid,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkInfo, KineticError> {
    let valid_name = validate_bookmark_name(name)?;
    let refname = format!("{HEADS_PREFIX}{valid_name}");
    let commit_oid = resolve_commit_oid(repo, target_oid)?;
    let commit_hex = commit_oid.to_hex();

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark create")?;
    let (heads, mut view) = kstore.journal().current_view()?;
    if view.refs.contains_key(&refname) || repo.refs().read(&refname).is_ok() {
        return Err(KineticError::InvalidOp(format!(
            "bookmark `{valid_name}` already exists"
        )));
    }

    let env = kstore.get_or_synth_envelope(repo, &commit_oid)?;
    let uid_b32 = env.change_uid.to_base32();

    repo.refs_mut().update_if_absent(&refname, &commit_oid)?;
    view.refs
        .insert(refname.clone(), RefState::Resolved(commit_hex.clone()));
    view.bookmark_changes
        .insert(valid_name.clone(), uid_b32.clone());
    view.record_change_commit(&uid_b32, &commit_hex, None);

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "create".into(),
            valid_name.clone(),
        ],
        format!(
            "create bookmark `{valid_name}` at {}",
            &commit_hex[..12.min(commit_hex.len())]
        ),
    )?;

    let tracking = read_branch_tracking(repo.common_dir(), &valid_name);
    Ok(build_bookmark_info(
        &valid_name,
        &refname,
        RefState::Resolved(commit_hex.clone()),
        Some(uid_b32),
        tracking,
        Some(commit_hex),
    ))
}

/// Move an existing bookmark to `target_oid`.
///
/// Refuses non-fast-forward moves unless `allow_backwards` is `true` (or when resolving
/// a `RefState::Conflicted` bookmark to one of its candidate targets or a fast-forward
/// descendant of a candidate target). Syncs `refs/heads/<name>` and `RepoView.refs`.
pub fn move_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    target_oid: &Oid,
    allow_backwards: bool,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkInfo, KineticError> {
    let valid_name = validate_bookmark_name(name)?;
    let refname = format!("{HEADS_PREFIX}{valid_name}");
    let commit_oid = resolve_commit_oid(repo, target_oid)?;
    let commit_hex = commit_oid.to_hex();

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark move")?;
    let (heads, mut view) = kstore.journal().current_view()?;
    let git_current = repo.refs().resolve(&refname).ok();
    let existing_state = view
        .refs
        .get(&refname)
        .cloned()
        .or_else(|| git_current.map(|o| RefState::Resolved(o.to_hex())))
        .ok_or_else(|| KineticError::NotFound(format!("bookmark `{valid_name}`")))?;

    if !allow_backwards {
        let is_ff_or_resolution = match &existing_state {
            RefState::Resolved(old_hex) => {
                old_hex == &commit_hex || is_commit_reachable_ancestor(repo, old_hex, &commit_oid)?
            }
            RefState::Conflicted(targets) => {
                if targets.iter().any(|t| t == &commit_hex) {
                    true
                } else {
                    let mut any_ff = false;
                    for t in targets {
                        if is_commit_reachable_ancestor(repo, t, &commit_oid)? {
                            any_ff = true;
                            break;
                        }
                    }
                    any_ff
                }
            }
        };
        if !is_ff_or_resolution {
            return Err(KineticError::InvalidOp(format!(
                "refusing non-fast-forward move of bookmark `{valid_name}` to {}; pass `--allow-backwards` to force",
                &commit_hex[..12.min(commit_hex.len())]
            )));
        }
    }

    let old_targets: Vec<String> = existing_state
        .targets()
        .into_iter()
        .map(String::from)
        .collect();
    let new_env = kstore.get_or_synth_envelope(repo, &commit_oid)?;
    let new_uid_b32 = new_env.change_uid.to_base32();

    repo.refs_mut()
        .update(&refname, &commit_oid, git_current.as_ref())?;
    view.refs
        .insert(refname.clone(), RefState::Resolved(commit_hex.clone()));
    view.bookmark_changes
        .insert(valid_name.clone(), new_uid_b32.clone());

    let replaced = match &existing_state {
        RefState::Resolved(old_hex) if old_hex != &commit_hex => Some(old_hex.as_str()),
        _ => None,
    };
    view.record_change_commit(&new_uid_b32, &commit_hex, replaced);
    gc_unused_visible_heads(&mut view, old_targets);

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "move".into(),
            valid_name.clone(),
        ],
        format!(
            "move bookmark `{valid_name}` -> {}",
            &commit_hex[..12.min(commit_hex.len())]
        ),
    )?;

    let tracking = view
        .bookmark_tracking
        .get(&valid_name)
        .map(BookmarkTrackSpec::from)
        .or_else(|| read_branch_tracking(repo.common_dir(), &valid_name));
    Ok(build_bookmark_info(
        &valid_name,
        &refname,
        RefState::Resolved(commit_hex.clone()),
        Some(new_uid_b32),
        tracking,
        Some(commit_hex),
    ))
}

/// Rename bookmark `old_name` to `new_name` atomically across `RepoView`, Git `refs/heads/*`,
/// and `[branch "<name>"]` config tracking entries.
pub fn rename_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    old_name: &str,
    new_name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkInfo, KineticError> {
    let old_valid = validate_bookmark_name(old_name)?;
    let new_valid = validate_bookmark_name(new_name)?;
    if old_valid == new_valid {
        return Err(KineticError::InvalidOp(format!(
            "source and destination bookmark names are identical (`{old_valid}`)"
        )));
    }
    let old_ref = format!("{HEADS_PREFIX}{old_valid}");
    let new_ref = format!("{HEADS_PREFIX}{new_valid}");

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark rename")?;
    let settings = Settings::lock(repo.common_dir())?;
    let (heads, mut view) = kstore.journal().current_view()?;
    if view.refs.contains_key(&new_ref) || repo.refs().read(&new_ref).is_ok() {
        return Err(KineticError::InvalidOp(format!(
            "target bookmark `{new_valid}` already exists"
        )));
    }

    let git_old_oid = repo.refs().resolve(&old_ref).ok();
    let old_state = view
        .refs
        .remove(&old_ref)
        .or_else(|| git_old_oid.map(|o| RefState::Resolved(o.to_hex())))
        .ok_or_else(|| KineticError::NotFound(format!("bookmark `{old_valid}`")))?;

    if let Some(oid) = git_old_oid {
        repo.refs_mut().update_if_absent(&new_ref, &oid)?;
        if matches!(repo.head_target(), Ok(RefTarget::Symbolic(ref sym)) if sym == &old_ref) {
            repo.refs_mut().set_symbolic_cas(
                "HEAD",
                &new_ref,
                Some(&RefTarget::Symbolic(old_ref.clone())),
            )?;
            view.head_ref = Some(new_ref.clone());
        }
        repo.refs_mut().delete(&old_ref, Some(&oid))?;
    } else if let RefState::Resolved(ref hex) = old_state
        && let Ok(oid) = Oid::from_hex(hex)
    {
        repo.refs_mut().update_if_absent(&new_ref, &oid)?;
    }

    view.refs.insert(new_ref.clone(), old_state.clone());
    let uid = view.bookmark_changes.remove(&old_valid).or_else(|| {
        git_old_oid
            .and_then(|o| kstore.get_or_synth_envelope(repo, &o).ok())
            .map(|e| e.change_uid.to_base32())
    });
    if let Some(ref u) = uid {
        view.bookmark_changes.insert(new_valid.clone(), u.clone());
    }

    let tracking_view = view.bookmark_tracking.remove(&old_valid).or_else(|| {
        read_branch_tracking(repo.common_dir(), &old_valid).map(|t| BookmarkTrackView {
            remote: t.remote,
            merge: t.merge,
        })
    });
    if let Some(ref tv) = tracking_view {
        let updated_tv = BookmarkTrackView {
            remote: tv.remote.clone(),
            merge: new_ref.clone(),
        };
        view.bookmark_tracking
            .insert(new_valid.clone(), updated_tv.clone());
        settings.change(|text| {
            let text = remove_branch_tracking_in_text(text, &old_valid);
            set_branch_tracking_in_text(&text, &new_valid, &updated_tv.remote, &updated_tv.merge)
        })?;
    }

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "rename".into(),
            old_valid.clone(),
            new_valid.clone(),
        ],
        format!("rename bookmark `{old_valid}` -> `{new_valid}`"),
    )?;

    let git_new_oid = repo.refs().resolve(&new_ref).ok().map(|o| o.to_hex());
    let tracking = view
        .bookmark_tracking
        .get(&new_valid)
        .map(BookmarkTrackSpec::from);
    Ok(build_bookmark_info(
        &new_valid,
        &new_ref,
        old_state,
        uid,
        tracking,
        git_new_oid,
    ))
}

/// Delete bookmark `name` from `RepoView.refs`, `RepoView.bookmark_changes`, and
/// `refs/heads/<name>` without deleting underlying commits or `K-Journal` history.
pub fn delete_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<(), KineticError> {
    let valid_name = validate_bookmark_name(name)?;
    let refname = format!("{HEADS_PREFIX}{valid_name}");

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark delete")?;
    let settings = Settings::lock(repo.common_dir())?;
    let (heads, mut view) = kstore.journal().current_view()?;
    let git_oid = repo.refs().resolve(&refname).ok();
    let old_state = view.refs.remove(&refname);
    if old_state.is_none() && git_oid.is_none() {
        return Err(KineticError::NotFound(format!("bookmark `{valid_name}`")));
    }

    if let Some(oid) = git_oid {
        // Keep `HEAD` valid if it symbolically points to the deleted branch.
        if matches!(repo.head_target(), Ok(RefTarget::Symbolic(ref sym)) if sym == &refname) {
            repo.refs_mut().update_cas(
                "HEAD",
                &oid,
                Some(&RefTarget::Symbolic(refname.clone())),
            )?;
            view.head_ref = None;
            view.head_oid = Some(oid.to_hex());
        }
        repo.refs_mut().delete(&refname, Some(&oid))?;
    }

    view.bookmark_changes.remove(&valid_name);
    view.bookmark_tracking.remove(&valid_name);
    settings.change(|text| remove_branch_tracking_in_text(text, &valid_name))?;

    let mut old_targets: Vec<String> = old_state
        .map(|s| s.targets().into_iter().map(String::from).collect())
        .unwrap_or_default();
    if let Some(o) = git_oid {
        old_targets.push(o.to_hex());
    }
    gc_unused_visible_heads(&mut view, old_targets);

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "delete".into(),
            valid_name.clone(),
        ],
        format!("delete bookmark `{valid_name}`"),
    )?;
    Ok(())
}

/// Bind remote tracking (`branch.<name>.remote` and `branch.<name>.merge = refs/heads/<name>`)
/// in `$GIT_COMMON_DIR/config` and `RepoView.bookmark_tracking`.
pub fn track_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    remote: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkInfo, KineticError> {
    let valid_name = validate_bookmark_name(name)?;
    let valid_remote = validate_remote_name(remote)?;
    let refname = format!("{HEADS_PREFIX}{valid_name}");

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark track")?;
    let (heads, mut view) = kstore.journal().current_view()?;
    let git_oid = repo.refs().resolve(&refname).ok();
    let state = view
        .refs
        .get(&refname)
        .cloned()
        .or_else(|| git_oid.map(|o| RefState::Resolved(o.to_hex())))
        .ok_or_else(|| KineticError::NotFound(format!("bookmark `{valid_name}`")))?;

    if !view.refs.contains_key(&refname) {
        view.refs.insert(refname.clone(), state.clone());
    }
    if !view.bookmark_changes.contains_key(&valid_name)
        && let Some(oid) = git_oid
        && let Ok(env) = kstore.get_or_synth_envelope(repo, &oid)
    {
        view.bookmark_changes
            .insert(valid_name.clone(), env.change_uid.to_base32());
    }

    write_branch_tracking_config(repo.common_dir(), &valid_name, &valid_remote, &refname)?;
    let track_view = BookmarkTrackView {
        remote: valid_remote,
        merge: refname.clone(),
    };
    view.bookmark_tracking
        .insert(valid_name.clone(), track_view.clone());

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "track".into(),
            valid_name.clone(),
        ],
        format!("track bookmark `{valid_name}` -> `{}`", track_view.remote),
    )?;

    Ok(build_bookmark_info(
        &valid_name,
        &refname,
        state,
        view.bookmark_changes.get(&valid_name).cloned(),
        Some(BookmarkTrackSpec::from(&track_view)),
        git_oid.map(|o| o.to_hex()),
    ))
}

/// Remove remote tracking configuration for `name` from `$GIT_COMMON_DIR/config` and
/// `RepoView.bookmark_tracking`.
pub fn untrack_bookmark(
    repo: &mut Repository,
    kstore: &KineticStore,
    name: &str,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkInfo, KineticError> {
    let valid_name = validate_bookmark_name(name)?;
    let refname = format!("{HEADS_PREFIX}{valid_name}");

    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark untrack")?;
    let (heads, mut view) = kstore.journal().current_view()?;
    let git_oid = repo.refs().resolve(&refname).ok();
    let state = view
        .refs
        .get(&refname)
        .cloned()
        .or_else(|| git_oid.map(|o| RefState::Resolved(o.to_hex())))
        .ok_or_else(|| KineticError::NotFound(format!("bookmark `{valid_name}`")))?;

    remove_branch_tracking_config(repo.common_dir(), &valid_name)?;
    view.bookmark_tracking.remove(&valid_name);

    kstore.journal().commit_op(
        heads,
        &view,
        actor,
        workspace_id,
        vec![
            "arks".into(),
            "bookmark".into(),
            "untrack".into(),
            valid_name.clone(),
        ],
        format!("untrack bookmark `{valid_name}`"),
    )?;

    Ok(build_bookmark_info(
        &valid_name,
        &refname,
        state,
        view.bookmark_changes.get(&valid_name).cloned(),
        None,
        git_oid.map(|o| o.to_hex()),
    ))
}

/// Strictly read-only listing of all bookmarks (combining `RepoView.refs`, Git
/// `refs/heads/*`, `ChangeUid` bindings, and remote tracking config).
///
/// Never initializes `.git/arks/kinetic/` when Kinetic mode is disabled.
pub fn list_bookmarks_readonly(repo: &Repository) -> Result<Vec<BookmarkInfo>, KineticError> {
    if let Some(kstore) = KineticStore::open_readonly(repo.common_dir())? {
        return list_bookmarks(repo, &kstore);
    }
    list_bookmarks_from_view(repo, None, &RepoView::default())
}

/// Strictly read-only listing of all bookmarks using an open `KineticStore`.
pub fn list_bookmarks(
    repo: &Repository,
    kstore: &KineticStore,
) -> Result<Vec<BookmarkInfo>, KineticError> {
    let (_, view) = kstore.journal().current_view()?;
    list_bookmarks_from_view(repo, Some(kstore), &view)
}

fn list_bookmarks_from_view(
    repo: &Repository,
    kstore: Option<&KineticStore>,
    view: &RepoView,
) -> Result<Vec<BookmarkInfo>, KineticError> {
    let mut git_heads: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in repo.refs().list_refs(HEADS_PREFIX)? {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            git_heads.insert(short.to_string(), oid.to_hex());
        }
    }

    let mut all_names: BTreeSet<String> = git_heads.keys().cloned().collect();
    for refname in view.refs.keys() {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            all_names.insert(short.to_string());
        }
    }

    let config_tracking = read_all_branch_tracking(repo.common_dir());
    let mut out = Vec::with_capacity(all_names.len());
    for name in all_names {
        let refname = format!("{HEADS_PREFIX}{name}");
        let git_oid = git_heads.get(&name).cloned();
        let state = match view.refs.get(&refname) {
            Some(s) => s.clone(),
            None => match &git_oid {
                Some(hex) => RefState::Resolved(hex.clone()),
                None => continue,
            },
        };
        let change_uid = view.bookmark_changes.get(&name).cloned().or_else(|| {
            let target_hex = match &state {
                RefState::Resolved(h) => Some(h.as_str()),
                RefState::Conflicted(v) => v.first().map(String::as_str),
            }?;
            let oid = Oid::from_hex(target_hex).ok()?;
            if let Some(ks) = kstore {
                ks.get_or_synth_envelope(repo, &oid)
                    .ok()
                    .map(|e| e.change_uid.to_base32())
            } else {
                synthesize_change_uid_readonly(repo, &oid)
            }
        });
        let tracking = view
            .bookmark_tracking
            .get(&name)
            .map(BookmarkTrackSpec::from)
            .or_else(|| config_tracking.get(&name).cloned());
        out.push(build_bookmark_info(
            &name, &refname, state, change_uid, tracking, git_oid,
        ));
    }
    Ok(out)
}

fn synthesize_change_uid_readonly(repo: &Repository, commit_oid: &Oid) -> Option<String> {
    if let Some(note) = crate::notes_history::read_commit_history_note(repo, commit_oid) {
        return Some(note.change_uid);
    }
    let raw = repo.get_object(commit_oid).ok()?;
    let uid = if raw.kind == ObjectKind::Commit {
        Commit::decode(&raw.payload)
            .ok()
            .and_then(|c| crate::envelope::extract_change_id_trailer(&c.message))
            .unwrap_or_else(|| ChangeUid::synthetic_for_commit(commit_oid))
    } else {
        ChangeUid::synthetic_for_commit(commit_oid)
    };
    Some(uid.to_base32())
}

/// Bidirectional reconciliation between `RepoView.refs` (`refs/heads/*`) and Git `Repository`
/// refs (`refs/heads/*`), updating `RepoView.bookmark_changes` and `RepoView.bookmark_tracking`.
pub fn reconcile_bookmarks_with_refs(
    repo: &mut Repository,
    kstore: &KineticStore,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkReconcileReport, KineticError> {
    let (heads, mut view) = kstore.journal().current_view()?;
    let mut git_heads: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in repo.refs().list_refs(HEADS_PREFIX)? {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            git_heads.insert(short.to_string(), oid.to_hex());
        }
    }

    let mut report = BookmarkReconcileReport::default();
    let mut potentially_unreferenced: Vec<String> = Vec::new();
    let mut changed = false;

    let mut all_names: BTreeSet<String> = git_heads.keys().cloned().collect();
    for refname in view.refs.keys() {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            all_names.insert(short.to_string());
        }
    }

    for name in all_names {
        let refname = format!("{HEADS_PREFIX}{name}");
        match (view.refs.get(&refname).cloned(), git_heads.get(&name)) {
            (None, Some(git_hex)) => {
                if let Ok(oid) = Oid::from_hex(git_hex)
                    && let Ok(env) = kstore.get_or_synth_envelope(repo, &oid)
                {
                    let uid = env.change_uid.to_base32();
                    view.bookmark_changes.insert(name.clone(), uid.clone());
                    view.record_change_commit(&uid, git_hex, None);
                }
                view.refs
                    .insert(refname, RefState::Resolved(git_hex.clone()));
                report.updated.push(name);
                changed = true;
            }
            (Some(RefState::Resolved(view_hex)), Some(git_hex)) => {
                if view_hex != *git_hex {
                    potentially_unreferenced.push(view_hex.clone());
                    if let Ok(oid) = Oid::from_hex(git_hex)
                        && let Ok(env) = kstore.get_or_synth_envelope(repo, &oid)
                    {
                        let uid = env.change_uid.to_base32();
                        view.bookmark_changes.insert(name.clone(), uid.clone());
                        view.record_change_commit(&uid, git_hex, Some(&view_hex));
                    }
                    view.refs
                        .insert(refname, RefState::Resolved(git_hex.clone()));
                    report.updated.push(name);
                    changed = true;
                } else if !view.bookmark_changes.contains_key(&name)
                    && let Ok(oid) = Oid::from_hex(git_hex)
                    && let Ok(env) = kstore.get_or_synth_envelope(repo, &oid)
                {
                    view.bookmark_changes
                        .insert(name.clone(), env.change_uid.to_base32());
                    changed = true;
                }
            }
            (Some(RefState::Conflicted(mut targets)), Some(git_hex)) => {
                if !targets.iter().any(|t| t == git_hex) {
                    targets.push(git_hex.clone());
                    targets.sort();
                    targets.dedup();
                    view.refs.insert(refname, RefState::Conflicted(targets));
                    view.visible_heads.insert(git_hex.clone());
                    changed = true;
                }
                report.conflicted.push(name);
            }
            (Some(old_state), None) => {
                if heads.is_empty()
                    && let RefState::Resolved(ref oid_hex) = old_state
                    && let Ok(oid) = Oid::from_hex(oid_hex)
                {
                    repo.refs_mut().update_if_absent(&refname, &oid)?;
                    report.updated.push(name);
                    changed = true;
                } else {
                    for t in old_state.targets() {
                        potentially_unreferenced.push(t.to_string());
                    }
                    view.refs.remove(&refname);
                    view.bookmark_changes.remove(&name);
                    view.bookmark_tracking.remove(&name);
                    report.deleted.push(name);
                    changed = true;
                }
            }
            (None, None) => {}
        }
    }

    let cfg_tracks = read_all_branch_tracking(repo.common_dir());
    for (name, spec) in cfg_tracks {
        if git_heads.contains_key(&name) || view.refs.contains_key(&format!("{HEADS_PREFIX}{name}"))
        {
            let tv = BookmarkTrackView {
                remote: spec.remote,
                merge: spec.merge,
            };
            if view.bookmark_tracking.get(&name) != Some(&tv) {
                view.bookmark_tracking.insert(name, tv);
                changed = true;
            }
        }
    }

    if !potentially_unreferenced.is_empty() {
        gc_unused_visible_heads(&mut view, potentially_unreferenced);
    }

    if changed || heads.is_empty() {
        let op = kstore.journal().commit_op(
            heads,
            &view,
            actor,
            workspace_id,
            vec!["arks".into(), "bookmark".into(), "reconcile".into()],
            format!(
                "reconcile bookmarks ({} updated, {} deleted, {} conflicted)",
                report.updated.len(),
                report.deleted.len(),
                report.conflicted.len()
            ),
        )?;
        report.operation_id = Some(op.op_id);
    }
    Ok(report)
}

/// Fold bookmark advancement for a rewritten `ChangeUid` directly into `view` (and mirror
/// `refs/heads/<name>` via CAS) without committing a separate `K-Journal` operation.
///
/// Acquires `Bookmarks` lock cleanly; callers holding higher-rank locks (e.g. `Lane`) MUST
/// acquire `Bookmarks` first or release `Lane` before calling.
pub fn apply_bookmarks_for_change_rewrite_in_view(
    repo: &mut Repository,
    _kstore: &KineticStore,
    view: &mut RepoView,
    change_uid: ChangeUid,
    old_oid: &Oid,
    new_oid: &Oid,
) -> Result<BookmarkRewriteReport, KineticError> {
    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark advance")?;
    let old_hex = old_oid.to_hex();
    let new_hex = new_oid.to_hex();
    let uid_b32 = change_uid.to_base32();

    let mut git_heads: BTreeMap<String, String> = BTreeMap::new();
    for (refname, oid) in repo.refs().list_refs(HEADS_PREFIX)? {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            git_heads.insert(short.to_string(), oid.to_hex());
        }
    }

    // Collect every bookmark that tracks `old_oid` (via `RepoView.refs`, `bookmark_changes`,
    // or an untracked Git `refs/heads/<name>` pointing to `old_oid`).
    let mut candidate_names: BTreeSet<String> = BTreeSet::new();
    for (refname, state) in &view.refs {
        if let Some(short) = refname.strip_prefix(HEADS_PREFIX) {
            let matches_state = state.targets().contains(&old_hex.as_str());
            let matches_uid = view
                .bookmark_changes
                .get(short)
                .is_some_and(|u| u == &uid_b32)
                && matches!(state, RefState::Resolved(h) if h == &old_hex);
            if matches_state || matches_uid {
                candidate_names.insert(short.to_string());
            }
        }
    }
    for (short, git_hex) in &git_heads {
        if git_hex == &old_hex {
            let refname = format!("{HEADS_PREFIX}{short}");
            if !view.refs.contains_key(&refname) {
                candidate_names.insert(short.clone());
            }
        }
    }

    if candidate_names.is_empty() {
        return Ok(BookmarkRewriteReport::default());
    }

    // Detect if this ChangeUid already has another active divergent successor commit
    // (e.g. an ambiguous split creating multiple active commits for the same ChangeUid).
    let extra_uid_commits: Vec<String> = view
        .change_index
        .get(&uid_b32)
        .into_iter()
        .flatten()
        .filter(|hex| *hex != &old_hex && *hex != &new_hex)
        .cloned()
        .collect();

    let mut report = BookmarkRewriteReport::default();
    let mut potentially_unreferenced: Vec<String> = Vec::new();

    for name in candidate_names {
        let refname = format!("{HEADS_PREFIX}{name}");
        let view_state = view.refs.get(&refname).cloned();
        let git_hex = git_heads.get(&name).cloned();

        match (view_state, git_hex) {
            (Some(RefState::Resolved(ref v_hex)), Some(ref g_hex))
                if v_hex == &old_hex && g_hex != &old_hex && g_hex != &new_hex =>
            {
                // External Git advanced or moved `refs/heads/<name>` concurrently:
                // fail into explicit `RefState::Conflicted` preserving both targets.
                let mut targets = BTreeSet::new();
                targets.insert(g_hex.clone());
                targets.insert(new_hex.clone());
                for extra in &extra_uid_commits {
                    targets.insert(extra.clone());
                }
                let sorted: Vec<String> = targets.into_iter().collect();
                view.refs.insert(refname, RefState::Conflicted(sorted));
                view.bookmark_changes.insert(name.clone(), uid_b32.clone());
                view.record_change_commit(&uid_b32, &new_hex, Some(&old_hex));
                view.visible_heads.insert(g_hex.clone());
                view.visible_heads.insert(new_hex.clone());
                report.conflicted.push(name);
            }
            (Some(RefState::Conflicted(existing_targets)), g_opt) => {
                let mut targets: BTreeSet<String> = existing_targets
                    .into_iter()
                    .map(|t| if t == old_hex { new_hex.clone() } else { t })
                    .collect();
                targets.insert(new_hex.clone());
                if let Some(g) = g_opt {
                    targets.insert(g);
                }
                for extra in &extra_uid_commits {
                    targets.insert(extra.clone());
                }
                let sorted: Vec<String> = targets.into_iter().collect();
                view.refs.insert(refname, RefState::Conflicted(sorted));
                view.bookmark_changes.insert(name.clone(), uid_b32.clone());
                view.record_change_commit(&uid_b32, &new_hex, Some(&old_hex));
                potentially_unreferenced.push(old_hex.clone());
                report.conflicted.push(name);
            }
            _ => {
                if !extra_uid_commits.is_empty() {
                    let mut targets: BTreeSet<String> = extra_uid_commits.iter().cloned().collect();
                    targets.insert(new_hex.clone());
                    let sorted: Vec<String> = targets.into_iter().collect();
                    view.refs.insert(refname, RefState::Conflicted(sorted));
                    view.bookmark_changes.insert(name.clone(), uid_b32.clone());
                    view.record_change_commit(&uid_b32, &new_hex, Some(&old_hex));
                    potentially_unreferenced.push(old_hex.clone());
                    report.conflicted.push(name);
                } else {
                    match git_heads.get(&name).and_then(|h| Oid::from_hex(h).ok()) {
                        Some(expected) => {
                            repo.refs_mut().update(&refname, new_oid, Some(&expected))?
                        }
                        None => repo.refs_mut().update_if_absent(&refname, new_oid)?,
                    }
                    view.refs
                        .insert(refname, RefState::Resolved(new_hex.clone()));
                    view.bookmark_changes.insert(name.clone(), uid_b32.clone());
                    view.record_change_commit(&uid_b32, &new_hex, Some(&old_hex));
                    potentially_unreferenced.push(old_hex.clone());
                    report.advanced.push(name);
                }
            }
        }
    }

    if !potentially_unreferenced.is_empty() {
        gc_unused_visible_heads(view, potentially_unreferenced);
    }

    Ok(report)
}

/// Automatically advance all bookmarks pointing to `old_oid` (or bound to `change_uid` at
/// `old_oid`) onto `new_oid` after a Kinetic commit rewrite (`amend`, `absorb`, `split`,
/// `fold`, `stack sync`, or `lane commit`).
///
/// Updates both `RepoView.refs` and Git `refs/heads/<name>`. If external stock `git` has
/// diverged `refs/heads/<name>` away from `RepoView.refs`, or if the `ChangeUid` has
/// multiple divergent active commits (ambiguous split), transitions the bookmark to
/// `RefState::Conflicted` preserving all candidate targets rather than silently overwriting!
pub fn advance_bookmarks_for_change_rewrite(
    repo: &mut Repository,
    kstore: &KineticStore,
    change_uid: ChangeUid,
    old_oid: &Oid,
    new_oid: &Oid,
    actor: &str,
    workspace_id: &str,
) -> Result<BookmarkRewriteReport, KineticError> {
    let _bm_lock = crate::acquire_bookmarks_lock(repo.common_dir(), "bookmark advance")?;
    let (heads, mut view) = kstore.journal().current_view()?;
    let mut report = apply_bookmarks_for_change_rewrite_in_view(
        repo, kstore, &mut view, change_uid, old_oid, new_oid,
    )?;

    if !report.advanced.is_empty() || !report.conflicted.is_empty() {
        let op = kstore.journal().commit_op(
            heads,
            &view,
            actor,
            workspace_id,
            vec!["arks".into(), "bookmark".into(), "advance".into()],
            format!(
                "advance {} bookmark(s) for change {} ({} conflicted)",
                report.advanced.len(),
                change_uid.short(12),
                report.conflicted.len()
            ),
        )?;
        report.operation_id = Some(op.op_id);
    }

    Ok(report)
}

/// Mirror every `RefState::Resolved` `refs/heads/*` bookmark in `view` onto Git `Repository` refs
/// (for `arks undo` / `arks op restore` synchronization).
pub fn sync_resolved_bookmarks_to_git_refs(
    repo: &mut Repository,
    view: &RepoView,
) -> Result<Vec<String>, KineticError> {
    let mut updated = Vec::new();
    for (refname, state) in &view.refs {
        if !refname.starts_with(HEADS_PREFIX) {
            continue;
        }
        if let RefState::Resolved(oid_hex) = state {
            let oid = Oid::from_hex(oid_hex)?;
            let current = repo.refs().resolve(refname).ok();
            if current.as_ref() != Some(&oid) {
                repo.refs_mut().update(refname, &oid, current.as_ref())?;
                updated.push(
                    refname
                        .strip_prefix(HEADS_PREFIX)
                        .unwrap_or(refname)
                        .to_string(),
                );
            }
        }
    }
    Ok(updated)
}

// --- Minimal Git `[branch "<name>"]` config read/write helpers ---

fn parse_subsection_header(line: &str) -> Option<(String, Option<String>)> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('[')?.strip_suffix(']')?.trim();
    if let Some((sec, rest)) = inner.split_once(char::is_whitespace) {
        let sec_lower = sec.trim().to_ascii_lowercase();
        let rest_trim = rest.trim();
        if let Some(quoted) = rest_trim
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
        {
            let mut sub = String::with_capacity(quoted.len());
            let mut escaped = false;
            for ch in quoted.chars() {
                if escaped {
                    sub.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else {
                    sub.push(ch);
                }
            }
            return Some((sec_lower, Some(sub)));
        }
        return None;
    }
    Some((inner.to_ascii_lowercase(), None))
}

fn format_branch_section_header(name: &str) -> String {
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("[branch \"{escaped}\"]")
}

fn parse_config_kv(line: &str) -> Option<(String, String)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('[') {
        return None;
    }
    let (k, v) = t.split_once('=')?;
    let val = v.trim().trim_matches('"').to_string();
    Some((k.trim().to_ascii_lowercase(), val))
}

fn read_all_branch_tracking(common_dir: &Path) -> BTreeMap<String, BookmarkTrackSpec> {
    let cfg_path = common_dir.join("config");
    let Ok(text) = fs::read_to_string(&cfg_path) else {
        return BTreeMap::new();
    };
    let mut raw_map: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    let mut cur_branch: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            cur_branch = match parse_subsection_header(trimmed) {
                Some((sec, Some(sub))) if sec == "branch" => Some(sub),
                _ => None,
            };
            continue;
        }
        if let Some(ref bname) = cur_branch
            && let Some((k, v)) = parse_config_kv(line)
        {
            let entry = raw_map.entry(bname.clone()).or_insert((None, None));
            if k == "remote" {
                entry.0 = Some(v);
            } else if k == "merge" {
                entry.1 = Some(v);
            }
        }
    }

    let mut out = BTreeMap::new();
    for (name, (remote, merge)) in raw_map {
        if let (Some(r), Some(m)) = (remote, merge) {
            out.insert(
                name,
                BookmarkTrackSpec {
                    remote: r,
                    merge: m,
                },
            );
        }
    }
    out
}

fn read_branch_tracking(common_dir: &Path, name: &str) -> Option<BookmarkTrackSpec> {
    read_all_branch_tracking(common_dir).remove(name)
}

/// The repository's `config` for a change, under its lock.
struct Settings {
    lock: ConfigLock,
    text: String,
}

impl Settings {
    /// A file that is locked or cannot be read as it is, is an error, since writing it back
    /// would drop what another process writes or the rest of the text.
    fn lock(common_dir: &Path) -> Result<Self, KineticError> {
        let path = common_dir.join("config");
        let refused = |why: &dyn std::fmt::Display| {
            KineticError::Io(format!(
                "cannot change {}: {why}; nothing was written",
                path.display()
            ))
        };
        let lock = ConfigLock::behind_links(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => {
                refused(&"another process holds the lock file `config.lock`")
            }
            _ => refused(&e),
        })?;
        let bytes = lock.text().map_err(|e| refused(&e))?;
        let text = String::from_utf8(bytes).map_err(|e| refused(&e.utf8_error()))?;
        Ok(Self { lock, text })
    }

    fn change(self, change: impl Fn(&str) -> String) -> Result<(), KineticError> {
        let updated = change(&self.text);
        if updated != self.text {
            self.lock
                .durable(crate::atomic::fsync_enabled())
                .replace(updated.as_bytes())?;
        }
        Ok(())
    }
}

fn write_branch_tracking_config(
    common_dir: &Path,
    name: &str,
    remote: &str,
    merge: &str,
) -> Result<(), KineticError> {
    Settings::lock(common_dir)?
        .change(|text| set_branch_tracking_in_text(text, name, remote, merge))
}

fn remove_branch_tracking_config(common_dir: &Path, name: &str) -> Result<(), KineticError> {
    Settings::lock(common_dir)?.change(|text| remove_branch_tracking_in_text(text, name))
}

fn set_branch_tracking_in_text(text: &str, name: &str, remote: &str, merge: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut in_target = false;
    let mut header_idx: Option<usize> = None;
    let mut remote_idx: Option<usize> = None;
    let mut merge_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with('[') {
            in_target = matches!(
                parse_subsection_header(line),
                Some((ref s, Some(ref sub))) if s == "branch" && sub == name
            );
            if in_target && header_idx.is_none() {
                header_idx = Some(idx);
            }
            continue;
        }
        if in_target && let Some((k, _)) = parse_config_kv(line) {
            if k == "remote" {
                remote_idx = Some(idx);
            } else if k == "merge" {
                merge_idx = Some(idx);
            }
        }
    }

    let remote_line = format!("\tremote = {remote}");
    let merge_line = format!("\tmerge = {merge}");
    if let Some(h_idx) = header_idx {
        if let Some(ri) = remote_idx {
            lines[ri] = remote_line;
        } else {
            let mut end = h_idx + 1;
            while end < lines.len() && !lines[end].trim().starts_with('[') {
                end += 1;
            }
            lines.insert(end, remote_line);
            if let Some(mi) = merge_idx
                && mi >= end
            {
                merge_idx = Some(mi + 1);
            }
        }
        if let Some(mi) = merge_idx {
            lines[mi] = merge_line;
        } else {
            let mut end = h_idx + 1;
            while end < lines.len() && !lines[end].trim().starts_with('[') {
                end += 1;
            }
            lines.insert(end, merge_line);
        }
    } else {
        lines.push(format_branch_section_header(name));
        lines.push(remote_line);
        lines.push(merge_line);
    }

    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn remove_branch_tracking_in_text(text: &str, name: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut in_target = false;
    let mut section_start: Option<usize> = None;
    let mut removed_any = false;
    let mut remaining_keys = 0usize;

    let flush_empty = |kept: &mut Vec<String>, start: Option<usize>, rem: bool, left: usize| {
        if let Some(s) = start
            && rem
            && left == 0
            && s < kept.len()
        {
            kept.truncate(s);
        }
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            flush_empty(&mut kept, section_start, removed_any, remaining_keys);
            in_target = matches!(
                parse_subsection_header(trimmed),
                Some((ref s, Some(ref sub))) if s == "branch" && sub == name
            );
            section_start = if in_target { Some(kept.len()) } else { None };
            removed_any = false;
            remaining_keys = 0;
            kept.push(line.to_string());
            continue;
        }
        if in_target {
            if let Some((k, _)) = parse_config_kv(line)
                && (k == "remote" || k == "merge")
            {
                removed_any = true;
                continue;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with(';') {
                remaining_keys += 1;
            }
        }
        kept.push(line.to_string());
    }
    flush_empty(&mut kept, section_start, removed_any, remaining_keys);

    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::absorb::write_flat_tree;
    use crate::envelope::{KineticEnvelope, MutationCause, Visibility};
    use crate::format::kinetic_root;
    use crate::store::KineticCommitSpec;
    use arks_hash::ObjectFormat;
    use arks_object::{RawObject, Signature, TreeMode};
    use arks_store::ObjectStore;
    use tempfile::TempDir;

    fn init_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
        Repository::open(&git_dir).unwrap()
    }

    fn sig() -> Signature {
        Signature {
            name: "Dev".into(),
            email: "dev@example.invalid".into(),
            timestamp: 1000,
            timezone: "+0000".into(),
        }
    }

    fn make_commit(
        repo: &mut Repository,
        kstore: &KineticStore,
        parents: Vec<Oid>,
        content: &[u8],
        msg: &str,
        uid: ChangeUid,
    ) -> (Oid, KineticEnvelope) {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, content),
            )
            .unwrap();
        let mut flat = BTreeMap::new();
        flat.insert("file.txt".into(), (TreeMode::File, blob));
        let tree = write_flat_tree(repo, ObjectFormat::Sha1, &flat).unwrap();
        kstore
            .create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid: tree,
                    parents,
                    author: sig(),
                    committer: sig(),
                    message: msg.to_string(),
                    change_uid: uid,
                    predecessors: Vec::new(),
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap()
    }

    #[test]
    fn tracking_config_that_is_not_utf8_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let text = b"[user]\n\tname = Andr\xe9\n[branch \"b\"]\n\tremote = origin\n";
        fs::write(&config, text).unwrap();
        assert!(write_branch_tracking_config(dir.path(), "b", "o2", "refs/heads/b").is_err());
        assert!(remove_branch_tracking_config(dir.path(), "b").is_err());
        assert_eq!(fs::read(&config).unwrap(), text);
    }

    #[test]
    fn bookmark_name_validation_enforces_strict_git_refname_rules() {
        assert!(validate_bookmark_name("main").is_ok());
        assert!(validate_bookmark_name("feat/auth-v2").is_ok());
        assert!(validate_bookmark_name("release_1.0").is_ok());

        for bad in [
            "",
            "HEAD",
            "@",
            "-flag",
            "refs/heads/foo",
            "refs/tags/v1",
            "/leading",
            "trailing/",
            "a//b",
            "a..b",
            "a@{1}",
            r"a\b",
            ".hidden",
            "a/.hidden",
            "trailing.",
            "foo.lock",
            "foo.lock/bar",
            "has space",
            "has~tilde",
            "has^caret",
            "has:colon",
            "has?q",
            "has*star",
            "has[bracket",
            "has\0nul",
            "has\nnewline",
        ] {
            assert!(
                validate_bookmark_name(bad).is_err(),
                "expected invalid bookmark name rejection for `{bad:?}`"
            );
        }
    }

    #[test]
    fn bookmark_crud_tracking_and_non_ff_guard_work_end_to_end() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let uid1 = ChangeUid::generate();
        let (c1, _) = make_commit(&mut repo, &kstore, vec![], b"v1\n", "c1\n", uid1);
        let uid2 = ChangeUid::generate();
        let (c2, _) = make_commit(&mut repo, &kstore, vec![c1], b"v2\n", "c2\n", uid2);
        let uid_side = ChangeUid::generate();
        let (c_side, _) = make_commit(
            &mut repo,
            &kstore,
            vec![c1],
            b"side\n",
            "c_side\n",
            uid_side,
        );

        // Create
        let b1 = create_bookmark(&mut repo, &kstore, "feat/alpha", &c1, "dev", "default").unwrap();
        assert_eq!(b1.target_oid.as_deref(), Some(c1.to_hex().as_str()));
        assert_eq!(b1.change_uid.as_deref(), Some(uid1.to_base32().as_str()));
        assert_eq!(repo.refs().resolve("refs/heads/feat/alpha").unwrap(), c1);

        // Duplicate create fails closed
        assert!(create_bookmark(&mut repo, &kstore, "feat/alpha", &c1, "dev", "default").is_err());

        // Fast-forward move succeeds
        let b1_ff = move_bookmark(
            &mut repo,
            &kstore,
            "feat/alpha",
            &c2,
            false,
            "dev",
            "default",
        )
        .unwrap();
        assert_eq!(b1_ff.target_oid.as_deref(), Some(c2.to_hex().as_str()));
        assert_eq!(b1_ff.change_uid.as_deref(), Some(uid2.to_base32().as_str()));
        assert_eq!(repo.refs().resolve("refs/heads/feat/alpha").unwrap(), c2);

        // Non-FF move refused unless `allow_backwards` is true
        assert!(
            move_bookmark(
                &mut repo,
                &kstore,
                "feat/alpha",
                &c_side,
                false,
                "dev",
                "default"
            )
            .is_err()
        );
        let b1_forced = move_bookmark(
            &mut repo,
            &kstore,
            "feat/alpha",
            &c_side,
            true,
            "dev",
            "default",
        )
        .unwrap();
        assert_eq!(
            b1_forced.target_oid.as_deref(),
            Some(c_side.to_hex().as_str())
        );

        // Track & Untrack
        let tracked =
            track_bookmark(&mut repo, &kstore, "feat/alpha", "origin", "dev", "default").unwrap();
        assert_eq!(
            tracked.tracking,
            Some(BookmarkTrackSpec {
                remote: "origin".into(),
                merge: "refs/heads/feat/alpha".into(),
            })
        );
        let cfg_text = fs::read_to_string(repo.common_dir().join("config")).unwrap();
        assert!(cfg_text.contains("[branch \"feat/alpha\"]"));
        assert!(cfg_text.contains("remote = origin"));

        // Rename preserves tracking and migrates ref
        let renamed = rename_bookmark(
            &mut repo,
            &kstore,
            "feat/alpha",
            "feat/beta",
            "dev",
            "default",
        )
        .unwrap();
        assert_eq!(renamed.name, "feat/beta");
        assert!(repo.refs().read("refs/heads/feat/alpha").is_err());
        assert_eq!(repo.refs().resolve("refs/heads/feat/beta").unwrap(), c_side);
        assert_eq!(
            renamed.tracking,
            Some(BookmarkTrackSpec {
                remote: "origin".into(),
                merge: "refs/heads/feat/beta".into(),
            })
        );

        // Untrack
        let untracked =
            untrack_bookmark(&mut repo, &kstore, "feat/beta", "dev", "default").unwrap();
        assert!(untracked.tracking.is_none());

        // List & Delete
        let listed = list_bookmarks(&repo, &kstore).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "feat/beta");

        delete_bookmark(&mut repo, &kstore, "feat/beta", "dev", "default").unwrap();
        assert!(list_bookmarks(&repo, &kstore).unwrap().is_empty());
        assert!(repo.refs().read("refs/heads/feat/beta").is_err());
        // Underlying commit object remains intact
        assert!(repo.get_object(&c_side).is_ok());
    }

    #[test]
    fn change_uid_rewrite_advances_bookmark_and_records_conflict_on_external_divergence() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let uid = ChangeUid::generate();
        let (c_orig, _) = make_commit(&mut repo, &kstore, vec![], b"orig\n", "orig\n", uid);
        create_bookmark(&mut repo, &kstore, "topic", &c_orig, "dev", "default").unwrap();

        // 1. Clean rewrite (amend) advances bookmark & refs/heads/topic atomically.
        let (c_amend1, _) = make_commit(&mut repo, &kstore, vec![], b"amend1\n", "amend1\n", uid);
        let rep1 = advance_bookmarks_for_change_rewrite(
            &mut repo, &kstore, uid, &c_orig, &c_amend1, "dev", "default",
        )
        .unwrap();
        assert_eq!(rep1.advanced, vec!["topic"]);
        assert!(rep1.conflicted.is_empty());
        assert_eq!(repo.refs().resolve("refs/heads/topic").unwrap(), c_amend1);

        // 2. Simulate external stock `git` moving `refs/heads/topic` concurrently to `c_ext`,
        // followed by a Kinetic rewrite `c_amend1 -> c_amend2` with the same ChangeUid.
        let uid_ext = ChangeUid::generate();
        let (c_ext, _) = make_commit(&mut repo, &kstore, vec![], b"ext\n", "ext\n", uid_ext);
        repo.refs_mut()
            .update("refs/heads/topic", &c_ext, Some(&c_amend1))
            .unwrap();

        let (c_amend2, _) = make_commit(&mut repo, &kstore, vec![], b"amend2\n", "amend2\n", uid);
        let rep2 = advance_bookmarks_for_change_rewrite(
            &mut repo, &kstore, uid, &c_amend1, &c_amend2, "dev", "default",
        )
        .unwrap();
        assert!(rep2.advanced.is_empty());
        assert_eq!(rep2.conflicted, vec!["topic"]);

        // External Git ref was NOT silently overwritten, and `list_bookmarks` reports `Conflicted`.
        assert_eq!(repo.refs().resolve("refs/heads/topic").unwrap(), c_ext);
        let listed = list_bookmarks(&repo, &kstore).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].state.is_conflicted());
        let mut expected_targets = vec![c_ext.to_hex(), c_amend2.to_hex()];
        expected_targets.sort();
        assert_eq!(listed[0].conflicted_targets, expected_targets);

        // 3. Resolving the conflict via `move_bookmark` picking `c_amend2` clears the conflict.
        let resolved = move_bookmark(
            &mut repo, &kstore, "topic", &c_amend2, false, "dev", "default",
        )
        .unwrap();
        assert!(!resolved.state.is_conflicted());
        assert_eq!(
            resolved.target_oid.as_deref(),
            Some(c_amend2.to_hex().as_str())
        );
        assert_eq!(repo.refs().resolve("refs/heads/topic").unwrap(), c_amend2);
    }

    #[test]
    fn list_bookmarks_readonly_never_creates_kinetic_sidecar_when_disabled() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"hi\n"),
            )
            .unwrap();
        let mut flat = BTreeMap::new();
        flat.insert("a.txt".into(), (TreeMode::File, blob));
        let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();
        let commit = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree,
                        parents: vec![],
                        author: sig(),
                        committer: sig(),
                        gpgsig: None,
                        message: "init\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &commit, None)
            .unwrap();

        let listed = list_bookmarks_readonly(&repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "main");
        assert!(!kinetic_root(repo.common_dir()).exists());
    }

    #[test]
    fn reconcile_bookmarks_imports_external_git_branches_and_deletions() {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        let uid = ChangeUid::generate();
        let (c1, _) = make_commit(&mut repo, &kstore, vec![], b"one\n", "one\n", uid);

        // External Git creates `refs/heads/ext-branch`
        repo.refs_mut()
            .update("refs/heads/ext-branch", &c1, None)
            .unwrap();
        let r1 = reconcile_bookmarks_with_refs(&mut repo, &kstore, "dev", "default").unwrap();
        assert_eq!(r1.updated, vec!["ext-branch"]);
        let listed = list_bookmarks(&repo, &kstore).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            listed[0].change_uid.as_deref(),
            Some(uid.to_base32().as_str())
        );

        // External Git deletes `refs/heads/ext-branch`
        repo.refs_mut()
            .delete("refs/heads/ext-branch", Some(&c1))
            .unwrap();
        let r2 = reconcile_bookmarks_with_refs(&mut repo, &kstore, "dev", "default").unwrap();
        assert_eq!(r2.deleted, vec!["ext-branch"]);
        assert!(list_bookmarks(&repo, &kstore).unwrap().is_empty());

        // Suppress unused import warning on MutationCause if not directly referenced
        let _ = MutationCause::Amend;
    }
}
