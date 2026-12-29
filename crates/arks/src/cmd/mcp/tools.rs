//! In-process MCP tool dispatch and write-tool execution with strict repo-root confinement
//! and read-only / write policy enforcement.
//!
//! Zero external process spawns (`git`, `gh`, Python, Node.js are never spawned).

#![forbid(unsafe_code)]

use crate::cmd::kinetic::lane::{
    format_lease_held_error, is_lane_lease_required, lease_covers_path,
};
use crate::cmd::kinetic::undo_op::undo_steps_in_repo;
use crate::cmd::kinetic::ws::refuse_existing;
use crate::cmd::kinetic::ws_submodules::cleanup_workspace_submodule_keeps;
use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, flatten_tree_local, load_view_and_dag,
    resolve_single_rev, restack_mutable_descendants, ws_add_rules, ws_directory,
};
use crate::cmd::mcp::protocol::{
    query_conflict_list, query_diff, query_lane_list, query_lane_status, query_lease_check,
    query_lease_list, query_op_log, query_policy_show, query_revset, query_sandbox_list,
    query_smartlog, query_status,
};
use crate::cmd::mcp::{
    McpContext, ToolError, commit_and_pin_kinetic, exec_err, finalize_kinetic_wc_update,
    mcp_signature, open_kinetic_for_write, open_repo_at, opt_bool, opt_str, opt_u64,
    repo_work_tree, req_str, resolve_confined_path, short_prefix, validate_identifier,
    validate_onto_branch_ref, validate_rel_segments,
};
use crate::cmd::policy::enforce_active_policy;
use crate::cmd::status_report::{self, Untracked};
use arks_kinetic::{
    ActorKind, ChangeUid, ConflictManifest, InMemoryWorkspace, KineticCommitSpec, KineticDag,
    KineticStore, MutationCause, MutationEdge, PathConflict, ProvenanceHeader, RefState, RepoView,
    ResolverRegistry, SparseProfile, Visibility, WorkspaceRecord, WorkspaceView,
    apply_overlay_to_tree, is_kinetic_enabled, list_workspace_records,
    load_workspace_overlay_paths, load_workspace_record, load_workspace_share_cache,
    remove_workspace_record, save_workspace_record, spawn_in_memory_workspace,
    unlink_overlay_links, workspaces_dir, write_flat_tree,
};
use arks_lease::{
    IntentLeaseStore, intent_change, intent_path, intent_symbol, validate_rel_prefix,
};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_revset::evaluate;
use arks_store::ObjectStore;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

const DEFAULT_INTENT_TTL_SECS: u64 = 300;

fn require_write(ctx: &McpContext, tool_name: &str) -> Result<(), ToolError> {
    if !ctx.allow_write {
        return Err(ToolError::PolicyDenied(format!(
            "write tool `{tool_name}` denied: server running in --read-only mode (pass --allow-write to enable)"
        )));
    }
    Ok(())
}

fn enforce_mcp_policy(ctx: &McpContext, argv: &[&str]) -> Result<(), ToolError> {
    let Some((&cmd, rest)) = argv.split_first() else {
        return Ok(());
    };
    let rest_owned: Vec<String> = rest.iter().map(|s| (*s).to_string()).collect();
    enforce_active_policy(cmd, &rest_owned, &ctx.repo_path)
        .map_err(|e| ToolError::PolicyDenied(e.to_string()))
}

fn collect_dirty_worktree_paths(repo: &Repository) -> Vec<String> {
    let Ok(data) = status_report::collect(repo, Untracked::All) else {
        return Vec::new();
    };
    let mut set: BTreeSet<String> = BTreeSet::new();
    for p in data
        .staged
        .keys()
        .chain(data.unstaged.keys())
        .chain(data.unmerged.keys())
        .chain(data.untracked.iter())
    {
        set.insert(p.clone());
    }
    set.into_iter().collect()
}

fn collect_commit_diff_paths(
    repo: &Repository,
    base_tree: Option<Oid>,
    target_tree: Oid,
) -> Result<Vec<String>, ToolError> {
    let oid_kind = repo.oid_kind();
    let target_flat = flatten_tree_local(repo, oid_kind, target_tree).map_err(exec_err)?;
    let base_flat = match base_tree {
        Some(bt) => flatten_tree_local(repo, oid_kind, bt).map_err(exec_err)?,
        None => std::collections::BTreeMap::new(),
    };
    let paths: BTreeSet<String> = base_flat
        .keys()
        .chain(target_flat.keys())
        .filter(|p| base_flat.get(*p) != target_flat.get(*p))
        .cloned()
        .collect();
    Ok(paths.into_iter().collect())
}

fn enforce_mcp_lease(
    repo: &Repository,
    actor: &str,
    changed_paths: &[String],
    change_uid: Option<&str>,
) -> Result<(), ToolError> {
    let store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    let now = arks_lease::now_ms();
    if let Err(err) = store.check_conflicts_at(actor, &[], change_uid, now) {
        return Err(ToolError::PolicyDenied(err.to_string()));
    }
    let active = store.list_active();
    let require_lease = repo_work_tree(repo)
        .ok()
        .is_some_and(|wt| is_lane_lease_required(repo, &wt));
    let actor_holds_change = change_uid.is_some_and(|uid| {
        let rid = intent_change(uid);
        active
            .iter()
            .any(|r| r.holder == actor && r.resource_id == rid)
    });

    for path in changed_paths {
        let covering: Vec<_> = active
            .iter()
            .filter(|r| lease_covers_path(r, path))
            .collect();
        if let Some(other) = covering.iter().find(|r| r.holder != actor) {
            return Err(ToolError::PolicyDenied(format_lease_held_error(other)));
        }
        if require_lease && !actor_holds_change && !covering.iter().any(|r| r.holder == actor) {
            return Err(ToolError::PolicyDenied(format!(
                "require_lease denied: actor `{actor}` does not hold an active lease for `{path}` (acquire via `arks_lease_acquire`)"
            )));
        }
    }
    Ok(())
}

/// Dispatch one named MCP tool call.
pub fn call_tool(
    ctx: &McpContext,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, ToolError> {
    match name {
        "arks_status" => query_status(ctx),
        "arks_smartlog" => query_smartlog(
            ctx,
            opt_str(args, "revset")?,
            opt_bool(args, "all")?.unwrap_or(false),
            opt_u64(args, "limit")?.unwrap_or(100).clamp(1, 1000) as usize,
        ),
        "arks_revset" => query_revset(ctx, req_str(args, "expr")?),
        "arks_diff" => query_diff(
            ctx,
            opt_str(args, "from")?,
            opt_str(args, "to")?,
            opt_str(args, "path")?,
            opt_u64(args, "context")?.unwrap_or(3).min(20) as usize,
        ),
        "arks_conflict_list" => query_conflict_list(ctx),
        "arks_lane_list" => query_lane_list(ctx),
        "arks_lane_status" => query_lane_status(ctx, opt_str(args, "lane")?),
        "arks_op_log" => query_op_log(
            ctx,
            opt_u64(args, "limit")?.unwrap_or(50).clamp(1, 500) as usize,
        ),
        "arks_lease_list" => query_lease_list(ctx, opt_str(args, "holder")?),
        "arks_sandbox_list" => query_sandbox_list(ctx),
        "arks_policy_show" => query_policy_show(ctx),
        "arks_lease_check" => {
            let holder = opt_str(args, "holder")?.unwrap_or("arks-mcp");
            let mut raw_paths: Vec<&str> = opt_str(args, "path")?.into_iter().collect();
            if let Some(arr_val) = args.get("paths") {
                let arr = arr_val.as_array().ok_or_else(|| {
                    ToolError::InvalidParams("`paths` must be an array of strings".into())
                })?;
                for item in arr {
                    raw_paths.push(item.as_str().ok_or_else(|| {
                        ToolError::InvalidParams("`paths` items must be strings".into())
                    })?);
                }
            }
            query_lease_check(ctx, holder, &raw_paths, opt_str(args, "change")?)
        }
        "arks_draft" => tool_draft(ctx, args),
        "arks_amend" => tool_amend(ctx, args),
        "arks_conflict_resolve" => tool_conflict_resolve(ctx, args),
        "arks_sandbox_spawn" => tool_sandbox_spawn(ctx, args),
        "arks_sandbox_write" => tool_sandbox_write(ctx, args),
        "arks_sandbox_promote" => tool_sandbox_promote(ctx, args),
        "arks_sandbox_discard" => tool_sandbox_discard(ctx, args),
        "arks_lease_acquire" => tool_lease_acquire(ctx, args),
        "arks_lease_renew" => tool_lease_renew(ctx, args),
        "arks_lease_release" => tool_lease_release(ctx, args),
        "arks_undo" => tool_undo(ctx, args),
        other => Err(ToolError::InvalidParams(format!("unknown tool `{other}`"))),
    }
}

/// Shared rewrite + restack + worktree/index/journal sync used by `arks_amend` and `arks_conflict_resolve`.
#[allow(clippy::too_many_arguments)]
fn rewrite_commit_and_restack(
    repo: &mut Repository,
    kstore: &KineticStore,
    heads: Vec<String>,
    view: &mut RepoView,
    dag: &KineticDag,
    target_oid: Oid,
    new_tree_oid: Oid,
    message: String,
    conflict_manifest: Option<ConflictManifest>,
    cause: MutationCause,
    actor: String,
    op_verb: &str,
    use_diff_materialize: bool,
) -> Result<(Oid, String, usize), ToolError> {
    let ws_id = colocated::workspace_id_for_repo(repo);
    let wc_oid = colocated::current_wc_oid_for_repo(repo, view);
    let head_branch = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(repo, &w));
    let mutable_set: BTreeSet<String> = {
        let rctx = build_revset_ctx(repo, kstore, dag, view);
        evaluate("mutable()", &rctx)
            .unwrap_or_default()
            .into_iter()
            .map(|o| o.to_hex())
            .collect()
    };
    let commit = Commit::decode(&repo.get_object(&target_oid).map_err(exec_err)?.payload)
        .map_err(exec_err)?;
    let env = kstore
        .get_or_synth_envelope(repo, &target_oid)
        .map_err(exec_err)?;
    let mut preds = env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: target_oid.to_hex(),
        cause,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    let committer = mcp_signature(repo, Some(&actor));
    let emit_trailer = colocated::should_emit_change_id_trailer(repo);
    let (new_oid, new_env) = commit_and_pin_kinetic(
        repo,
        kstore,
        KineticCommitSpec {
            tree_oid: new_tree_oid,
            parents: commit.parents,
            author: commit.author,
            committer,
            message,
            change_uid: env.change_uid,
            predecessors: preds,
            conflict_manifest,
            provenance: env.provenance,
            visibility: env.visibility,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&target_oid, commit.gpgsig.is_some())),
    )?;

    let uid_str = new_env.change_uid.to_base32();
    view.record_change_commit(&uid_str, &new_oid.to_hex(), Some(&target_oid.to_hex()));
    let resolvers = ResolverRegistry::default();
    let (rewrites, new_wc_opt, restacked) = restack_mutable_descendants(
        repo,
        kstore,
        view,
        dag,
        &mutable_set,
        target_oid,
        new_oid,
        &actor,
        &resolvers,
        emit_trailer,
        wc_oid,
    )
    .map_err(exec_err)?;
    colocated::update_local_branches_pointing_at(repo, view, &rewrites).map_err(exec_err)?;
    let summary = format!(
        "mcp {op_verb} k-{} (restacked {restacked})",
        short_prefix(&uid_str, 8)
    );
    let wc_rewritten = match (wc_oid, new_wc_opt) {
        (Some(prev_wc), Some(new_wc)) if prev_wc == target_oid || new_wc != prev_wc => Some(new_wc),
        _ => None,
    };
    if let Some(new_wc) = wc_rewritten {
        let wc_uid_str = if new_wc == new_oid {
            uid_str.clone()
        } else {
            kstore
                .get_or_synth_envelope(repo, &new_wc)
                .map_err(exec_err)?
                .change_uid
                .to_base32()
        };
        let _ = finalize_kinetic_wc_update(
            repo,
            kstore,
            view,
            &ws_id,
            &new_wc,
            wc_oid.as_ref(),
            &wc_uid_str,
            head_branch.as_deref(),
            use_diff_materialize,
            heads,
            actor,
            op_verb,
            summary,
        )?;
    } else {
        colocated::record_colocated_head_in_view(repo, view);
        kstore
            .journal()
            .commit_op(
                heads,
                view,
                actor,
                &ws_id,
                vec!["arks".into(), "mcp".into(), op_verb.into()],
                summary,
            )
            .map_err(exec_err)?;
    }
    Ok((new_oid, uid_str, restacked))
}

/// `arks_draft` / `arks_amend` snapshot the whole working tree; refuse while
/// applied lanes hold work in it (#993), as the CLI verbs do.
fn refuse_snapshot_over_applied_lane_work(ctx: &McpContext, verb: &str) -> Result<(), ToolError> {
    let mut repo = open_repo_at(&ctx.repo_path)?;
    match crate::cmd::kinetic::lane::applied_lane_work_blocking_snapshot(&mut repo, verb) {
        Some(msg) => Err(ToolError::Exec(msg)),
        None => Ok(()),
    }
}

fn tool_draft(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_draft")?;
    enforce_mcp_policy(ctx, &["draft"])?;
    let actor = opt_str(args, "actor")?
        .map(str::to_string)
        .unwrap_or_else(default_actor);
    let message = format!(
        "{}\n",
        opt_str(args, "message")?
            .unwrap_or("wip: kinetic draft")
            .trim_end_matches('\n')
    );
    refuse_snapshot_over_applied_lane_work(ctx, "draft")?;
    {
        let pre_repo = open_repo_at(&ctx.repo_path)?;
        let dirty_paths = collect_dirty_worktree_paths(&pre_repo);
        enforce_mcp_lease(&pre_repo, &actor, &dirty_paths, None)?;
    }
    let (mut repo, kstore, snap) = open_kinetic_for_write(&ctx.repo_path, true, &actor)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore).map_err(exec_err)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    let base_oid = match opt_str(args, "base")? {
        Some(expr) => {
            Some(resolve_single_rev(expr, &repo, &kstore, &dag, &view).map_err(exec_err)?)
        }
        None => prev_wc,
    };
    let (tree_oid, parents) = match base_oid {
        Some(bo) => {
            let c = Commit::decode(&repo.get_object(&bo).map_err(exec_err)?.payload)
                .map_err(exec_err)?;
            (c.tree, vec![bo])
        }
        None => {
            let empty = Tree::new(Vec::new())
                .and_then(|t| t.encode())
                .map_err(exec_err)?;
            let fmt = repo.object_format();
            let oid = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Tree, empty))
                .map_err(exec_err)?;
            (oid, Vec::new())
        }
    };

    let sig = mcp_signature(&repo, Some(&actor));
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let (new_oid, env) = commit_and_pin_kinetic(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid,
            parents,
            author: sig.clone(),
            committer: sig,
            message: message.clone(),
            change_uid: ChangeUid::generate(),
            predecessors: Vec::new(),
            conflict_manifest: None,
            provenance: Some(ProvenanceHeader {
                actor_kind: ActorKind::Agent,
                actor_id: actor.clone(),
                session_id: Some("arks-mcp".into()),
                task_ref: opt_str(args, "task")?.map(str::to_string),
                intent_summary: opt_str(args, "intent")?.map(str::to_string),
                attestation_oids: Vec::new(),
            }),
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        None,
    )?;

    let uid_str = env.change_uid.to_base32();
    view.record_change_commit(&uid_str, &new_oid.to_hex(), None);
    let _ = finalize_kinetic_wc_update(
        &mut repo,
        &kstore,
        &mut view,
        &ws_id,
        &new_oid,
        prev_wc.as_ref(),
        &uid_str,
        None,
        snap,
        heads,
        actor,
        "draft",
        format!("mcp draft k-{}", short_prefix(&uid_str, 8)),
    )?;
    Ok(json!({
        "ok": true, "commit_oid": new_oid.to_hex(), "change_uid": uid_str,
        "short_change_uid": format!("k-{}", short_prefix(&uid_str, 8)),
        "message": message.trim_end_matches('\n')
    }))
}

fn tool_amend(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_amend")?;
    enforce_mcp_policy(ctx, &["amend"])?;
    let actor = opt_str(args, "actor")?
        .map(str::to_string)
        .unwrap_or_else(default_actor);
    let new_msg = opt_str(args, "message")?.map(|m| format!("{}\n", m.trim_end_matches('\n')));
    refuse_snapshot_over_applied_lane_work(ctx, "amend")?;
    {
        let pre_repo = open_repo_at(&ctx.repo_path)?;
        let dirty_paths = collect_dirty_worktree_paths(&pre_repo);
        if !dirty_paths.is_empty() {
            enforce_mcp_lease(&pre_repo, &actor, &dirty_paths, None)?;
        }
    }
    let (mut repo, kstore, snap) = open_kinetic_for_write(&ctx.repo_path, true, &actor)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore).map_err(exec_err)?;
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view)
        .ok_or_else(|| ToolError::Exec("no active working copy revision `@` to amend".into()))?;
    let commit =
        Commit::decode(&repo.get_object(&wc_oid).map_err(exec_err)?.payload).map_err(exec_err)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &wc_oid)
        .map_err(exec_err)?;
    let parent_tree = commit
        .parents
        .first()
        .and_then(|p| repo.get_object(p).ok())
        .and_then(|raw| Commit::decode(&raw.payload).ok())
        .map(|c| c.tree);
    let touched = collect_commit_diff_paths(&repo, parent_tree, commit.tree)?;
    enforce_mcp_lease(&repo, &actor, &touched, Some(&env.change_uid.to_base32()))?;
    let conflict_manifest = match env.conflict_ref.as_deref() {
        Some(cid) => match kstore.get_conflict_manifest(cid) {
            Ok(m) => colocated::retain_unresolved_conflict_manifest(
                &repo,
                &commit.tree,
                Some(&commit.tree),
                &m,
            )
            .map_err(exec_err)?,
            Err(_) => None,
        },
        None => None,
    };
    let final_msg = new_msg.unwrap_or(commit.message);
    let (new_oid, uid_str, restacked) = rewrite_commit_and_restack(
        &mut repo,
        &kstore,
        heads,
        &mut view,
        &dag,
        wc_oid,
        commit.tree,
        final_msg.clone(),
        conflict_manifest,
        MutationCause::Amend,
        actor,
        "amend",
        snap,
    )?;
    Ok(json!({
        "ok": true, "commit_oid": new_oid.to_hex(), "previous_oid": wc_oid.to_hex(),
        "change_uid": uid_str, "message": final_msg.trim_end_matches('\n'),
        "restacked_descendants": restacked
    }))
}

fn tool_conflict_resolve(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_conflict_resolve")?;
    enforce_mcp_policy(ctx, &["conflict", "resolve"])?;
    let (path_arg, content_arg, side_arg) = (
        opt_str(args, "path")?,
        opt_str(args, "content")?,
        opt_str(args, "side")?,
    );
    let rev_expr = opt_str(args, "rev")?.unwrap_or("@");
    let msg_override = opt_str(args, "message")?.map(|m| format!("{}\n", m.trim_end_matches('\n')));

    if content_arg.is_some() == side_arg.is_some() {
        return Err(ToolError::InvalidParams(
            "specify exactly one of `content` or `side`".into(),
        ));
    }
    if content_arg.is_some() && path_arg.is_none() {
        return Err(ToolError::InvalidParams(
            "`path` is required with `content`".into(),
        ));
    }
    if let Some(side) = side_arg
        && side != "ours"
        && side != "theirs"
    {
        return Err(ToolError::InvalidParams(
            "`side` must be `ours` or `theirs`".into(),
        ));
    }

    let mut repo = open_repo_at(&ctx.repo_path)?;
    let wt = repo_work_tree(&repo)?;
    let confined = match path_arg {
        Some(raw) => {
            let clean = validate_rel_segments(raw, true)?.join("/");
            let abs = resolve_confined_path(&wt, &clean, true)?;
            Some((clean, abs))
        }
        None => None,
    };
    if let Some(content) = content_arg
        && colocated::blob_has_conflict_markers(content.as_bytes())
    {
        return Err(ToolError::Exec(
            "supplied `content` still contains conflict markers".into(),
        ));
    }
    if is_kinetic_enabled(repo.common_dir())
        && let Some(res) = resolve_kinetic_conflict(
            &mut repo,
            rev_expr,
            confined.as_ref(),
            content_arg,
            side_arg,
            msg_override,
        )?
    {
        return Ok(res);
    }
    if (rev_expr == "@" || rev_expr == "HEAD")
        && let (Some((clean_rel, abs)), Some(content)) = (confined, content_arg)
        && let Some(res) =
            crate::cmd::mcp::resolve_classic_index_conflict(&mut repo, &clean_rel, &abs, content)?
    {
        return Ok(res);
    }
    Err(ToolError::Exec(format!(
        "revision `{rev_expr}` has no unresolved conflicts"
    )))
}

fn resolve_kinetic_conflict(
    repo: &mut Repository,
    rev_expr: &str,
    confined: Option<&(String, PathBuf)>,
    content_arg: Option<&str>,
    side_arg: Option<&str>,
    msg_override: Option<String>,
) -> Result<Option<Value>, ToolError> {
    let kstore = KineticStore::open(repo.common_dir()).map_err(exec_err)?;
    let (heads, mut view, dag) = load_view_and_dag(repo, &kstore).map_err(exec_err)?;
    let target_oid = resolve_single_rev(rev_expr, repo, &kstore, &dag, &view).map_err(exec_err)?;
    let current_wc_oid = colocated::current_wc_oid_for_repo(repo, &view);
    let env = kstore
        .get_or_synth_envelope(repo, &target_oid)
        .map_err(exec_err)?;
    let Some(cid) = env.conflict_ref.as_deref() else {
        return Ok(None);
    };

    let manifest = kstore.get_conflict_manifest(cid).map_err(exec_err)?;
    let target_commit = Commit::decode(&repo.get_object(&target_oid).map_err(exec_err)?.payload)
        .map_err(exec_err)?;
    let fmt = repo.object_format();
    let mut flat =
        flatten_tree_local(repo, repo.oid_kind(), target_commit.tree).map_err(exec_err)?;
    let (mut resolved_paths, mut remaining) = (Vec::new(), Vec::<PathConflict>::new());

    for pc in &manifest.paths {
        if let Some((rel, _)) = confined
            && pc.path != *rel
        {
            remaining.push(pc.clone());
            continue;
        }
        let dir_prefix = format!("{}/", pc.path);
        if let Some(content) = content_arg {
            if current_wc_oid == Some(target_oid)
                && let Some((_, abs)) = confined
            {
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent).map_err(exec_err)?;
                }
                fs::write(abs, content.as_bytes()).map_err(exec_err)?;
            }
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, content.as_bytes()))
                .map_err(exec_err)?;
            flat.retain(|k, _| !k.starts_with(&dir_prefix));
            flat.insert(pc.path.clone(), (TreeMode::File, blob));
        } else if let Some(side) = side_arg {
            let term = if side == "ours" {
                pc.expr.adds.first().and_then(Option::as_ref)
            } else {
                pc.expr
                    .adds
                    .get(1)
                    .or_else(|| pc.expr.adds.last())
                    .and_then(Option::as_ref)
            };
            match term {
                Some(t) => {
                    let (mode, oid) = t.to_mode_oid().map_err(exec_err)?;
                    flat.retain(|k, _| !k.starts_with(&dir_prefix));
                    flat.insert(pc.path.clone(), (mode, oid));
                }
                None => {
                    flat.remove(&pc.path);
                }
            }
        }
        resolved_paths.push(pc.path.clone());
    }
    if resolved_paths.is_empty() {
        return Err(ToolError::Exec(
            "path is not in the active Kinetic conflict manifest".into(),
        ));
    }
    let actor = default_actor();
    enforce_mcp_lease(
        repo,
        &actor,
        &resolved_paths,
        Some(&env.change_uid.to_base32()),
    )?;

    let resolved_tree = write_flat_tree(repo, fmt, &flat).map_err(exec_err)?;
    let next_manifest = (!remaining.is_empty()).then(|| ConflictManifest {
        root_tree_expr: manifest.root_tree_expr.clone(),
        paths: remaining.clone(),
    });
    let (resolved_oid, uid_str, restacked) = rewrite_commit_and_restack(
        repo,
        &kstore,
        heads,
        &mut view,
        &dag,
        target_oid,
        resolved_tree,
        msg_override.unwrap_or(target_commit.message),
        next_manifest,
        MutationCause::Resolve,
        default_actor(),
        "conflict-resolve",
        false,
    )?;
    Ok(Some(json!({
        "ok": true, "resolved_commit_oid": resolved_oid.to_hex(), "change_uid": uid_str,
        "resolved_paths": resolved_paths, "remaining_conflicts": remaining.len(),
        "restacked_descendants": restacked
    })))
}

fn tool_sandbox_spawn(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_sandbox_spawn")?;
    enforce_mcp_policy(ctx, &["sandbox", "fork", "--count", "1"])?;
    let name = req_str(args, "name")?;
    validate_identifier("sandbox name", name)?;
    let profile = opt_str(args, "profile")?;
    if let Some(p) = profile {
        validate_identifier("sparse profile name", p)?;
    }
    let (repo, kstore, _) = open_kinetic_for_write(&ctx.repo_path, false, &default_actor())?;
    let _lock = arks_kinetic::acquire_workspace_lock(repo.common_dir(), name, "sandbox spawn")
        .map_err(exec_err)?;
    refuse_existing(&repo, name).map_err(exec_err)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore).map_err(exec_err)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let base_oid = match opt_str(args, "from")? {
        Some(expr) => resolve_single_rev(expr, &repo, &kstore, &dag, &view).map_err(exec_err)?,
        None => colocated::current_wc_oid_for_repo(&repo, &view)
            .or_else(|| repo.head_oid().ok())
            .ok_or_else(|| ToolError::Exec("cannot spawn sandbox in unborn repository".into()))?,
    };

    let mut rec = spawn_in_memory_workspace(&repo, name, base_oid).map_err(exec_err)?;
    let mut profile_resolved = false;
    if let Some(prof_name) = profile {
        if SparseProfile::load_resolved_from_tree(&repo, &base_oid, prof_name).is_ok() {
            profile_resolved = true;
        } else if let Ok(wt) = repo_work_tree(&repo)
            && SparseProfile::load_resolved_from_dir(&wt, prof_name).is_ok()
        {
            profile_resolved = true;
        }
        rec.profile = Some(prof_name.to_string());
        save_workspace_record(kstore.common_dir(), &rec).map_err(exec_err)?;
    }
    let ws_dir = workspaces_dir(kstore.common_dir());
    fs::create_dir_all(&ws_dir).map_err(exec_err)?;
    fs::write(ws_dir.join(format!("{name}.sandbox")), b"sandbox\n").map_err(exec_err)?;

    let change_uid = rec.in_memory.as_ref().map(|m| m.change_uid.clone());
    view.workspaces.insert(
        name.to_string(),
        WorkspaceView {
            workspace_id: name.to_string(),
            commit_oid: base_oid.to_hex(),
            change_uid: change_uid.clone(),
        },
    );
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &cur_ws,
            vec![
                "arks".into(),
                "mcp".into(),
                "sandbox-spawn".into(),
                name.into(),
            ],
            format!("mcp spawn sandbox `{name}`"),
        )
        .map_err(exec_err)?;
    Ok(json!({
        "ok": true, "name": rec.workspace_id, "tier": "in-memory",
        "base_commit_oid": rec.base_commit_oid, "current_commit_oid": rec.current_commit_oid,
        "profile": rec.profile, "profile_resolved": profile_resolved, "change_uid": change_uid
    }))
}

fn tool_sandbox_write(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_sandbox_write")?;
    let name = req_str(args, "name")?;
    validate_identifier("sandbox name", name)?;
    enforce_mcp_policy(ctx, &["sandbox", "write", name])?;
    let rel_path = req_str(args, "path")?;
    let content = req_str(args, "content")?;
    let norm = InMemoryWorkspace::normalize_path(rel_path).map_err(exec_err)?;

    let (repo, kstore, _) = open_kinetic_for_write(&ctx.repo_path, false, &default_actor())?;
    let mut rec = load_workspace_record(kstore.common_dir(), name)
        .map_err(|_| ToolError::Exec(format!("sandbox `{name}` not found")))?;
    let place = match rec.directory() {
        Some(root) => Some(resolve_confined_path(root, &norm, true)?),
        None if rec.in_memory.is_some() => None,
        None => {
            return Err(ToolError::Exec(format!(
                "sandbox `{name}` has no storage backing"
            )));
        }
    };
    ws_add_rules::note_written(&repo, &mut rec, &norm).map_err(exec_err)?;
    if let Some(mut mem) = rec.in_memory.take() {
        ws_directory::note(&repo, &rec, &mut mem);
        mem.write_file(&norm, content.as_bytes().to_vec(), TreeMode::File)
            .map_err(exec_err)?;
        rec.in_memory = Some(mem);
        save_workspace_record(kstore.common_dir(), &rec).map_err(exec_err)?;
    }
    if let Some(full) = place {
        if let Some(p) = full.parent() {
            fs::create_dir_all(p).map_err(exec_err)?;
        }
        fs::write(&full, content.as_bytes()).map_err(exec_err)?;
    }
    Ok(json!({
        "ok": true,
        "sandbox_id": name,
        "path": norm,
        "bytes": content.len(),
    }))
}

fn tool_sandbox_promote(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_sandbox_promote")?;
    let name = req_str(args, "name")?;
    validate_identifier("sandbox name", name)?;
    let onto_branch = opt_str(args, "onto")?;
    let onto_full_ref = match onto_branch {
        Some(br) => Some(validate_onto_branch_ref(br)?),
        None => None,
    };
    if let Some(br) = onto_branch {
        enforce_mcp_policy(ctx, &["sandbox", "promote", name, "--onto", br])?;
    } else {
        enforce_mcp_policy(ctx, &["sandbox", "promote", name])?;
    }
    let actor = opt_str(args, "actor")?
        .map(str::to_string)
        .unwrap_or_else(default_actor);

    let (mut repo, kstore, _) = open_kinetic_for_write(&ctx.repo_path, false, &actor)?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let rec = load_workspace_record(kstore.common_dir(), name)
        .map_err(|_| ToolError::Exec(format!("sandbox `{name}` not found")))?;
    ws_directory::refuse_promote(&repo, &rec, false).map_err(exec_err)?;
    let base_commit_oid = Oid::from_hex(&rec.current_commit_oid).map_err(exec_err)?;
    let base_c = Commit::decode(&repo.get_object(&base_commit_oid).map_err(exec_err)?.payload)
        .map_err(exec_err)?;
    // The overlay of a workspace with a directory is a record; its files are in the directory.
    let overlay = rec.in_memory.as_ref();
    let overlay = overlay.filter(|mem| rec.directory().is_none() && !mem.overlay.is_empty());
    let preview_tree = if let Some(mem) = overlay {
        let (fmt, oid_kind) = (repo.object_format(), repo.oid_kind());
        apply_overlay_to_tree(&mut repo, fmt, oid_kind, base_c.tree, &mem.overlay)
            .map_err(exec_err)?
    } else {
        base_c.tree
    };
    let (_, initial_view) = kstore.journal().current_view().map_err(exec_err)?;
    let prev_wc_tree = colocated::current_wc_oid_for_repo(&repo, &initial_view)
        .and_then(|o| repo.get_object(&o).ok())
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|c| c.tree);
    let promote_paths = collect_commit_diff_paths(&repo, prev_wc_tree, preview_tree)?;
    let base_change_uid = kstore
        .get_or_synth_envelope(&repo, &base_commit_oid)
        .map_err(exec_err)?
        .change_uid
        .to_base32();
    enforce_mcp_lease(&repo, &actor, &promote_paths, Some(&base_change_uid))?;

    let mut commit_oid = base_commit_oid;
    if let Some(mem) = overlay {
        let sig = mcp_signature(&repo, Some(&actor));
        let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
        let uid =
            ChangeUid::parse_base32(&mem.change_uid).unwrap_or_else(|_| ChangeUid::generate());
        let (oid, _) = commit_and_pin_kinetic(
            &mut repo,
            &kstore,
            KineticCommitSpec {
                tree_oid: preview_tree,
                parents: vec![commit_oid],
                author: sig.clone(),
                committer: sig,
                message: format!("sandbox promote `{name}`\n"),
                change_uid: uid,
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: emit_trailer,
            },
            None,
        )?;
        commit_oid = oid;
    }

    let change_uid = kstore
        .get_or_synth_envelope(&repo, &commit_oid)
        .map_err(exec_err)?
        .change_uid
        .to_base32();
    kstore
        .pin_gc_keep_ref(&mut repo, &commit_oid)
        .map_err(exec_err)?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &commit_oid);

    let (heads, mut view) = kstore.journal().current_view().map_err(exec_err)?;
    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch = if let Some(ref full_ref) = onto_full_ref {
        view.refs
            .insert(full_ref.clone(), RefState::Resolved(commit_oid.to_hex()));
        if colocated::current_symbolic_head(&repo).as_deref() == Some(full_ref.as_str()) {
            Some(full_ref.clone())
        } else {
            repo.refs_mut()
                .update(full_ref, &commit_oid, None)
                .map_err(exec_err)?;
            None
        }
    } else {
        None
    };

    view.visible_heads.insert(commit_oid.to_hex());
    view.workspaces.remove(name);
    cleanup_workspace_submodule_keeps(&repo, name);
    let _ = colocated::unregister_linked_worktree_for_workspace(&repo, name);
    let _ = remove_workspace_record(kstore.common_dir(), name, true);
    let _ = fs::remove_file(workspaces_dir(kstore.common_dir()).join(format!("{name}.sandbox")));
    let op_id = finalize_kinetic_wc_update(
        &mut repo,
        &kstore,
        &mut view,
        &cur_ws,
        &commit_oid,
        prev_wc.as_ref(),
        &change_uid,
        head_branch.as_deref(),
        false,
        heads,
        actor,
        "sandbox-promote",
        format!("mcp promote sandbox `{name}`"),
    )?;
    Ok(json!({
        "ok": true, "promoted_sandbox": name, "commit_oid": commit_oid.to_hex(),
        "change_uid": change_uid, "onto": onto_branch, "op_id": op_id
    }))
}

fn tool_sandbox_discard(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_sandbox_discard")?;
    let discard_all = opt_bool(args, "all")?.unwrap_or(false);
    let name = opt_str(args, "name")?;
    if discard_all == name.is_some() {
        return Err(ToolError::InvalidParams(
            "specify either `name` or `all: true`".into(),
        ));
    }
    if let Some(id) = name {
        validate_identifier("sandbox name", id)?;
        enforce_mcp_policy(ctx, &["sandbox", "discard", id])?;
    } else {
        enforce_mcp_policy(ctx, &["sandbox", "discard", "--all"])?;
    }

    let (repo, kstore, _) = open_kinetic_for_write(&ctx.repo_path, false, &default_actor())?;
    let cur_ws = colocated::workspace_id_for_repo(&repo);
    let (heads, mut view) = kstore.journal().current_view().map_err(exec_err)?;
    let ws_root = workspaces_dir(kstore.common_dir());
    let is_sbx = |rec: &WorkspaceRecord| {
        ws_root
            .join(format!("{}.sandbox", rec.workspace_id))
            .is_file()
            || rec.workspace_id.starts_with("sbx-")
    };
    let targets: Vec<WorkspaceRecord> = if discard_all {
        list_workspace_records(kstore.common_dir())
            .unwrap_or_default()
            .into_iter()
            .filter(&is_sbx)
            .collect()
    } else if let Some(id) = name {
        let rec = load_workspace_record(kstore.common_dir(), id)
            .map_err(|_| ToolError::Exec(format!("sandbox `{id}` not found")))?;
        if !is_sbx(&rec) {
            return Err(ToolError::Exec(format!(
                "`{id}` is a user workspace, not an ephemeral sandbox"
            )));
        }
        vec![rec]
    } else {
        Vec::new()
    };

    let mut removed = Vec::with_capacity(targets.len());
    for rec in targets {
        if let Some(ref root) = rec.root_path {
            let root_path = PathBuf::from(root);
            if let Ok(Some(sc)) = load_workspace_share_cache(kstore.common_dir(), &rec.workspace_id)
            {
                unlink_overlay_links(&root_path, &sc.shared_cache_paths);
            }
            if let Ok(ov) = load_workspace_overlay_paths(kstore.common_dir(), &rec.workspace_id) {
                unlink_overlay_links(&root_path, &ov);
            }
        }
        cleanup_workspace_submodule_keeps(&repo, &rec.workspace_id);
        colocated::unregister_linked_worktree_for_workspace(&repo, &rec.workspace_id)
            .map_err(exec_err)?;
        if let Some(ref root) = rec.root_path {
            let _ = fs::remove_dir_all(root);
        }
        let _ = remove_workspace_record(kstore.common_dir(), &rec.workspace_id, true);
        let _ = fs::remove_file(ws_root.join(format!("{}.sandbox", rec.workspace_id)));
        view.workspaces.remove(&rec.workspace_id);
        removed.push(rec.workspace_id);
    }

    let op = kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &cur_ws,
            vec!["arks".into(), "mcp".into(), "sandbox-discard".into()],
            format!("mcp discard {} sandbox(es)", removed.len()),
        )
        .map_err(exec_err)?;
    Ok(json!({
        "ok": true,
        "discarded": removed,
        "op_id": op.op_id,
    }))
}

fn tool_lease_acquire(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_lease_acquire")?;
    let holder = req_str(args, "holder")?;
    let (path_arg, change_arg) = (opt_str(args, "path")?, opt_str(args, "change")?);
    let ttl = Duration::from_secs(
        opt_u64(args, "ttl_secs")?
            .unwrap_or(DEFAULT_INTENT_TTL_SECS)
            .clamp(1, 86_400),
    );
    let intent = opt_str(args, "intent")?.unwrap_or("").to_string();
    let repo = open_repo_at(&ctx.repo_path)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let mut store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    let (epoch, kinetic_opt) = match KineticStore::open_readonly(repo.common_dir()) {
        Ok(Some(ks)) => match ks.journal().current_view() {
            Ok((heads, view)) => (view.lease_epoch.saturating_add(1), Some((heads, view))),
            Err(_) => (1, None),
        },
        _ => (1, None),
    };
    let rec = match (path_arg, change_arg) {
        (Some(raw_path), None) => {
            let _ = validate_rel_segments(raw_path, true)?;
            let norm = validate_rel_prefix(raw_path)
                .map_err(|e| ToolError::PolicyDenied(e.to_string()))?;
            store
                .acquire_path(&norm, holder, &ws_id, epoch, ttl, intent)
                .map_err(exec_err)?
        }
        (None, Some(change_uid)) => store
            .acquire_change(change_uid, holder, &ws_id, epoch, ttl, intent)
            .map_err(exec_err)?,
        _ => {
            return Err(ToolError::InvalidParams(
                "specify exactly one of `path` or `change`".into(),
            ));
        }
    };
    store.save().map_err(exec_err)?;
    if let Some((heads, mut view)) = kinetic_opt
        && let Ok(ks) = KineticStore::open(repo.common_dir())
    {
        view.lease_epoch = epoch;
        let _ = ks.journal().commit_op(
            heads,
            &view,
            holder,
            &ws_id,
            vec!["arks".into(), "mcp".into(), "lease-acquire".into()],
            format!("mcp acquire intent lease {}", rec.resource_id),
        );
    }
    Ok(json!({
        "ok": true, "resource_id": rec.resource_id, "holder": rec.holder,
        "workspace_id": rec.workspace_id, "journal_epoch": rec.journal_epoch,
        "expires_at_ms": rec.expires_at_ms, "intent_summary": rec.intent_summary
    }))
}

fn resolve_lease_resource_id(args: &Map<String, Value>) -> Result<String, ToolError> {
    if let Some(rid) = opt_str(args, "resource_id")? {
        if let Some(raw_p) = rid.strip_prefix("path:") {
            let _ = validate_rel_segments(raw_p, true)?;
        }
        Ok(rid.to_string())
    } else if let Some(p) = opt_str(args, "path")? {
        let _ = validate_rel_segments(p, true)?;
        Ok(intent_path(p))
    } else if let Some(c) = opt_str(args, "change")? {
        Ok(intent_change(c))
    } else {
        Err(ToolError::InvalidParams(
            "specify `resource_id`, `path`, or `change`".into(),
        ))
    }
}

fn tool_lease_renew(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_lease_renew")?;
    let holder = req_str(args, "holder")?;
    let ttl = Duration::from_secs(
        opt_u64(args, "ttl_secs")?
            .unwrap_or(DEFAULT_INTENT_TTL_SECS)
            .clamp(1, 86_400),
    );
    let resource_id = resolve_lease_resource_id(args)?;
    let repo = open_repo_at(&ctx.repo_path)?;
    let mut store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    let updated = if let Some(p) = resource_id.strip_prefix("path:") {
        store.renew_path(p, holder, None, ttl).map_err(exec_err)?
    } else if let Some(c) = resource_id.strip_prefix("change:") {
        store.renew_change(c, holder, None, ttl).map_err(exec_err)?
    } else if let Some(sym) = resource_id.strip_prefix("symbol:") {
        let canonical = intent_symbol(sym).map_err(exec_err)?;
        store
            .renew_at(canonical, holder.into(), None, ttl, arks_lease::now_ms())
            .map_err(exec_err)?
    } else {
        return Err(ToolError::InvalidParams(format!(
            "unsupported lease resource id `{resource_id}`"
        )));
    };
    store.save().map_err(exec_err)?;
    Ok(json!({
        "ok": true,
        "resource_id": updated.resource_id,
        "holder": updated.holder,
        "workspace_id": updated.workspace_id,
        "journal_epoch": updated.journal_epoch,
        "expires_at_ms": updated.expires_at_ms,
    }))
}

fn tool_lease_release(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_lease_release")?;
    let holder = req_str(args, "holder")?;
    let resource_id = resolve_lease_resource_id(args)?;
    let repo = open_repo_at(&ctx.repo_path)?;
    let mut store = IntentLeaseStore::open(repo.common_dir()).map_err(exec_err)?;
    store.release(&resource_id, holder).map_err(exec_err)?;
    store.save().map_err(exec_err)?;
    Ok(json!({ "ok": true, "released": resource_id, "holder": holder }))
}

fn tool_undo(ctx: &McpContext, args: &Map<String, Value>) -> Result<Value, ToolError> {
    require_write(ctx, "arks_undo")?;
    enforce_mcp_policy(ctx, &["undo"])?;
    let steps = opt_u64(args, "steps")?.unwrap_or(1).clamp(1, 256) as usize;
    let actor = opt_str(args, "actor")?
        .map(str::to_string)
        .unwrap_or_else(default_actor);
    let (mut repo, kstore, _) = open_kinetic_for_write(&ctx.repo_path, false, &actor)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let outcome = undo_steps_in_repo(&mut repo, &kstore, steps, None, false, &actor, &ws_id)
        .map_err(exec_err)?;
    Ok(json!({
        "ok": true,
        "steps": steps,
        "op_id": outcome.op_id,
        "target_op_id": outcome.target_op_id,
        "working_copy_oid": outcome.working_copy_oid,
        "restored_lanes": outcome.restored_lanes,
        "undone": outcome.undone,
        "notes": outcome.notes,
    }))
}
