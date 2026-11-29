//! Native `arks`-personality `K-Flow` CLI modules (`arks v2.0`).
//!
//! Strictly gated behind `Personality::Arks` so `ARKS_PERSONALITY=git` and
//! `ARKS_PERSONALITY=gh` remain 100% v1.x bit-for-bit regression-free.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.

pub mod absorb;
pub mod amend;
pub mod compose;
pub mod conflict;
pub mod converge;
pub mod draft;
pub mod fabric;
pub mod mode;
pub mod push_onto;
pub mod revset_cmd;
pub mod sandbox;
pub mod sl;
pub mod split_fold;
pub mod stack;
pub mod swarm;
pub mod ui;
pub mod undo_op;
pub mod ws;

use crate::cmd::shared::committer_signature;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_kinetic::{
    KineticDag, KineticStore, RepoView, SnapshotPolicy, SnapshotReport, WorkspaceView,
    is_kinetic_enabled, snapshot_working_copy,
};
use arks_lease::IntentLeaseStore;
use arks_object::{Commit, ObjectKind, Signature, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_revset::{RevsetContext, evaluate};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

static AT_OP_OVERRIDE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

pub fn set_at_op_override(op_prefix: Option<String>) {
    let lock = AT_OP_OVERRIDE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = op_prefix;
    }
}

pub fn current_at_op() -> Option<String> {
    let lock = AT_OP_OVERRIDE.get_or_init(|| Mutex::new(None));
    lock.lock().ok().and_then(|g| g.clone())
}

/// Returns true for all Kinetic top-level verbs (native `arks` personality only).
pub fn is_kinetic_leaf(cmd: &str) -> bool {
    matches!(
        cmd,
        "kinetic"
            | "sl"
            | "draft"
            | "next"
            | "prev"
            | "amend"
            | "absorb"
            | "split"
            | "fold"
            | "compose"
            | "converge"
            | "undo"
            | "redo"
            | "op"
            | "conflict"
            | "revset"
            | "ws"
            | "fabric"
            | "stack"
            | "ui"
            | "sandbox"
            | "swarm"
    )
}

/// Dispatch a Kinetic verb under `Personality::Arks`.
pub fn dispatch_kinetic(cmd: &str, args: &[String]) -> CliResult<()> {
    match cmd {
        "kinetic" => mode::cmd_kinetic(args),
        "sl" => sl::cmd_sl(args),
        "draft" => draft::cmd_draft(args),
        "next" => draft::cmd_next(args),
        "prev" => draft::cmd_prev(args),
        "amend" => amend::cmd_amend(args),
        "absorb" => absorb::cmd_absorb(args),
        "split" => split_fold::cmd_split(args),
        "fold" => split_fold::cmd_fold(args),
        "compose" => compose::cmd_compose(args),
        "converge" => converge::cmd_converge(args),
        "undo" => undo_op::cmd_undo(args),
        "redo" => undo_op::cmd_redo(args),
        "op" => undo_op::cmd_op(args),
        "conflict" => conflict::cmd_conflict(args),
        "revset" => revset_cmd::cmd_revset(args),
        "ws" => ws::cmd_ws(args),
        "fabric" => fabric::cmd_fabric(args),
        "stack" => stack::cmd_stack(args),
        "ui" => ui::cmd_ui(args),
        "sandbox" => sandbox::cmd_sandbox(args),
        "swarm" => swarm::cmd_swarm(args),
        other => Err(CliError::Usage(format!(
            "unknown kinetic command `{other}`"
        ))),
    }
}

/// `arks init --kinetic` wrapper (OD-1: `arks init` keeps classic Git-compat default).
pub fn cmd_init_kinetic(args: &[String]) -> CliResult<()> {
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--kinetic")
        .cloned()
        .collect();
    crate::cmd::core::cmd_init(&filtered)?;

    // Determine target directory from positional args (if any).
    let target_dir = find_init_dir(&filtered);
    let git_dir = if let Some(d) = target_dir {
        let p = Path::new(&d);
        if p.join(".git").exists() {
            p.join(".git")
        } else {
            p.to_path_buf()
        }
    } else {
        open_repo()?.common_dir().to_path_buf()
    };

    let repo = Repository::open(&git_dir)?;
    let kstore = KineticStore::open(repo.common_dir())
        .map_err(|e| CliError::Msg(format!("kinetic enable failed: {e}")))?;
    let _ = kstore
        .reconcile_external_git(&repo, default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    println!("Kinetic mode enabled in {}", repo.common_dir().display());
    Ok(())
}

fn find_init_dir(args: &[String]) -> Option<String> {
    let mut skip_next = false;
    for a in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(
            a.as_str(),
            "-b" | "--initial-branch" | "--template" | "--separate-git-dir" | "--object-format"
        ) {
            skip_next = true;
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        return Some(a.clone());
    }
    None
}

pub fn default_workspace_id() -> &'static str {
    "default"
}

pub fn default_actor() -> String {
    std::env::var("ARKS_ACTOR")
        .or_else(|_| std::env::var("GIT_AUTHOR_NAME"))
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "developer".to_string())
}

pub fn default_signature(_repo: &Repository) -> Signature {
    committer_signature().unwrap_or_else(|_| Signature {
        name: default_actor(),
        email: "arks@local".to_string(),
        timestamp: (arks_kinetic::atomic::now_ms() / 1000) as i64,
        timezone: "+0000".to_string(),
    })
}

pub fn load_snapshot_policy(repo: &Repository) -> SnapshotPolicy {
    let mut policy = SnapshotPolicy::default();
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(raw) = cfg.get("kinetic.snapshot.max-file-bytes") {
        if let Ok(v) = raw.trim().parse::<u64>() {
            policy.max_file_bytes = v;
        }
    }
    if let Some(raw) = cfg.get("kinetic.snapshot.secret-guard") {
        if raw.trim().eq_ignore_ascii_case("warn") {
            policy.secret_guard = arks_kinetic::SecretGuardMode::Warn;
        }
    }
    if let Ok(v) = std::env::var("ARKS_KINETIC_MAX_FILE_BYTES") {
        if let Ok(n) = v.trim().parse::<u64>() {
            policy.max_file_bytes = n;
        }
    }
    policy
}

/// Open repo + KineticStore, reconcile any external `git` mutations, and optionally
/// perform Guarded Auto-Snapshotting when Kinetic mode is active and `--at-op` is unset.
pub fn open_kinetic_and_sync(
    auto_snapshot: bool,
) -> CliResult<(Repository, KineticStore, Option<SnapshotReport>)> {
    let mut repo = open_repo()?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let ws = default_workspace_id();
    let _ = kstore
        .reconcile_external_git(&repo, ws)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut snap_report = None;
    if auto_snapshot && current_at_op().is_none() && is_kinetic_enabled(repo.common_dir()) {
        if let Ok(wt) = work_tree(&repo) {
            if wt.is_dir() {
                let policy = load_snapshot_policy(&repo);
                let sig = default_signature(&repo);
                let report = snapshot_working_copy(
                    &mut repo,
                    &kstore,
                    &wt,
                    ws,
                    &default_actor(),
                    sig,
                    &policy,
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;
                for ov in &report.oversized_skipped {
                    eprintln!(
                        "warning: [size-fence] skipped auto-tracking `{}` ({} bytes > {} byte limit); use `arks track` or `.gitignore`",
                        ov.path, ov.bytes, ov.limit_bytes
                    );
                }
                for sec in &report.secret_findings {
                    eprintln!(
                        "warning: [secret-quarantine] {} `{}` (rule: {})",
                        if sec.blocked { "blocked" } else { "flagged" },
                        sec.path,
                        sec.rule
                    );
                }
                snap_report = Some(report);
            }
        }
    }
    Ok((repo, kstore, snap_report))
}

/// Load the active (or `--at-op` historical) `RepoView` and build the `KineticDag`
/// covering all visible heads, refs, and workspaces in that view.
pub fn load_view_and_dag(
    repo: &Repository,
    kstore: &KineticStore,
) -> CliResult<(Vec<String>, RepoView, KineticDag)> {
    let (heads, view) = if let Some(at_op) = current_at_op() {
        let (op, view) = kstore
            .journal()
            .load_at_op(&at_op)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        (vec![op.op_id], view)
    } else {
        kstore
            .journal()
            .current_view()
            .map_err(|e| CliError::Msg(e.to_string()))?
    };

    let mut tip_hexes: BTreeSet<String> = BTreeSet::new();
    for state in view.refs.values() {
        for t in state.targets() {
            tip_hexes.insert(t.to_string());
        }
    }
    for ws in view.workspaces.values() {
        tip_hexes.insert(ws.commit_oid.clone());
    }
    for oids in view.change_index.values() {
        for h in oids {
            tip_hexes.insert(h.clone());
        }
    }
    for h in &view.visible_heads {
        tip_hexes.insert(h.clone());
    }
    if let Some(ref h) = view.head_oid {
        tip_hexes.insert(h.clone());
    }

    let tips_vec: Vec<Oid> = tip_hexes
        .into_iter()
        .filter_map(|h| Oid::from_hex(&h).ok())
        .collect();
    let dag =
        KineticDag::build_from_repo(repo, &tips_vec).map_err(|e| CliError::Msg(e.to_string()))?;
    Ok((heads, view, dag))
}

/// Build a `RevsetContext` populated with local author and active `arks-lease v2` leases.
pub fn build_revset_ctx<'a>(
    repo: &'a Repository,
    kstore: &'a KineticStore,
    dag: &'a KineticDag,
    view: &'a RepoView,
) -> RevsetContext<'a> {
    let mut ctx = RevsetContext::new(repo, kstore, dag, view);
    ctx.workspace_id = default_workspace_id().to_string();
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    ctx.me_author = cfg
        .get("user.email")
        .or_else(|| cfg.get("user.name"))
        .or_else(|| std::env::var("GIT_AUTHOR_EMAIL").ok())
        .or_else(|| std::env::var("GIT_AUTHOR_NAME").ok());
    if let Ok(store) = IntentLeaseStore::open(repo.common_dir()) {
        ctx.active_leased_changes = store.active_leased_changes();
    }
    ctx
}

/// Resolve a revset expression expecting exactly one commit OID.
pub fn resolve_single_rev(
    expr: &str,
    repo: &Repository,
    kstore: &KineticStore,
    dag: &KineticDag,
    view: &RepoView,
) -> CliResult<Oid> {
    let ctx = build_revset_ctx(repo, kstore, dag, view);
    let matches = evaluate(expr, &ctx).map_err(|e| CliError::Msg(e.to_string()))?;
    match matches.len() {
        0 => Err(CliError::Msg(format!(
            "revset `{expr}` matched 0 revisions"
        ))),
        1 => Ok(matches[0]),
        n => Err(CliError::Msg(format!(
            "revset `{expr}` matched {n} revisions; expected 1"
        ))),
    }
}

/// Current working-copy commit OID `@` for `default` workspace.
pub fn current_wc_oid(view: &RepoView) -> Option<Oid> {
    view.workspaces
        .get(default_workspace_id())
        .and_then(|w| Oid::from_hex(&w.commit_oid).ok())
        .or_else(|| view.head_oid.as_deref().and_then(|h| Oid::from_hex(h).ok()))
}

/// Update `view.workspaces[default]` cleanly.
pub fn set_workspace_head(
    view: &mut RepoView,
    workspace_id: &str,
    commit_oid: &Oid,
    change_uid: Option<String>,
) {
    view.workspaces.insert(
        workspace_id.to_string(),
        WorkspaceView {
            workspace_id: workspace_id.to_string(),
            commit_oid: commit_oid.to_hex(),
            change_uid,
        },
    );
}

/// Materialize a commit's Git tree cleanly into `work_tree` (removing files from
/// `prev_commit` that are no longer present in `target_commit`, never touching `.git`).
pub fn materialize_commit_to_worktree(
    repo: &Repository,
    target_commit: &Oid,
    prev_commit: Option<&Oid>,
) -> CliResult<()> {
    let Ok(wt) = work_tree(repo) else {
        return Ok(());
    };
    if !wt.is_dir() {
        return Ok(());
    }
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };

    let target_raw = repo.get_object(target_commit)?;
    let target_c = Commit::decode(&target_raw.payload)?;
    let target_files = flatten_tree_local(repo, oid_kind, target_c.tree)?;

    if let Some(prev) = prev_commit {
        if let Ok(prev_raw) = repo.get_object(prev) {
            if let Ok(prev_c) = Commit::decode(&prev_raw.payload) {
                if let Ok(prev_files) = flatten_tree_local(repo, oid_kind, prev_c.tree) {
                    for old_path in prev_files.keys() {
                        if !target_files.contains_key(old_path) {
                            let full = wt.join(old_path);
                            let _ = fs::remove_file(&full);
                        }
                    }
                }
            }
        }
    }

    for (rel, (mode, blob_oid)) in &target_files {
        let full = wt.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        let payload = repo.get_object(blob_oid)?.payload;
        if *mode == TreeMode::Symlink {
            let _ = fs::remove_file(&full);
            #[cfg(unix)]
            {
                let target_str = String::from_utf8_lossy(&payload);
                std::os::unix::fs::symlink(target_str.as_ref(), &full)?;
            }
            #[cfg(not(unix))]
            {
                fs::write(&full, &payload)?;
            }
        } else {
            fs::write(&full, &payload)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perm = if *mode == TreeMode::Executable {
                    0o755
                } else {
                    0o644
                };
                let _ = fs::set_permissions(&full, fs::Permissions::from_mode(perm));
            }
        }
    }
    Ok(())
}

pub(crate) fn flatten_tree_local(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
) -> CliResult<BTreeMap<String, (TreeMode, Oid)>> {
    let mut out = BTreeMap::new();
    flatten_rec(repo, oid_kind, tree_oid, "", &mut out)?;
    Ok(out)
}

fn flatten_rec(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<()> {
    let raw = repo.get_object(&tree_oid)?;
    if raw.kind != ObjectKind::Tree {
        return Ok(());
    }
    let tree = Tree::decode(&raw.payload, oid_kind)?;
    for entry in tree.entries {
        let full = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if entry.mode.is_tree() {
            flatten_rec(repo, oid_kind, entry.oid, &full, out)?;
        } else {
            out.insert(full, (entry.mode, entry.oid));
        }
    }
    Ok(())
}

/// Extract first subject line of a commit message.
pub(crate) fn commit_subject(message: &str) -> String {
    message
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("(no description)")
        .trim()
        .to_string()
}

/// Walk mutable linear descendants of `root_oid` (single-child linear chain up to stack head).
pub(crate) fn linear_mutable_descendants(
    dag: &KineticDag,
    root_oid: &Oid,
    mutable_set: &BTreeSet<String>,
) -> Vec<Oid> {
    let mut out = Vec::new();
    let mut cur = root_oid.to_hex();
    let mut seen = BTreeSet::new();
    seen.insert(cur.clone());
    loop {
        let mut kids: Vec<String> = dag
            .children_of(&cur)
            .into_iter()
            .filter(|c| mutable_set.contains(c) && !seen.contains(c))
            .collect();
        kids.sort();
        if let Some(next_hex) = kids.into_iter().next() {
            seen.insert(next_hex.clone());
            if let Ok(oid) = Oid::from_hex(&next_hex) {
                out.push(oid);
            }
            cur = next_hex;
        } else {
            break;
        }
    }
    out
}
