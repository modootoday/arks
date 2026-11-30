//! Native `arks`-personality `K-Flow` CLI modules (`arks v2.0`).
//!
//! Strictly gated behind `Personality::Arks` so `ARKS_PERSONALITY=git` and
//! `ARKS_PERSONALITY=gh` remain 100% v1.x bit-for-bit regression-free.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.

pub mod absorb;
pub mod amend;
pub mod colocated;
pub mod compose;
pub mod conflict;
pub mod converge;
pub mod draft;
pub mod fabric;
pub mod history;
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

/// Returns true if `-h` or `--help` appears before any `--` argument separator.
pub fn wants_help_flag(args: &[String]) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        if a == "-h" || a == "--help" {
            return true;
        }
    }
    false
}

/// `arks init --kinetic` wrapper (OD-1: `arks init` keeps classic Git-compat default).
pub fn cmd_init_kinetic(args: &[String]) -> CliResult<()> {
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--kinetic")
        .cloned()
        .collect();
    crate::cmd::core::cmd_init(&filtered)?;

    // Determine target directory from positional args (if any), honoring `.git` gitfiles
    // (e.g. `--separate-git-dir`) via `Repository::discover`.
    let target_dir = find_init_dir(&filtered);
    let repo = if let Some(d) = target_dir {
        let p = Path::new(&d);
        Repository::discover(p)
            .or_else(|_| Repository::open(p))
            .map_err(|e| CliError::Msg(format!("kinetic enable failed: {e}")))?
    } else {
        open_repo()?
    };

    let kstore = KineticStore::open(repo.common_dir())
        .map_err(|e| CliError::Msg(format!("kinetic enable failed: {e}")))?;
    let ws = colocated::workspace_id_for_repo(&repo);
    let _ = kstore
        .reconcile_external_git(&repo, &ws)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let _ = colocated::configure_kinetic_hide_refs(&repo, true);
    let _ = colocated::configure_notes_rewrite_in_config(repo.common_dir());
    if repo
        .refs()
        .resolve(arks_kinetic::notes_history::HISTORY_NOTES_REF)
        .is_ok()
    {
        if let Ok(imp) =
            arks_kinetic::notes_history::import_kinetic_history_from_notes(&repo, &kstore)
        {
            if imp.imported > 0 {
                let _ = history::sync_imported_envelopes_into_view(&repo, &kstore);
            }
        }
    }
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

fn sanitize_identity_field(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '\r' | '\n' | '\0'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn default_actor() -> String {
    let raw = std::env::var("ARKS_ACTOR")
        .or_else(|_| std::env::var("GIT_AUTHOR_NAME"))
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "developer".to_string());
    sanitize_identity_field(&raw, "developer")
}

pub fn default_signature(repo: &Repository) -> Signature {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Ok(mut sig) = committer_signature() {
        sig.name = sanitize_identity_field(&sig.name, "developer");
        sig.email = sanitize_identity_field(&sig.email, "arks@local");
        return sig;
    }
    let name = std::env::var("GIT_COMMITTER_NAME")
        .or_else(|_| std::env::var("GIT_AUTHOR_NAME"))
        .ok()
        .or_else(|| cfg.get("user.name"))
        .unwrap_or_else(default_actor);
    let email = std::env::var("GIT_COMMITTER_EMAIL")
        .or_else(|_| std::env::var("GIT_AUTHOR_EMAIL"))
        .ok()
        .or_else(|| cfg.get("user.email"))
        .unwrap_or_else(|| "arks@local".to_string());
    Signature {
        name: sanitize_identity_field(&name, "developer"),
        email: sanitize_identity_field(&email, "arks@local"),
        timestamp: (arks_kinetic::atomic::now_ms() / 1000) as i64,
        timezone: "+0000".to_string(),
    }
}

pub fn load_snapshot_policy(repo: &Repository) -> SnapshotPolicy {
    let mut policy = SnapshotPolicy::default();
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(raw) = cfg.get("arks.snapshot.max-file-bytes") {
        if let Ok(v) = raw.trim().parse::<u64>() {
            policy.max_file_bytes = v;
        }
    }
    if let Some(raw) = cfg.get("arks.snapshot.secret-guard") {
        if raw.trim().eq_ignore_ascii_case("warn") {
            policy.secret_guard = arks_kinetic::SecretGuardMode::Warn;
        }
    }
    if let Some(raw) = cfg.get("core.filemode") {
        if raw.trim().eq_ignore_ascii_case("false") || raw.trim() == "0" {
            policy.respect_filemode = false;
        }
    }
    if let Some(raw) = cfg.get("core.symlinks") {
        if raw.trim().eq_ignore_ascii_case("false") || raw.trim() == "0" {
            policy.respect_symlinks = false;
        }
    }
    policy.autocrlf = cfg.autocrlf_to_lf();
    policy.emit_change_id_trailer = colocated::should_emit_change_id_trailer(repo);
    if let Ok(v) = std::env::var("ARKS_KINETIC_MAX_FILE_BYTES") {
        if let Ok(n) = v.trim().parse::<u64>() {
            policy.max_file_bytes = n;
        }
    }
    policy
}

/// Open repo + KineticStore ONLY if Kinetic Mode is already enabled (OD-1 read-only safety).
/// Never creates `.git/arks/kinetic/` on classic repositories.
pub fn open_kinetic_if_enabled(
    auto_snapshot: bool,
) -> CliResult<Option<(Repository, KineticStore, Option<SnapshotReport>)>> {
    let repo = open_repo()?;
    if !is_kinetic_enabled(repo.common_dir()) {
        return Ok(None);
    }
    drop(repo);
    open_kinetic_and_sync(auto_snapshot).map(Some)
}

/// Emit standard non-mutating notice when a read-only Kinetic command runs on a classic repo.
pub fn emit_kinetic_disabled_notice(command: &str, json_out: bool) -> CliResult<()> {
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "kinetic_enabled": false,
                "command": command,
                "hint": "Run `arks kinetic enable` (or `arks init --kinetic`) to opt in."
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Kinetic mode is not enabled in this repository (classic Git mode preserved).\n\
             Run `arks kinetic enable` to opt in before using `arks {command}`."
        );
    }
    Ok(())
}

/// Open repo + KineticStore, reconcile any external `git` mutations, and optionally
/// perform Guarded Auto-Snapshotting when Kinetic mode is active and `--at-op` is unset.
pub fn open_kinetic_and_sync(
    auto_snapshot: bool,
) -> CliResult<(Repository, KineticStore, Option<SnapshotReport>)> {
    let mut repo = open_repo()?;
    if current_at_op().is_some() {
        if auto_snapshot {
            colocated::reject_at_op_on_mutation("kinetic mutation")?;
        }
        let Some(kstore) = KineticStore::open_readonly(repo.common_dir())
            .map_err(|e| CliError::Msg(e.to_string()))?
        else {
            return Err(CliError::Msg(
                "Kinetic mode is not enabled in this repository; `--at-op` requires a K-Journal."
                    .into(),
            ));
        };
        return Ok((repo, kstore, None));
    }
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let ws = colocated::workspace_id_for_repo(&repo);
    let _ = kstore
        .reconcile_external_git(&repo, &ws)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let mut snap_report = None;
    if auto_snapshot && current_at_op().is_none() && is_kinetic_enabled(repo.common_dir()) {
        colocated::guard_no_modal_git_state(&repo)?;
        if let Ok(wt) = work_tree(&repo) {
            if wt.is_dir() {
                let pre_snap_wc = kstore
                    .journal()
                    .current_view()
                    .ok()
                    .and_then(|(_, v)| colocated::current_wc_oid_for_repo(&repo, &v));
                let policy = load_snapshot_policy(&repo);
                let sig = default_signature(&repo);
                let actor = default_actor();
                let report =
                    snapshot_working_copy(&mut repo, &kstore, &wt, &ws, &actor, sig, &policy)
                        .map_err(|e| CliError::Msg(e.to_string()))?;
                for ov in &report.oversized_skipped {
                    eprintln!(
                        "warning: [size-fence] skipped auto-tracking `{}` ({} bytes > {} byte limit); use `arks lfs track` or `.gitignore`",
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
                // If snapshotting amended an interior draft revision in place (`pre_wc` is NOT
                // a parent of `post_wc`), immediately restack its mutable descendants so sibling
                // branches and downstream commits stay parented on the updated working copy.
                if report.changed {
                    if let Ok(post_wc) = Oid::from_hex(&report.commit_oid) {
                        colocated::mirror_commit_history_note_best_effort(
                            &mut repo, &kstore, &post_wc,
                        );
                    }
                    if let (Some(pre_wc), Ok(post_wc)) =
                        (pre_snap_wc, Oid::from_hex(&report.commit_oid))
                    {
                        let is_in_place_amend = pre_wc != post_wc
                            && repo
                                .get_object(&post_wc)
                                .ok()
                                .and_then(|raw| Commit::decode(&raw.payload).ok())
                                .is_some_and(|c| !c.parents.contains(&pre_wc));
                        if is_in_place_amend {
                            let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
                            let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
                            let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|o| o.to_hex())
                                .collect();
                            let resolvers = arks_kinetic::ResolverRegistry::default();
                            let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
                            let (rewrites, _, restacked) = restack_mutable_descendants(
                                &mut repo,
                                &kstore,
                                &mut view,
                                &dag,
                                &mutable_set,
                                pre_wc,
                                post_wc,
                                &actor,
                                &resolvers,
                                emit_trailer,
                                Some(post_wc),
                            )?;
                            if restacked > 0 {
                                colocated::update_local_branches_pointing_at(
                                    &mut repo, &mut view, &rewrites,
                                )?;
                                kstore
                                    .journal()
                                    .commit_op(
                                        heads,
                                        &view,
                                        &actor,
                                        &ws,
                                        vec!["arks".into(), "snapshot".into()],
                                        format!(
                                            "auto-restack {restacked} descendant(s) after snapshot"
                                        ),
                                    )
                                    .map_err(|e| CliError::Msg(e.to_string()))?;
                            }
                        }
                    }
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
    ctx.workspace_id = colocated::workspace_id_for_repo(repo);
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
    current_wc_oid_for(view, default_workspace_id())
}

/// Current working-copy commit OID `@` for a specific workspace ID (per-worktree safe).
pub fn current_wc_oid_for(view: &RepoView, workspace_id: &str) -> Option<Oid> {
    view.workspaces
        .get(workspace_id)
        .and_then(|w| Oid::from_hex(&w.commit_oid).ok())
        .or_else(|| view.head_oid.as_deref().and_then(|h| Oid::from_hex(h).ok()))
}

/// Update `view.workspaces[workspace_id]` cleanly.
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
/// `prev_commit` that are no longer present in `target_commit`, preserving `160000`
/// submodule gitlinks without calling `get_object`, never touching `.git`).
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
                    for (old_path, (old_mode, _)) in &prev_files {
                        if !target_files.contains_key(old_path) {
                            if *old_mode == TreeMode::Gitlink {
                                continue;
                            }
                            let full = wt.join(old_path);
                            let _ = fs::remove_file(&full);
                            let mut cur_dir = full.parent();
                            while let Some(dir) = cur_dir {
                                if dir == wt || !dir.starts_with(&wt) {
                                    break;
                                }
                                if fs::remove_dir(dir).is_err() {
                                    break;
                                }
                                cur_dir = dir.parent();
                            }
                        }
                    }
                }
            }
        }
    }

    for (rel, (mode, blob_oid)) in &target_files {
        let full = wt.join(rel);
        if *mode == TreeMode::Gitlink {
            // Submodule commit lives in its own repository; ensure mount dir exists.
            if !full.exists() {
                let _ = fs::create_dir_all(&full);
            }
            continue;
        }
        if let Some(parent) = full.parent() {
            if parent.is_file() {
                let _ = fs::remove_file(parent);
            }
            fs::create_dir_all(parent)?;
        }
        if full.is_dir() && !full.is_symlink() {
            let _ = fs::remove_dir_all(&full);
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

/// Walk all mutable descendants of `root_oid` in strict topological parent-before-child
/// order across branching and diamond stacks (never visiting a child before any rewritten
/// parent in the mutable subgraph).
pub(crate) fn linear_mutable_descendants(
    dag: &KineticDag,
    root_oid: &Oid,
    mutable_set: &BTreeSet<String>,
) -> Vec<Oid> {
    let root_hex = root_oid.to_hex();
    let mut reachable: BTreeSet<String> = BTreeSet::new();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back(root_hex.clone());
    while let Some(cur) = queue.pop_front() {
        for kid in dag.children_of(&cur) {
            if mutable_set.contains(&kid) && kid != root_hex && reachable.insert(kid.clone()) {
                queue.push_back(kid);
            }
        }
    }
    if reachable.is_empty() {
        return Vec::new();
    }

    // Kahn's topological sort over `reachable` so every rewritten parent precedes every child
    // even across uneven diamond DAGs.
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for h in &reachable {
        in_degree.insert(h.clone(), 0);
    }
    for h in &reachable {
        if let Some(node) = dag.node(h) {
            for &p_idx in &node.parents {
                if let Some(p_node) = dag.nodes.get(p_idx as usize) {
                    if reachable.contains(&p_node.oid) {
                        *in_degree.entry(h.clone()).or_insert(0) += 1;
                        adj.entry(p_node.oid.clone()).or_default().push(h.clone());
                    }
                }
            }
        }
    }

    let mut ready: BTreeSet<(u32, String)> = BTreeSet::new();
    for (h, &deg) in &in_degree {
        if deg == 0 {
            let generation = dag.node(h).map(|n| n.generation).unwrap_or(0);
            ready.insert((generation, h.clone()));
        }
    }

    let mut ordered_hex: Vec<String> = Vec::with_capacity(reachable.len());
    while let Some((_, cur)) = ready.pop_first() {
        ordered_hex.push(cur.clone());
        if let Some(kids) = adj.get(&cur) {
            for kid in kids {
                if let Some(deg) = in_degree.get_mut(kid) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        let generation = dag.node(kid).map(|n| n.generation).unwrap_or(0);
                        ready.insert((generation, kid.clone()));
                    }
                }
            }
        }
    }
    // Defensive fallback if any node remained (e.g., synthetic test graph).
    if ordered_hex.len() < reachable.len() {
        let seen: BTreeSet<&String> = ordered_hex.iter().collect();
        let mut rem: Vec<String> = reachable
            .iter()
            .filter(|h| !seen.contains(h))
            .cloned()
            .collect();
        rem.sort_by_key(|h| (dag.node(h).map(|n| n.generation).unwrap_or(0), h.clone()));
        ordered_hex.extend(rem);
    }

    ordered_hex
        .into_iter()
        .filter_map(|h| Oid::from_hex(&h).ok())
        .collect()
}

pub(crate) type RestackOutcome = (Vec<(Oid, Oid)>, Option<Oid>, usize);

/// Restack all mutable descendants of `root_old -> root_new` across linear, branching,
/// and diamond stacks by looking up each descendant's true rewritten parent in a map
/// (never chaining sibling branches onto each other).
#[allow(clippy::too_many_arguments)]
pub(crate) fn restack_mutable_descendants(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    dag: &KineticDag,
    mutable_set: &BTreeSet<String>,
    root_old: Oid,
    root_new: Oid,
    actor: &str,
    resolvers: &arks_kinetic::ResolverRegistry,
    emit_trailer: bool,
    wc_oid: Option<Oid>,
) -> CliResult<RestackOutcome> {
    let descs = linear_mutable_descendants(dag, &root_old, mutable_set);
    let mut rewritten_map: std::collections::HashMap<Oid, Oid> = std::collections::HashMap::new();
    rewritten_map.insert(root_old, root_new);
    let mut rewrites = vec![(root_old, root_new)];
    let mut new_wc = if wc_oid == Some(root_old) {
        Some(root_new)
    } else {
        wc_oid
    };
    let mut restacked = 0usize;

    for desc in descs {
        let desc_commit = Commit::decode(&repo.get_object(&desc)?.payload)?;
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
        let (rebased, renv, _) = kstore
            .rebase_commit_algebraic(
                repo,
                &desc,
                &old_parent,
                &new_parent,
                actor,
                arks_kinetic::MutationCause::Restack,
                arks_kinetic::SameChangePolicy::Accept,
                resolvers,
                emit_trailer,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(repo, &rebased)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        colocated::mirror_commit_history_note_best_effort(repo, kstore, &rebased);
        view.record_change_commit(
            &renv.change_uid.to_base32(),
            &rebased.to_hex(),
            Some(&desc.to_hex()),
        );
        if view.visible_heads.remove(&desc.to_hex()) {
            view.visible_heads.insert(rebased.to_hex());
        }
        rewritten_map.insert(desc, rebased);
        rewrites.push((desc, rebased));
        if wc_oid == Some(desc) {
            new_wc = Some(rebased);
        }
        restacked += 1;
    }

    Ok((rewrites, new_wc, restacked))
}

/// Return true if `args` contains an explicit revision argument BEFORE `--`
/// (ignoring option values like `-n 5`, `--max-count 3`, `--grep foo`, and pathspecs after `--`).
fn has_explicit_rev_before_double_dash(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            // Everything after `--` is a pathspec, never a revision.
            return false;
        }
        if a.starts_with('-') {
            if !a.contains('=')
                && matches!(
                    a,
                    "-n" | "--max-count"
                        | "--skip"
                        | "--since"
                        | "--after"
                        | "--until"
                        | "--before"
                        | "--author"
                        | "--committer"
                        | "--grep"
                        | "--format"
                        | "--pretty"
                        | "--date"
                        | "--decorate"
                        | "--color"
                        | "--diff-filter"
                        | "-S"
                        | "-G"
                        | "-U"
                        | "--unified"
                        | "-L"
                        | "-O"
                        | "--abbrev"
                        | "--output"
                        | "--src-prefix"
                        | "--dst-prefix"
                        | "--relative"
                        | "--word-diff"
                        | "--word-diff-regex"
                )
            {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        return true;
    }
    false
}

/// Execute classic read-only Git queries (`log`, `show`, `diff`, `status`) against a
/// historical `K-Journal` operation snapshot (`--at-op <op>`) without mutating disk.
pub fn dispatch_at_op_classic(cmd: &str, args: &[String], at_op: &str) -> CliResult<()> {
    let repo = open_repo()?;
    let Some(kstore) =
        KineticStore::open_readonly(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?
    else {
        return Err(CliError::Msg(
            "Kinetic mode is not enabled in this repository; `--at-op` requires a K-Journal."
                .into(),
        ));
    };
    let (op, view) = kstore
        .journal()
        .load_at_op(at_op)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let ws = colocated::workspace_id_for_repo(&repo);
    let target_oid = current_wc_oid_for(&view, &ws).ok_or_else(|| {
        CliError::Msg(format!(
            "operation `{}` has no recorded working-copy or HEAD revision",
            op.op_id
        ))
    })?;
    let target_hex = target_oid.to_hex();

    match cmd {
        "log" => {
            let has_explicit_rev = has_explicit_rev_before_double_dash(args);
            let mut forwarded = args.to_vec();
            if !has_explicit_rev {
                if let Some(pos) = forwarded.iter().position(|a| a == "--") {
                    forwarded.insert(pos, target_hex);
                } else {
                    forwarded.push(target_hex);
                }
            }
            crate::cmd::log_cmd::cmd_log(&forwarded)
        }
        "show" => {
            let has_explicit_rev = has_explicit_rev_before_double_dash(args);
            let mut forwarded = args.to_vec();
            if !has_explicit_rev {
                if let Some(pos) = forwarded.iter().position(|a| a == "--") {
                    forwarded.insert(pos, target_hex);
                } else {
                    forwarded.push(target_hex);
                }
            }
            crate::cmd::log_cmd::cmd_show(&forwarded)
        }
        "diff" => {
            let has_explicit_rev = has_explicit_rev_before_double_dash(args);
            let mut forwarded = args.to_vec();
            if !has_explicit_rev {
                let raw = repo.get_object(&target_oid)?;
                let c = Commit::decode(&raw.payload)?;
                let mut rev_args = Vec::new();
                if let Some(parent) = c.parents.first() {
                    rev_args.push(parent.to_hex());
                    rev_args.push(target_hex);
                } else {
                    // Empty root tree vs target commit.
                    let empty_oid = match repo.object_format() {
                        arks_hash::ObjectFormat::Sha1 => {
                            "4b825dc642cb6eb9a060e54bf8d69288fbee4904".to_string()
                        }
                        arks_hash::ObjectFormat::Sha256 => {
                            "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
                                .to_string()
                        }
                    };
                    rev_args.push(empty_oid);
                    rev_args.push(target_hex);
                }
                if let Some(pos) = forwarded.iter().position(|a| a == "--") {
                    for (idx, r) in rev_args.into_iter().enumerate() {
                        forwarded.insert(pos + idx, r);
                    }
                } else {
                    forwarded.extend(rev_args);
                }
            }
            crate::cmd::diff_cmd::cmd_diff(&forwarded)
        }
        "status" => {
            let json_out = args.iter().any(|a| a == "--json");
            let porcelain = args
                .iter()
                .any(|a| a == "--porcelain" || a == "-s" || a == "--short");
            let raw = repo.get_object(&target_oid)?;
            let c = Commit::decode(&raw.payload)?;
            let subj = commit_subject(&c.message);
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "at_op": op.op_id,
                        "description": op.description,
                        "workspace": ws,
                        "commit_oid": target_hex,
                        "subject": subj,
                        "head_ref": view.head_ref,
                        "refs_count": view.refs.len()
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else if porcelain {
                println!(
                    "## {} (at-op {})",
                    &target_hex[..8.min(target_hex.len())],
                    &op.op_id[..12.min(op.op_id.len())]
                );
            } else {
                println!(
                    "Historical snapshot at op {} ({})",
                    &op.op_id[..12.min(op.op_id.len())],
                    op.description
                );
                println!("Working copy (@): {}  {}", &target_hex[..8], subj);
                if let Some(ref hr) = view.head_ref {
                    println!("Recorded HEAD: {hr}");
                }
                println!("Tracked refs: {}", view.refs.len());
            }
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "`--at-op` is not supported for `{other}`"
        ))),
    }
}
