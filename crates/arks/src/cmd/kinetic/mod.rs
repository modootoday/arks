//! Native `arks`-personality `K-Flow` CLI modules (`arks v2.0`).
//!
//! Strictly gated behind `Personality::Arks` so `ARKS_PERSONALITY=git` and
//! `ARKS_PERSONALITY=gh` remain 100% v1.x bit-for-bit regression-free.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.

pub mod absorb;
pub mod amend;
pub mod bookmark;
pub mod colocated;
pub mod compose;
pub mod conflict;
pub mod converge;
pub mod draft;
pub mod fabric;
pub mod git_verb_journal;
pub mod history;
pub mod lane;
pub mod lane_rev;
pub mod mode;
pub mod push_onto;
pub mod revset_cmd;
pub mod sandbox;
pub mod sandbox_confinement;
pub mod sl;
pub mod split_fold;
pub mod stack;
pub mod swarm;
pub mod tui;
pub mod ui;
pub mod undo_op;
pub mod user_staging;
pub mod ws;
pub(crate) mod ws_add_rules;
mod ws_changes;
pub(crate) mod ws_directory;
pub(crate) mod ws_submodules;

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
        // A fatal setup error from discovery is git's fatal, not a reason to retry the
        // path as a git directory.
        match Repository::discover(p) {
            Err(arks_repo::RepoError::Fatal(m)) => return Err(CliError::fatal(m)),
            Err(_) => Repository::open(p),
            found => found,
        }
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
    colocated::ensure_kinetic_repo_config(&repo);
    if repo
        .refs()
        .resolve(arks_kinetic::notes_history::HISTORY_NOTES_REF)
        .is_ok()
        && let Ok(imp) =
            arks_kinetic::notes_history::import_kinetic_history_from_notes(&repo, &kstore)
        && imp.imported > 0
    {
        let _ = history::sync_imported_envelopes_into_view(&repo, &kstore);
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

/// Reject every argument a verb does not declare: an unknown flag (so that
/// `--dry-run` is never read as "run it"), or more positionals than `max_positional` (#983).
pub fn reject_undeclared_args(
    verb: &str,
    args: &[String],
    flags: &[&str],
    max_positional: usize,
) -> CliResult<()> {
    let mut positional = 0usize;
    for arg in args {
        let known = if arg.starts_with('-') && arg.len() > 1 {
            flags.contains(&arg.as_str())
        } else {
            positional += 1;
            positional <= max_positional
        };
        if !known {
            return Err(CliError::Usage(format!(
                "unexpected argument `{arg}` for `arks {verb}`"
            )));
        }
    }
    Ok(())
}

pub fn default_actor() -> String {
    let raw = std::env::var("ARKS_ACTOR")
        .or_else(|_| std::env::var("GIT_AUTHOR_NAME"))
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "developer".to_string());
    sanitize_identity_field(&raw, "developer")
}

pub fn default_author_signature(repo: &Repository) -> Signature {
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    if let Ok(mut sig) = crate::cmd::shared::commit_signature() {
        sig.name = sanitize_identity_field(&sig.name, "developer");
        sig.email = sanitize_identity_field(&sig.email, "arks@local");
        return sig;
    }
    let name = std::env::var("GIT_AUTHOR_NAME")
        .or_else(|_| std::env::var("GIT_COMMITTER_NAME"))
        .ok()
        .or_else(|| cfg.get("user.name"))
        .unwrap_or_else(default_actor);
    let email = std::env::var("GIT_AUTHOR_EMAIL")
        .or_else(|_| std::env::var("GIT_COMMITTER_EMAIL"))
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

pub fn default_signature(repo: &Repository) -> Signature {
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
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
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    if let Some(raw) = cfg.get("arks.snapshot.max-file-bytes")
        && let Ok(v) = raw.trim().parse::<u64>()
    {
        policy.max_file_bytes = v;
    }
    if let Some(raw) = cfg.get("arks.snapshot.secret-guard")
        && raw.trim().eq_ignore_ascii_case("warn")
    {
        policy.secret_guard = arks_kinetic::SecretGuardMode::Warn;
    }
    if let Some(raw) = cfg.get("core.filemode")
        && (raw.trim().eq_ignore_ascii_case("false") || raw.trim() == "0")
    {
        policy.respect_filemode = false;
    }
    if let Some(raw) = cfg.get("core.symlinks")
        && (raw.trim().eq_ignore_ascii_case("false") || raw.trim() == "0")
    {
        policy.respect_symlinks = false;
    }
    policy.autocrlf = cfg.autocrlf_to_lf();
    policy.emit_change_id_trailer = colocated::should_emit_change_id_trailer(repo);
    if let Ok(v) = std::env::var("ARKS_KINETIC_MAX_FILE_BYTES")
        && let Ok(n) = v.trim().parse::<u64>()
    {
        policy.max_file_bytes = n;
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
    arks_kinetic::note_index(&repo.index_path());
    let was_enabled = is_kinetic_enabled(repo.common_dir());
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let ws = colocated::workspace_id_for_repo(&repo);
    let _ = kstore
        .reconcile_external_git(&repo, &ws)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if !was_enabled {
        colocated::ensure_kinetic_repo_config(&repo);
    }

    let mut snap_report = None;
    if auto_snapshot && current_at_op().is_none() && is_kinetic_enabled(repo.common_dir()) {
        colocated::guard_no_modal_git_state(&repo)?;
        if let Ok(wt) = work_tree(&repo)
            && wt.is_dir()
        {
            let pre_snap_wc = kstore
                .journal()
                .current_view()
                .ok()
                .and_then(|(_, v)| colocated::current_wc_oid_for_repo(&repo, &v));
            let policy = load_snapshot_policy(&repo);
            let sig = default_signature(&repo);
            let actor = default_actor();
            let report = snapshot_working_copy(&mut repo, &kstore, &wt, &ws, &actor, sig, &policy)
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
                    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &post_wc);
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
                        if let Ok(post_env) = kstore.get_or_synth_envelope(&repo, &post_wc) {
                            let _ = arks_kinetic::advance_bookmarks_for_change_rewrite(
                                &mut repo,
                                &kstore,
                                post_env.change_uid,
                                &pre_wc,
                                &post_wc,
                                &actor,
                                &ws,
                            );
                        }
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
                            apply_bookmarks_after_rewrites_in_view(
                                &mut repo, &kstore, &mut view, &rewrites,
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
    Ok((repo, kstore, snap_report))
}

/// Load the active (or `--at-op` historical) `RepoView` and build the `KineticDag`
/// covering all visible heads, refs, and workspaces in that view.
pub fn load_view_and_dag(
    repo: &Repository,
    kstore: &KineticStore,
) -> CliResult<(Vec<String>, RepoView, KineticDag)> {
    load_view_and_dag_inner(repo, kstore, true)
}

/// Strictly read-only variant of [`load_view_and_dag`] that NEVER writes `index.bin`
/// or modifies `.git/arks/kinetic/dag/` (used by `arks kinetic status`).
pub fn load_view_and_dag_readonly(
    repo: &Repository,
    kstore: &KineticStore,
) -> CliResult<(Vec<String>, RepoView, KineticDag)> {
    load_view_and_dag_inner(repo, kstore, false)
}

fn load_view_and_dag_inner(
    repo: &Repository,
    kstore: &KineticStore,
    allow_persist: bool,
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
    load_dag_for_tips(repo, &tips_vec, allow_persist).map(|dag| (heads, view, dag))
}

fn load_dag_for_tips(
    repo: &Repository,
    tips_vec: &[Oid],
    allow_persist: bool,
) -> CliResult<KineticDag> {
    let dag_dir_path = arks_kinetic::dag_dir(repo.common_dir());
    let has_bin = dag_dir_path.join("index.bin").is_file();
    let has_json = dag_dir_path.join("index.json").is_file();
    let has_persisted = has_bin || has_json;

    let (mut dag, mut dag_changed) = if has_persisted {
        match KineticDag::load(repo.common_dir()) {
            Ok(Some(mut loaded)) if loaded.verify_integrity().is_ok() => {
                let added = loaded
                    .update_incremental(repo, tips_vec, false)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                (loaded, added > 0)
            }
            _ => {
                let rebuilt = KineticDag::build_from_repo_with_bloom(repo, tips_vec, false)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                (rebuilt, true)
            }
        }
    } else {
        let built = KineticDag::build_from_repo_with_bloom(repo, tips_vec, false)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        (built, true)
    };

    // Restrict the active DAG to commits reachable from `tips_vec` in RAM (preserving
    // precomputed generations and changed-path Bloom filters) so abandoned/amended
    // commits or future `--at-op` commits never leak into revset queries.
    if prune_dag_to_tips(&mut dag, tips_vec) {
        dag_changed = true;
    }

    if allow_persist
        && current_at_op().is_none()
        && is_kinetic_enabled(repo.common_dir())
        && (dag_changed || !has_bin)
    {
        let _ = dag.save(repo.common_dir());
    }
    Ok(dag)
}

/// Restrict `dag` in memory to commits reachable from `tips` while preserving all
/// precomputed `generation`, `has_merge_ancestor`, and `changed_paths` Bloom filters
/// without re-reading Git trees from `.git/objects/`.
///
/// Returns `true` if any unreachable nodes were removed.
fn prune_dag_to_tips(dag: &mut KineticDag, tips: &[Oid]) -> bool {
    let n = dag.nodes.len();
    if n == 0 {
        return false;
    }
    let mut reachable = vec![false; n];
    let mut stack: Vec<usize> = Vec::with_capacity(tips.len());
    let mut reachable_count = 0usize;

    for tip in tips {
        if let Some(idx) = dag.index_of(&tip.to_hex()) {
            let u = idx as usize;
            if let Some(flag) = reachable.get_mut(u)
                && !*flag
            {
                *flag = true;
                reachable_count += 1;
                stack.push(u);
            }
        }
    }

    while let Some(u) = stack.pop() {
        let Some(node) = dag.nodes.get(u) else {
            continue;
        };
        for &p in &node.parents {
            let pu = p as usize;
            if let Some(flag) = reachable.get_mut(pu)
                && !*flag
            {
                *flag = true;
                reachable_count += 1;
                stack.push(pu);
            }
        }
    }

    if reachable_count == n {
        return false;
    }

    let mut old_to_new = vec![u32::MAX; n];
    let mut next_idx = 0u32;
    for (old_idx, &keep) in reachable.iter().enumerate() {
        if keep {
            old_to_new[old_idx] = next_idx;
            next_idx = next_idx.saturating_add(1);
        }
    }

    let old_nodes = std::mem::take(&mut dag.nodes);
    let mut kept_nodes = Vec::with_capacity(reachable_count);
    for (old_idx, mut node) in old_nodes.into_iter().enumerate() {
        if !reachable[old_idx] {
            continue;
        }
        node.parents = node
            .parents
            .into_iter()
            .filter_map(|p| {
                old_to_new
                    .get(p as usize)
                    .copied()
                    .filter(|&np| np != u32::MAX)
            })
            .collect();
        kept_nodes.push(node);
    }
    dag.nodes = kept_nodes;
    dag.rebuild_derived_indexes();
    true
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
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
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

/// Evaluate a Kinetic revset expression, falling back to classic Git revision syntax
/// (`HEAD~1`, `main~1`, `HEAD^`, `HEAD@{0}`) when revset parsing/lookup fails.
pub fn evaluate_revset_with_git_fallback(
    expr: &str,
    repo: &Repository,
    ctx: &RevsetContext<'_>,
) -> CliResult<Vec<Oid>> {
    match evaluate(expr, ctx) {
        Ok(oids) => Ok(oids),
        Err(orig_err) => {
            let trimmed = expr.trim();
            if !trimmed.is_empty()
                && let Ok(oid) = crate::cmd::shared::resolve_rev(repo, trimmed)
            {
                let commit_oid = if let Ok(raw) = repo.get_object(&oid)
                    && raw.kind == ObjectKind::Tag
                {
                    crate::cmd::shared::resolve_rev(repo, &format!("{trimmed}^{{commit}}"))
                        .unwrap_or(oid)
                } else {
                    oid
                };
                if let Ok(raw) = repo.get_object(&commit_oid)
                    && raw.kind == ObjectKind::Commit
                {
                    return Ok(vec![commit_oid]);
                }
            }
            Err(CliError::Msg(format!(
                "{orig_err} (hint: Git revision syntax such as `HEAD~1`, `HEAD^`, `HEAD@{{0}}` or Kinetic revsets such as `@-`, `x-` are supported; revset `~` denotes set difference)"
            )))
        }
    }
}

/// Resolve a revset expression or Git revision expecting exactly one commit OID.
pub fn resolve_single_rev(
    expr: &str,
    repo: &Repository,
    kstore: &KineticStore,
    dag: &KineticDag,
    view: &RepoView,
) -> CliResult<Oid> {
    let ctx = build_revset_ctx(repo, kstore, dag, view);
    let matches = evaluate_revset_with_git_fallback(expr, repo, &ctx)?;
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

/// Fast `O(changed files)` worktree materialization strictly for callers that JUST
/// snapshotted the exact working tree into `snapshotted_prev_commit` (such as `draft`,
/// `prev`, `next`, and `amend`).
///
/// Skips unchanged trees in `O(1)` (zero disk I/O when `prev_tree == target_tree`) and
/// skips every unchanged subtree/file whose `(mode, oid)` matches between `prev` and
/// `target`, only deleting removed paths and writing added/modified entries. Falls back
/// to [`materialize_commit_to_worktree`] when `snapshotted_prev_commit` is unavailable.
pub fn materialize_commit_to_worktree_diff(
    repo: &Repository,
    target_commit: &Oid,
    snapshotted_prev_commit: Option<&Oid>,
) -> CliResult<()> {
    let Ok(wt) = work_tree(repo) else {
        return Ok(());
    };
    if !wt.is_dir() {
        return Ok(());
    }
    let Some(prev) = snapshotted_prev_commit else {
        return materialize_commit_to_worktree(repo, target_commit, None);
    };
    if prev == target_commit {
        return Ok(());
    }
    let Ok(prev_raw) = repo.get_object(prev) else {
        return materialize_commit_to_worktree(repo, target_commit, None);
    };
    let Ok(prev_c) = Commit::decode(&prev_raw.payload) else {
        return materialize_commit_to_worktree(repo, target_commit, None);
    };
    let target_raw = repo.get_object(target_commit)?;
    let target_c = Commit::decode(&target_raw.payload)?;
    if prev_c.tree == target_c.tree {
        return Ok(());
    }
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    diff_and_materialize_trees(repo, oid_kind, &wt, prev_c.tree, target_c.tree, "")
}

/// Materialize a commit's Git tree cleanly into `work_tree` (removing files from
/// `prev_commit` that are no longer present in `target_commit`, preserving `160000`
/// submodule gitlinks without calling `get_object`, never touching `.git`).
///
/// Safe even when the working tree may contain external uncommitted edits (e.g. `undo`,
/// `op restore`, `kinetic disable`): verifies existing on-disk content/mode before
/// skipping a rewrite so unmodified files keep their mtimes while modified files are
/// always restored cleanly.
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

    if let Some(prev) = prev_commit
        && let Ok(prev_raw) = repo.get_object(prev)
        && let Ok(prev_c) = Commit::decode(&prev_raw.payload)
        && let Ok(prev_files) = flatten_tree_local(repo, oid_kind, prev_c.tree)
    {
        for (old_path, (old_mode, _)) in &prev_files {
            if !target_files.contains_key(old_path) {
                if *old_mode == TreeMode::Gitlink {
                    continue;
                }
                remove_worktree_file_and_empty_parents(&wt, old_path);
            }
        }
    }

    for (rel, (mode, blob_oid)) in &target_files {
        write_worktree_entry(repo, &wt, rel, *mode, blob_oid, true)?;
    }
    Ok(())
}

fn join_rel_path(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    }
}

fn decode_tree_entries(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
) -> CliResult<Vec<arks_object::TreeEntry>> {
    let raw = repo.get_object(&tree_oid)?;
    if raw.kind != ObjectKind::Tree {
        return Ok(Vec::new());
    }
    Ok(Tree::decode(&raw.payload, oid_kind)?.entries)
}

fn remove_worktree_file_and_empty_parents(wt: &Path, rel_path: &str) {
    let full = wt.join(rel_path);
    let _ = fs::remove_file(&full);
    let mut cur_dir = full.parent();
    while let Some(dir) = cur_dir {
        if dir == wt || !dir.starts_with(wt) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur_dir = dir.parent();
    }
}

fn remove_tree_entries_from_worktree(
    repo: &Repository,
    oid_kind: OidKind,
    wt: &Path,
    tree_oid: Oid,
    prefix: &str,
) -> CliResult<()> {
    for entry in decode_tree_entries(repo, oid_kind, tree_oid)? {
        let rel = join_rel_path(prefix, &entry.name);
        if entry.mode.is_tree() {
            remove_tree_entries_from_worktree(repo, oid_kind, wt, entry.oid, &rel)?;
        } else if entry.mode != TreeMode::Gitlink {
            remove_worktree_file_and_empty_parents(wt, &rel);
        }
    }
    Ok(())
}

fn materialize_subtree_to_worktree(
    repo: &Repository,
    oid_kind: OidKind,
    wt: &Path,
    tree_oid: Oid,
    prefix: &str,
) -> CliResult<()> {
    for entry in decode_tree_entries(repo, oid_kind, tree_oid)? {
        let rel = join_rel_path(prefix, &entry.name);
        if entry.mode.is_tree() {
            materialize_subtree_to_worktree(repo, oid_kind, wt, entry.oid, &rel)?;
        } else {
            write_worktree_entry(repo, wt, &rel, entry.mode, &entry.oid, false)?;
        }
    }
    Ok(())
}

/// Paths whose working-tree content would be lost by moving the working tree
/// from `prev_tree` to `target_tree`: the two trees differ there and the file
/// on disk matches neither.
pub fn worktree_paths_blocking_tree_change(
    repo: &Repository,
    prev_tree: Oid,
    target_tree: Oid,
) -> CliResult<Vec<String>> {
    let Ok(wt) = work_tree(repo) else {
        return Ok(Vec::new());
    };
    if !wt.is_dir() || prev_tree == target_tree {
        return Ok(Vec::new());
    }
    let oid_kind = repo.oid_kind();
    let prev = flatten_tree_local(repo, oid_kind, prev_tree)?;
    let target = flatten_tree_local(repo, oid_kind, target_tree)?;
    let matches = |rel: &str, mode: TreeMode, oid: &Oid| -> CliResult<bool> {
        if mode == TreeMode::Gitlink {
            return Ok(true);
        }
        let payload = repo.get_object(oid)?.payload;
        Ok(on_disk_entry_matches(&wt.join(rel), mode, &payload))
    };
    let mut blocking = Vec::new();
    let paths: BTreeSet<&String> = prev.keys().chain(target.keys()).collect();
    for rel in paths {
        let (p, t) = (prev.get(rel), target.get(rel));
        if p == t {
            continue;
        }
        let on_disk = fs::symlink_metadata(wt.join(rel)).is_ok();
        let same_as = |entry: Option<&(TreeMode, Oid)>| -> CliResult<bool> {
            match entry {
                Some((mode, oid)) => Ok(on_disk && matches(rel, *mode, oid)?),
                None => Ok(!on_disk),
            }
        };
        if !same_as(p)? && !same_as(t)? {
            blocking.push(rel.clone());
        }
    }
    Ok(blocking)
}

/// Write only the difference between `prev_tree` and `target_tree` into the
/// working tree; every other path is left as it is.
pub fn materialize_tree_difference(
    repo: &Repository,
    prev_tree: Oid,
    target_tree: Oid,
) -> CliResult<()> {
    let Ok(wt) = work_tree(repo) else {
        return Ok(());
    };
    if !wt.is_dir() {
        return Ok(());
    }
    diff_and_materialize_trees(repo, repo.oid_kind(), &wt, prev_tree, target_tree, "")
}

fn diff_and_materialize_trees(
    repo: &Repository,
    oid_kind: OidKind,
    wt: &Path,
    prev_tree_oid: Oid,
    target_tree_oid: Oid,
    prefix: &str,
) -> CliResult<()> {
    if prev_tree_oid == target_tree_oid {
        return Ok(());
    }
    let prev_map: BTreeMap<String, (TreeMode, Oid)> =
        decode_tree_entries(repo, oid_kind, prev_tree_oid)?
            .into_iter()
            .map(|e| (e.name, (e.mode, e.oid)))
            .collect();
    let target_map: BTreeMap<String, (TreeMode, Oid)> =
        decode_tree_entries(repo, oid_kind, target_tree_oid)?
            .into_iter()
            .map(|e| (e.name, (e.mode, e.oid)))
            .collect();

    // Pass 1: remove deleted paths and paths switching between file and directory.
    for (name, (old_mode, old_oid)) in &prev_map {
        let rel = join_rel_path(prefix, name);
        match target_map.get(name) {
            None => {
                if old_mode.is_tree() {
                    remove_tree_entries_from_worktree(repo, oid_kind, wt, *old_oid, &rel)?;
                } else if *old_mode != TreeMode::Gitlink {
                    remove_worktree_file_and_empty_parents(wt, &rel);
                }
            }
            Some((new_mode, _)) => {
                if old_mode.is_tree() && !new_mode.is_tree() {
                    remove_tree_entries_from_worktree(repo, oid_kind, wt, *old_oid, &rel)?;
                } else if !old_mode.is_tree()
                    && new_mode.is_tree()
                    && *old_mode != TreeMode::Gitlink
                {
                    remove_worktree_file_and_empty_parents(wt, &rel);
                }
            }
        }
    }

    // Pass 2: skip identical entries/subtrees in O(1); recurse or materialize only deltas.
    for (name, (new_mode, new_oid)) in &target_map {
        let rel = join_rel_path(prefix, name);
        match prev_map.get(name) {
            Some((old_mode, old_oid)) if old_mode == new_mode && old_oid == new_oid => continue,
            Some((old_mode, old_oid)) if old_mode.is_tree() && new_mode.is_tree() => {
                diff_and_materialize_trees(repo, oid_kind, wt, *old_oid, *new_oid, &rel)?;
            }
            _ => {
                if new_mode.is_tree() {
                    materialize_subtree_to_worktree(repo, oid_kind, wt, *new_oid, &rel)?;
                } else {
                    write_worktree_entry(repo, wt, &rel, *new_mode, new_oid, false)?;
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn on_disk_entry_matches(full: &Path, mode: TreeMode, payload: &[u8]) -> bool {
    let Ok(meta) = fs::symlink_metadata(full) else {
        return false;
    };
    if mode == TreeMode::Symlink {
        if !meta.file_type().is_symlink() {
            return false;
        }
        let Ok(target) = fs::read_link(full) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            return target.as_os_str().as_bytes() == payload;
        }
        #[cfg(not(unix))]
        {
            return target.to_string_lossy().as_bytes() == payload;
        }
    }
    if !meta.file_type().is_file() || meta.len() != payload.len() as u64 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = (meta.permissions().mode() & 0o111) != 0;
        if is_exec != (mode == TreeMode::Executable) {
            return false;
        }
    }
    fs::read(full)
        .map(|existing| existing.as_slice() == payload)
        .unwrap_or(false)
}

fn write_worktree_entry(
    repo: &Repository,
    wt: &Path,
    rel: &str,
    mode: TreeMode,
    blob_oid: &Oid,
    check_disk_first: bool,
) -> CliResult<()> {
    let full = wt.join(rel);
    if mode == TreeMode::Gitlink {
        // Submodule commit lives in its own repository; ensure mount dir exists.
        if !full.exists() {
            let _ = fs::create_dir_all(&full);
        }
        return Ok(());
    }
    let payload = repo.get_object(blob_oid)?.payload;
    if check_disk_first && on_disk_entry_matches(&full, mode, &payload) {
        return Ok(());
    }
    if let Some(parent) = full.parent() {
        if parent.is_file() || parent.is_symlink() {
            let _ = fs::remove_file(parent);
        }
        fs::create_dir_all(parent)?;
    }
    if mode == TreeMode::Symlink
        && let Ok(meta) = fs::symlink_metadata(&full)
        && meta.file_type().is_dir()
        && !meta.file_type().is_symlink()
    {
        return Err(CliError::Msg(format!(
            "refusing to replace existing directory `{rel}` with symlink during worktree materialization"
        )));
    }
    if full.is_dir() && !full.is_symlink() {
        let _ = fs::remove_dir_all(&full);
    }
    if mode == TreeMode::Symlink {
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
        if full.is_symlink() {
            let _ = fs::remove_file(&full);
        }
        fs::write(&full, &payload)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = if mode == TreeMode::Executable {
                0o755
            } else {
                0o644
            };
            let _ = fs::set_permissions(&full, fs::Permissions::from_mode(perm));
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
                if let Some(p_node) = dag.nodes.get(p_idx as usize)
                    && reachable.contains(&p_node.oid)
                {
                    *in_degree.entry(h.clone()).or_insert(0) += 1;
                    adj.entry(p_node.oid.clone()).or_default().push(h.clone());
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

/// Fold bookmark advancement across `(old_oid, new_oid)` commit rewrites directly into
/// `view` and Git `refs/heads/*` before committing the parent `K-Journal` operation.
pub(crate) fn apply_bookmarks_after_rewrites_in_view(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    rewrites: &[(Oid, Oid)],
) -> CliResult<()> {
    for &(old_oid, new_oid) in rewrites {
        if old_oid == new_oid {
            continue;
        }
        if let Ok(env) = kstore.get_or_synth_envelope(repo, &new_oid) {
            arks_kinetic::apply_bookmarks_for_change_rewrite_in_view(
                repo,
                kstore,
                view,
                env.change_uid,
                &old_oid,
                &new_oid,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        }
    }
    Ok(())
}

/// Advance Kinetic bookmarks across `(old_oid, new_oid)` commit rewrites so
/// `RepoView.refs`, `RepoView.bookmark_changes`, and `refs/heads/*` stay
/// synchronized across `ChangeUid` evolution (detecting `RefState::Conflicted`
/// on external Git divergence or ambiguous splits).
#[allow(dead_code)]
pub(crate) fn sync_bookmarks_after_rewrites(
    repo: &mut Repository,
    kstore: &KineticStore,
    rewrites: &[(Oid, Oid)],
    actor: &str,
    ws_id: &str,
) -> CliResult<()> {
    for &(old_oid, new_oid) in rewrites {
        if old_oid == new_oid {
            continue;
        }
        if let Ok(env) = kstore.get_or_synth_envelope(repo, &new_oid) {
            arks_kinetic::advance_bookmarks_for_change_rewrite(
                repo,
                kstore,
                env.change_uid,
                &old_oid,
                &new_oid,
                actor,
                ws_id,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{RawObject, TreeEntry};
    use arks_store::ObjectStore;
    use tempfile::TempDir;

    fn test_sig(ts: i64) -> Signature {
        Signature {
            name: "test".into(),
            email: "test@example.invalid".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn init_worktree_repo(root: &Path) -> Repository {
        let git_dir = root.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git_dir.join("config"), b"[core]\n\tbare = false\n").unwrap();
        Repository::open(&git_dir).unwrap()
    }

    fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
        let fmt = repo.object_format();
        let tree_bytes = Tree::new(entries).unwrap().encode().unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
            .unwrap()
    }

    fn put_blob(repo: &mut Repository, bytes: &[u8]) -> Oid {
        let fmt = repo.object_format();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, bytes.to_vec()))
            .unwrap()
    }

    fn put_commit(repo: &mut Repository, tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Oid {
        let fmt = repo.object_format();
        let sig = test_sig(ts);
        let commit_bytes = Commit {
            tree,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg.to_string(),
        }
        .encode()
        .unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
            .unwrap()
    }

    #[test]
    fn prune_dag_to_tips_drops_unreachable_commits_and_preserves_integrity() {
        let tmp = TempDir::new().unwrap();
        let mut repo = init_worktree_repo(tmp.path());

        let b1 = put_blob(&mut repo, b"v1\n");
        let t1 = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b1,
            }],
        );
        let c1 = put_commit(&mut repo, t1, Vec::new(), "c1\n", 10);

        let b2 = put_blob(&mut repo, b"v2\n");
        let t2 = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b2,
            }],
        );
        let c2_old = put_commit(&mut repo, t2, vec![c1], "c2 old\n", 20);

        let b3 = put_blob(&mut repo, b"v3\n");
        let t3 = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "a.txt".into(),
                oid: b3,
            }],
        );
        let c2_new = put_commit(&mut repo, t3, vec![c1], "c2 amended\n", 30);

        let mut dag = KineticDag::build_from_repo(&repo, &[c2_old, c2_new]).unwrap();
        assert_eq!(dag.len(), 3);

        // No-op when all nodes are reachable.
        assert!(!prune_dag_to_tips(&mut dag, &[c2_old, c2_new]));
        assert_eq!(dag.len(), 3);

        // Pruning to `c2_new` drops abandoned `c2_old` while keeping `c1` and `c2_new` intact.
        assert!(prune_dag_to_tips(&mut dag, &[c2_new]));
        assert_eq!(dag.len(), 2);
        assert!(dag.node(&c2_old.to_hex()).is_none());
        assert!(dag.is_ancestor(&c1.to_hex(), &c2_new.to_hex()));
        assert!(
            dag.node(&c2_new.to_hex())
                .unwrap()
                .changed_paths
                .may_contain("a.txt")
        );
        dag.verify_integrity().unwrap();
    }

    #[test]
    fn materialize_diff_skips_unchanged_subtrees_and_handles_deltas() {
        let tmp = TempDir::new().unwrap();
        let wt = tmp.path();
        let mut repo = init_worktree_repo(wt);

        let untouched_blob = put_blob(&mut repo, b"untouched\n");
        let kept_sub_tree = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "stay.txt".into(),
                oid: untouched_blob,
            }],
        );
        let mod_v1 = put_blob(&mut repo, b"v1\n");
        let del_blob = put_blob(&mut repo, b"gone\n");
        let t1 = put_tree(
            &mut repo,
            vec![
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "sub".into(),
                    oid: kept_sub_tree,
                },
                TreeEntry {
                    mode: TreeMode::File,
                    name: "mod.txt".into(),
                    oid: mod_v1,
                },
                TreeEntry {
                    mode: TreeMode::File,
                    name: "del.txt".into(),
                    oid: del_blob,
                },
            ],
        );
        let c1 = put_commit(&mut repo, t1, Vec::new(), "c1\n", 10);

        let mod_v2 = put_blob(&mut repo, b"v2\n");
        let add_blob = put_blob(&mut repo, b"added\n");
        let t2 = put_tree(
            &mut repo,
            vec![
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "sub".into(),
                    oid: kept_sub_tree,
                },
                TreeEntry {
                    mode: TreeMode::File,
                    name: "mod.txt".into(),
                    oid: mod_v2,
                },
                TreeEntry {
                    mode: TreeMode::Executable,
                    name: "run.sh".into(),
                    oid: add_blob,
                },
            ],
        );
        let c2 = put_commit(&mut repo, t2, vec![c1], "c2\n", 20);

        // Initial materialization of c1.
        materialize_commit_to_worktree(&repo, &c1, None).unwrap();
        assert_eq!(fs::read(wt.join("sub/stay.txt")).unwrap(), b"untouched\n");
        assert_eq!(fs::read(wt.join("mod.txt")).unwrap(), b"v1\n");
        assert!(wt.join("del.txt").is_file());

        // Plant a sentinel inside untouched `sub/stay.txt` to prove `materialize_commit_to_worktree_diff`
        // skips the identical subtree completely without rewriting unchanged files.
        fs::write(wt.join("sub/stay.txt"), b"sentinel-not-rewritten\n").unwrap();

        materialize_commit_to_worktree_diff(&repo, &c2, Some(&c1)).unwrap();
        assert_eq!(
            fs::read(wt.join("sub/stay.txt")).unwrap(),
            b"sentinel-not-rewritten\n",
            "diff fast-path must not rewrite unchanged subtrees/files"
        );
        assert_eq!(fs::read(wt.join("mod.txt")).unwrap(), b"v2\n");
        assert!(!wt.join("del.txt").exists());
        assert_eq!(fs::read(wt.join("run.sh")).unwrap(), b"added\n");

        // Conservative `materialize_commit_to_worktree` (used by undo/restore) MUST restore
        // externally edited files even when prev and target share the same `(mode, blob_oid)`.
        materialize_commit_to_worktree(&repo, &c2, Some(&c2)).unwrap();
        assert_eq!(
            fs::read(wt.join("sub/stay.txt")).unwrap(),
            b"untouched\n",
            "conservative materialize must restore externally modified files"
        );
    }
}
