//! Zero-Node Embedded Interactive Kinetic Graph UI (`GET /graph`, `GET /agents/topology`)
//! and Kinetic Graph JSON APIs (`/api/v1/kinetic/graph`, `.../rebase`, `.../undo`,
//! `.../evolution/<uid>`, `.../topology`).
//!
//! Strict-CSP (`default-src 'self'; script-src 'self'`), zero Node.js, zero external CDNs,
//! zero inline `<script>`, and `html_escape` on every dynamic HTML value.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.1 (OD-4).

use super::auth_api::{corrupt_store_json_response, json_response, pusher_from_http};
use super::kinetic_api::resolve_kinetic_actor;
use super::store::ForgeStore;
use super::{ActiveTab, RepoContext, WEB_UI_CSP, html_escape, redirect_see_other, render_page};
use crate::http::{HttpRequest, HttpResponse};
use crate::ref_gate::{
    GatedRefUpdate, acquire_repo_ref_lock, apply_gated_ref_update_locked_interactive_opts,
    check_non_bare_deny_current_branch_with_default, enforce_branch_rules_and_policy,
};
use crate::serve::PageHandler;
use arks_kinetic::{
    ChangeUid, KineticDag, KineticEnvelope, KineticStore, MutationCause, RefState, RepoView,
    ResolverRegistry, SameChangePolicy, Visibility, extract_change_id_trailer, list_attestations,
    list_workspace_records, verified_commit_and_change_sets,
};
use arks_object::{Commit, ObjectKind, Tree};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use subtle::ConstantTimeEq;

/// Embedded Zero-Node interactive SVG DAG client (`include_bytes!`).
pub const KINETIC_GRAPH_JS: &[u8] = include_bytes!("../assets/kinetic_graph.js");
/// Embedded Zero-Node Kinetic Graph stylesheet (`include_bytes!`).
pub const KINETIC_GRAPH_CSS: &[u8] = include_bytes!("../assets/kinetic_graph.css");

#[derive(Debug, Clone, Serialize)]
pub struct GraphNodeDto {
    pub commit_oid: String,
    pub short_oid: String,
    pub change_uid: String,
    pub short_change_uid: String,
    pub subject: String,
    pub author: String,
    pub parents: Vec<String>,
    pub lane: usize,
    pub bookmarks: Vec<String>,
    pub is_working_copy: bool,
    pub is_trunk: bool,
    pub has_conflicts: bool,
    pub conflict_paths: Vec<String>,
    pub is_verified: bool,
    pub predecessor_count: usize,
    pub pr_number: Option<u64>,
    pub pr_state: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpLogDto {
    pub op_id: String,
    pub description: String,
    pub actor: String,
    pub workspace_id: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphRebaseRequest {
    pub source_oid: String,
    pub dest_oid: String,
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GraphUndoRequest {
    #[serde(default)]
    pub steps: Option<usize>,
    #[serde(default)]
    pub op_id: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvolutionVersionDto {
    pub commit_oid: String,
    pub cause: String,
    pub actor: String,
    pub timestamp_ms: u64,
    pub subject: String,
    pub changed_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TopologyLeaseDto {
    pub kind: String,
    pub name: String,
    pub holder: String,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConflictHotspotDto {
    pub commit_oid: String,
    pub change_uid: String,
    pub paths: Vec<String>,
}

fn first_subject(msg: &str) -> String {
    msg.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("(no subject)")
        .trim()
        .to_string()
}

#[derive(Default)]
struct GraphState {
    nodes: Vec<GraphNodeDto>,
    op_log: Vec<OpLogDto>,
    head_ops: Vec<String>,
    kinetic_enabled: bool,
}

fn synth_envelope_in_memory(repo: &Repository, oid: &Oid, commit: &Commit) -> KineticEnvelope {
    let uid = extract_change_id_trailer(&commit.message)
        .unwrap_or_else(|| ChangeUid::synthetic_for_commit(oid));
    let _ = repo;
    KineticEnvelope::new_draft(oid, uid)
}

fn collect_graph_state(repo: &Repository, limit: usize) -> Result<GraphState, String> {
    let kstore = KineticStore::open_readonly(repo.common_dir()).map_err(|e| e.to_string())?;
    let kinetic_enabled = kstore.is_some();
    let (head_ops, view) = match &kstore {
        Some(ks) => ks.journal().current_view().map_err(|e| e.to_string())?,
        None => (Vec::new(), RepoView::default()),
    };

    let mut seeds: Vec<Oid> = Vec::new();
    let mut seed_set: std::collections::HashSet<Oid> = std::collections::HashSet::new();
    for h in &view.visible_heads {
        if let Ok(o) = Oid::from_hex(h) {
            if repo.get_object(&o).is_ok() && seed_set.insert(o) {
                seeds.push(o);
            }
        }
    }
    for state in view.refs.values() {
        for hex in state.targets() {
            if let Ok(o) = Oid::from_hex(hex) {
                if repo.get_object(&o).is_ok() && seed_set.insert(o) {
                    seeds.push(o);
                }
            }
        }
    }

    let mut bookmarks_by_oid: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut trunk_oids: BTreeSet<String> = BTreeSet::new();
    for (rname, state) in &view.refs {
        if let Some(short) = rname.strip_prefix("refs/heads/") {
            for target in state.targets() {
                let entry = bookmarks_by_oid.entry(target.to_string()).or_default();
                if !entry.iter().any(|b| b == short) {
                    entry.push(short.to_string());
                }
                if matches!(short, "main" | "master" | "trunk") {
                    trunk_oids.insert(target.to_string());
                }
            }
        }
    }

    // Merge live Git refs/heads/* + HEAD purely in memory (zero disk writes on GET).
    if let Ok(live_heads) = repo.refs().list_refs("refs/heads/") {
        for (rname, oid) in live_heads {
            if repo.get_object(&oid).is_ok() && seed_set.insert(oid) {
                seeds.push(oid);
            }
            if let Some(short) = rname.strip_prefix("refs/heads/") {
                let hex = oid.to_hex();
                let entry = bookmarks_by_oid.entry(hex.clone()).or_default();
                if !entry.iter().any(|b| b == short) {
                    entry.push(short.to_string());
                }
                if matches!(short, "main" | "master" | "trunk") {
                    trunk_oids.insert(hex);
                }
            }
        }
    }
    if let Ok(head_oid) = repo.refs().resolve("HEAD") {
        if repo.get_object(&head_oid).is_ok() && seed_set.insert(head_oid) {
            seeds.push(head_oid);
        }
    }

    let dag = KineticDag::build_from_repo(repo, &seeds).map_err(|e| e.to_string())?;
    let all_oids = dag.all_oids();

    let wc_oid = view
        .workspaces
        .get("default")
        .map(|w| w.commit_oid.clone())
        .or_else(|| repo.refs().resolve("HEAD").ok().map(|o| o.to_hex()));

    let (v_commits, v_changes) = match &kstore {
        Some(ks) => verified_commit_and_change_sets(ks.common_dir()).unwrap_or_default(),
        None => (BTreeSet::new(), BTreeSet::new()),
    };
    let fstore = ForgeStore::load_shared(repo.common_dir());

    // Sort commits newest-first by commit timestamp then OID for deterministic layout.
    let mut ordered: Vec<(i64, String, Commit)> = Vec::new();
    for hex in all_oids {
        let Ok(oid) = Oid::from_hex(&hex) else {
            continue;
        };
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        if raw.kind != ObjectKind::Commit {
            continue;
        }
        if let Ok(commit) = Commit::decode(&raw.payload) {
            ordered.push((commit.committer.timestamp, hex, commit));
        }
    }
    ordered.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ordered.truncate(limit.clamp(1, 250));

    // Simple deterministic lane assignment: trunk stays lane 0, active branches get lanes 1..4.
    let mut lane_by_oid: BTreeMap<String, usize> = BTreeMap::new();
    let mut next_lane = 1usize;
    let mut nodes = Vec::with_capacity(ordered.len());
    for (_, hex, commit) in ordered {
        let Ok(oid) = Oid::from_hex(&hex) else {
            continue;
        };
        let env = match &kstore {
            Some(ks) => ks
                .get_or_synth_envelope(repo, &oid)
                .map_err(|e| e.to_string())?,
            None => synth_envelope_in_memory(repo, &oid, &commit),
        };
        let uid = env.change_uid.to_base32();
        let short_uid = uid[..8.min(uid.len())].to_string();
        let is_trunk = trunk_oids.contains(&hex) || env.visibility == Visibility::Public;
        let lane = if is_trunk {
            0
        } else if let Some(&l) = lane_by_oid.get(&hex) {
            l
        } else {
            let assigned = next_lane.min(4);
            next_lane = (next_lane % 4) + 1;
            lane_by_oid.insert(hex.clone(), assigned);
            assigned
        };
        if let Some(first_parent) = commit.parents.first() {
            lane_by_oid.entry(first_parent.to_hex()).or_insert(lane);
        }

        let conflict_paths: Vec<String> = match (&kstore, env.conflict_ref.as_deref()) {
            (Some(ks), Some(cid)) => ks
                .get_conflict_manifest(cid)
                .ok()
                .map(|m| m.paths.into_iter().map(|p| p.path).collect())
                .unwrap_or_default(),
            _ => Vec::new(),
        };

        let stack_branch = format!("arks/stack/{short_uid}");
        let bookmarks = bookmarks_by_oid.remove(&hex).unwrap_or_default();
        let matched_pr = fstore.pull_requests.iter().find(|pr| {
            pr.head_branch == stack_branch || bookmarks.iter().any(|b| b == &pr.head_branch)
        });

        nodes.push(GraphNodeDto {
            short_oid: hex[..8.min(hex.len())].to_string(),
            commit_oid: hex.clone(),
            short_change_uid: format!("k-{short_uid}"),
            is_working_copy: wc_oid.as_deref() == Some(hex.as_str()),
            is_trunk,
            has_conflicts: env.has_conflicts(),
            conflict_paths,
            is_verified: v_commits.contains(&hex) || v_changes.contains(&uid),
            predecessor_count: env.predecessors.len(),
            pr_number: matched_pr.map(|p| p.number),
            pr_state: matched_pr.map(|p| p.state.clone()),
            change_uid: uid,
            subject: first_subject(&commit.message),
            author: commit.author.name,
            parents: commit.parents.iter().map(|p| p.to_hex()).collect(),
            lane,
            bookmarks,
        });
    }

    let op_log: Vec<OpLogDto> = match &kstore {
        Some(ks) => ks
            .journal()
            .op_log(32)
            .unwrap_or_default()
            .into_iter()
            .map(|op| OpLogDto {
                op_id: op.op_id,
                description: op.description,
                actor: op.actor,
                workspace_id: op.workspace_id,
                timestamp_ms: op.timestamp_ms,
            })
            .collect(),
        None => Vec::new(),
    };

    Ok(GraphState {
        nodes,
        op_log,
        head_ops,
        kinetic_enabled,
    })
}

/// Handle `GET /api/v1/kinetic/graph`.
pub fn api_get_graph(repo: &Repository, query: &str) -> HttpResponse {
    let limit = query
        .split('&')
        .find_map(|p| p.strip_prefix("limit="))
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(100);
    match collect_graph_state(repo, limit) {
        Ok(state) => json_response(
            200,
            &serde_json::json!({
                "ok": true,
                "kinetic_enabled": state.kinetic_enabled,
                "nodes": state.nodes,
                "op_log": state.op_log,
                "head_ops": state.head_ops,
            }),
        ),
        Err(e) => json_response(500, &serde_json::json!({"ok": false, "error": e})),
    }
}

/// Handle `POST /api/v1/kinetic/graph/rebase` — non-blocking algebraic rebase via `K-Merge`.
pub fn api_post_graph_rebase(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let fstore = ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return corrupt_store_json_response();
    }
    let parsed: GraphRebaseRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": format!("invalid JSON: {e}")}),
            );
        }
    };
    let Ok(mut mut_repo) = Repository::open(repo.common_dir()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "repository unavailable"}),
        );
    };
    let guard = match acquire_repo_ref_lock(mut_repo.common_dir()) {
        Ok(g) => g,
        Err(e) => {
            return json_response(
                503,
                &serde_json::json!({"ok": false, "error": format!("ref gate lock error: {e}")}),
            );
        }
    };
    let kstore = match KineticStore::open(mut_repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    let _ = kstore.reconcile_external_git(&mut_repo, "web-ui");
    let (heads, mut view) = match kstore.journal().current_view() {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let Some(source_oid) = resolve_oid_or_ref(&mut_repo, &parsed.source_oid) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": format!("unknown source_oid `{}`", parsed.source_oid)}),
        );
    };
    let Some(dest_oid) = resolve_oid_or_ref(&mut_repo, &parsed.dest_oid) else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": format!("unknown dest_oid `{}`", parsed.dest_oid)}),
        );
    };
    if source_oid == dest_oid {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "cannot rebase a commit onto itself"}),
        );
    }

    // Prevent DAG cycles: refuse rebasing an ancestor onto its own descendant.
    let mut dag_seeds = vec![source_oid, dest_oid];
    for h in &view.visible_heads {
        if let Ok(o) = Oid::from_hex(h) {
            dag_seeds.push(o);
        }
    }
    let dag = match KineticDag::build_from_repo(&mut_repo, &dag_seeds) {
        Ok(d) => d,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    if dag.is_ancestor(&source_oid.to_hex(), &dest_oid.to_hex()) {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "cycle detected: destination is a descendant of source"}),
        );
    }

    let source_commit = match mut_repo
        .get_object(&source_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
    {
        Some(c) => c,
        None => {
            return json_response(
                404,
                &serde_json::json!({"ok": false, "error": "source object is not a valid commit"}),
            );
        }
    };
    let old_base_oid = source_commit.parents.first().copied().unwrap_or(dest_oid);
    let actor = resolve_kinetic_actor(&fstore, req, parsed.actor.as_deref(), "web-ui");
    let pusher = pusher_from_http(&fstore, req);
    let resolvers = ResolverRegistry::default();

    let (new_oid, new_env, outcome) = match kstore.rebase_commit_algebraic(
        &mut mut_repo,
        &source_oid,
        &old_base_oid,
        &dest_oid,
        &actor,
        MutationCause::Rebase,
        SameChangePolicy::Accept,
        &resolvers,
        true,
    ) {
        Ok(res) => res,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    let has_conflicts = outcome
        .conflict_manifest
        .as_ref()
        .is_some_and(|m| !m.is_empty());
    let conflict_paths: Vec<String> = outcome
        .conflict_manifest
        .map(|m| m.paths.into_iter().map(|p| p.path).collect())
        .unwrap_or_default();

    // Update K-Journal view + any branches/workspaces pointing to `source_oid`.
    let mut rewrites: BTreeMap<String, String> = BTreeMap::new();
    rewrites.insert(source_oid.to_hex(), new_oid.to_hex());

    // Restack linear descendants of `source_oid` automatically (non-blocking).
    let mut restacked_count = 0usize;
    let mut prev_old = source_oid;
    let mut prev_new = new_oid;
    let mut cur_children = dag.children_of(&prev_old.to_hex());
    while cur_children.len() == 1 {
        let child_hex = cur_children[0].clone();
        let Ok(child_oid) = Oid::from_hex(&child_hex) else {
            break;
        };
        if let Ok((new_child, new_child_env, _)) = kstore.rebase_commit_algebraic(
            &mut mut_repo,
            &child_oid,
            &prev_old,
            &prev_new,
            &actor,
            MutationCause::Restack,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        ) {
            rewrites.insert(child_hex.clone(), new_child.to_hex());
            view.visible_heads.remove(&child_hex);
            view.visible_heads.insert(new_child.to_hex());
            view.change_index.insert(
                new_child_env.change_uid.to_base32(),
                vec![new_child.to_hex()],
            );
            prev_old = child_oid;
            prev_new = new_child;
            restacked_count += 1;
            cur_children = dag.children_of(&child_hex);
        } else {
            break;
        }
    }

    view.visible_heads.remove(&source_oid.to_hex());
    view.visible_heads.insert(new_oid.to_hex());
    view.change_index
        .insert(new_env.change_uid.to_base32(), vec![new_oid.to_hex()]);

    // Collect ref updates and pre-validate against RefUpdateGate before mutating refs or journal.
    let mut ref_updates: Vec<GatedRefUpdate> = Vec::new();
    for (rname, state) in &mut view.refs {
        if let RefState::Resolved(old_target) = state {
            if let Some(new_target) = rewrites.get(old_target) {
                if rname.starts_with("refs/heads/") {
                    if let Ok(o) = Oid::from_hex(new_target) {
                        let cur_tip = mut_repo.refs().resolve(rname).ok();
                        ref_updates.push(GatedRefUpdate {
                            refname: rname.clone(),
                            old_oid: cur_tip,
                            new_oid: Some(o),
                            allow_non_ff: true,
                            pusher: pusher.clone(),
                            allow_internal_arks_ref: false,
                            trigger_ci: true,
                        });
                    }
                }
                *old_target = new_target.clone();
            }
        }
    }
    for upd in &ref_updates {
        if let Err(rej) = enforce_branch_rules_and_policy(&mut_repo, upd) {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
        if let Err(rej) = check_non_bare_deny_current_branch_with_default(
            &mut_repo,
            &upd.refname,
            upd.new_oid.as_ref(),
            true,
        ) {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
    }
    for upd in &ref_updates {
        if let Err(rej) =
            apply_gated_ref_update_locked_interactive_opts(&mut mut_repo, upd, &guard, false)
        {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
    }
    for ws in view.workspaces.values_mut() {
        if let Some(new_target) = rewrites.get(&ws.commit_oid) {
            ws.commit_oid = new_target.clone();
        }
    }

    let op_id = match kstore.journal().commit_op(
        heads,
        &view,
        &actor,
        "web-ui",
        vec![
            "arks".into(),
            "ui".into(),
            "rebase".into(),
            source_oid.to_hex(),
            dest_oid.to_hex(),
        ],
        format!(
            "ui rebase {} onto {}",
            &source_oid.to_hex()[..8],
            &dest_oid.to_hex()[..8]
        ),
    ) {
        Ok(op) => op.op_id,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "source_oid": source_oid.to_hex(),
            "dest_oid": dest_oid.to_hex(),
            "new_oid": new_oid.to_hex(),
            "change_uid": new_env.change_uid.to_base32(),
            "has_conflicts": has_conflicts,
            "conflict_paths": conflict_paths,
            "restacked_count": restacked_count,
            "op_id": op_id,
        }),
    )
}

/// Handle `POST /api/v1/kinetic/graph/undo` — visual `K-Journal` undo or point-in-time restore.
pub fn api_post_graph_undo(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let fstore = ForgeStore::load_shared(repo.common_dir());
    if fstore.corrupt {
        return corrupt_store_json_response();
    }
    let parsed: GraphUndoRequest = serde_json::from_slice(&req.body).unwrap_or(GraphUndoRequest {
        steps: Some(1),
        op_id: None,
        actor: None,
    });
    let Ok(mut mut_repo) = Repository::open(repo.common_dir()) else {
        return json_response(
            500,
            &serde_json::json!({"ok": false, "error": "repository unavailable"}),
        );
    };
    let guard = match acquire_repo_ref_lock(mut_repo.common_dir()) {
        Ok(g) => g,
        Err(e) => {
            return json_response(
                503,
                &serde_json::json!({"ok": false, "error": format!("ref gate lock error: {e}")}),
            );
        }
    };
    let kstore = match KineticStore::open(mut_repo.common_dir()) {
        Ok(k) => k,
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    // Reconcile any external Git ref moves before computing the undo target (`INT-S08`).
    let _ = kstore.reconcile_external_git(&mut_repo, "web-ui");

    let actor = resolve_kinetic_actor(&fstore, req, parsed.actor.as_deref(), "web-ui");
    let pusher = pusher_from_http(&fstore, req);

    // Preview target view and pre-validate changed refs before committing the undo op.
    let target_view = if let Some(ref target_op) = parsed.op_id {
        match kstore.journal().load_at_op(target_op) {
            Ok((_, view)) => view,
            Err(e) => {
                return json_response(
                    400,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        }
    } else {
        let steps = parsed.steps.unwrap_or(1).max(1);
        match kstore
            .journal()
            .preview_undo(steps)
            .and_then(|p| kstore.journal().load_at_op(&p.target_op_id))
        {
            Ok((_, view)) => view,
            Err(e) => {
                return json_response(
                    400,
                    &serde_json::json!({"ok": false, "error": e.to_string()}),
                );
            }
        }
    };

    let mut planned_updates: Vec<GatedRefUpdate> = Vec::new();
    for (rname, state) in &target_view.refs {
        if rname.starts_with("refs/heads/") {
            if let RefState::Resolved(hex) = state {
                if let Ok(oid) = Oid::from_hex(hex) {
                    let cur = mut_repo.refs().resolve(rname).ok();
                    if cur == Some(oid) {
                        continue;
                    }
                    planned_updates.push(GatedRefUpdate {
                        refname: rname.clone(),
                        old_oid: cur,
                        new_oid: Some(oid),
                        allow_non_ff: true,
                        pusher: pusher.clone(),
                        allow_internal_arks_ref: false,
                        trigger_ci: true,
                    });
                }
            }
        }
    }
    for upd in &planned_updates {
        if let Err(rej) = enforce_branch_rules_and_policy(&mut_repo, upd) {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
        if let Err(rej) = check_non_bare_deny_current_branch_with_default(
            &mut_repo,
            &upd.refname,
            upd.new_oid.as_ref(),
            true,
        ) {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
    }

    // Apply all changed refs through RefUpdateGate before committing the journal undo op.
    let mut restored_refs = 0usize;
    for upd in &planned_updates {
        if let Err(rej) =
            apply_gated_ref_update_locked_interactive_opts(&mut mut_repo, upd, &guard, false)
        {
            return json_response(
                rej.http_status(),
                &serde_json::json!({"ok": false, "error": rej.message()}),
            );
        }
        restored_refs += 1;
    }

    let op_res = if let Some(ref target_op) = parsed.op_id {
        kstore.journal().restore_op(target_op, &actor, "web-ui")
    } else {
        kstore
            .journal()
            .undo(parsed.steps.unwrap_or(1).max(1), &actor, "web-ui")
    };
    let (op, _restored_view) = match op_res {
        Ok(r) => r,
        Err(e) => {
            return json_response(
                400,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };

    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "op_id": op.op_id,
            "description": op.description,
            "restored_refs": restored_refs,
        }),
    )
}

/// Handle `GET /api/v1/kinetic/evolution/<change_uid>` — evolution history & inter-diff.
/// Read-only (`INT-S07`): never initializes `.git/arks/kinetic/` on classic repositories.
pub fn api_get_evolution(repo: &Repository, uid_query: &str) -> HttpResponse {
    let norm = uid_query
        .trim()
        .strip_prefix("k-")
        .unwrap_or(uid_query.trim())
        .to_ascii_lowercase();
    if norm.is_empty() {
        return json_response(
            400,
            &serde_json::json!({"ok": false, "error": "change_uid required"}),
        );
    }
    let kstore = match KineticStore::open_readonly(repo.common_dir()) {
        Ok(Some(k)) => k,
        Ok(None) => {
            return json_response(
                404,
                &serde_json::json!({
                    "ok": false,
                    "kinetic_enabled": false,
                    "error": format!("no revision matches ChangeUid `{uid_query}`")
                }),
            );
        }
        Err(e) => {
            return json_response(
                500,
                &serde_json::json!({"ok": false, "error": e.to_string()}),
            );
        }
    };
    let (_, view) = kstore.journal().current_view().unwrap_or_default();

    // Find matching ChangeUid across `view.change_index` or visible heads.
    let mut matched_uid: Option<String> = None;
    let mut current_oids: Vec<String> = Vec::new();
    for (uid, oids) in &view.change_index {
        if uid.to_ascii_lowercase().starts_with(&norm) {
            matched_uid = Some(uid.clone());
            current_oids = oids.clone();
            break;
        }
    }
    if matched_uid.is_none() {
        for hex in &view.visible_heads {
            if let Ok(oid) = Oid::from_hex(hex) {
                if let Ok(env) = kstore.get_or_synth_envelope(repo, &oid) {
                    let uid = env.change_uid.to_base32();
                    if uid.to_ascii_lowercase().starts_with(&norm) {
                        matched_uid = Some(uid);
                        current_oids.push(hex.clone());
                        break;
                    }
                }
            }
        }
    }

    let Some(full_uid) = matched_uid else {
        return json_response(
            404,
            &serde_json::json!({"ok": false, "error": format!("no revision matches ChangeUid `{uid_query}`")}),
        );
    };

    let mut versions: Vec<EvolutionVersionDto> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut prev_oid_for_diff: Option<Oid> = None;
    let mut cur_oid_for_diff: Option<Oid> = None;

    for hex in &current_oids {
        let Ok(oid) = Oid::from_hex(hex) else {
            continue;
        };
        let Ok(env) = kstore.get_or_synth_envelope(repo, &oid) else {
            continue;
        };
        for edge in &env.predecessors {
            if seen.insert(edge.old_commit_oid.clone()) {
                let old_o = Oid::from_hex(&edge.old_commit_oid).ok();
                let (subj, paths) = old_o
                    .as_ref()
                    .map(|o| commit_subject_and_paths(repo, o))
                    .unwrap_or_else(|| ("(pruned)".into(), Vec::new()));
                prev_oid_for_diff = old_o;
                versions.push(EvolutionVersionDto {
                    commit_oid: edge.old_commit_oid.clone(),
                    cause: format!("{:?}", edge.cause).to_ascii_lowercase(),
                    actor: edge.actor.clone(),
                    timestamp_ms: edge.timestamp_ms,
                    subject: subj,
                    changed_paths: paths,
                });
            }
        }
        if seen.insert(hex.clone()) {
            let (subj, paths) = commit_subject_and_paths(repo, &oid);
            cur_oid_for_diff = Some(oid);
            versions.push(EvolutionVersionDto {
                commit_oid: hex.clone(),
                cause: "current".into(),
                actor: env
                    .provenance
                    .as_ref()
                    .and_then(|p| p.session_id.clone())
                    .unwrap_or_else(|| "active".into()),
                timestamp_ms: 0,
                subject: subj,
                changed_paths: paths,
            });
        }
    }

    let inter_diff = match (prev_oid_for_diff, cur_oid_for_diff) {
        (Some(old_o), Some(new_o)) => render_simple_inter_diff(repo, &old_o, &new_o),
        _ => String::new(),
    };

    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "change_uid": full_uid,
            "versions": versions,
            "inter_diff": inter_diff,
        }),
    )
}

/// Handle `GET /api/v1/kinetic/topology` — Multi-Agent Swarm Topology JSON.
pub fn api_get_topology(repo: &Repository) -> HttpResponse {
    let common = repo.common_dir();
    let workspaces = list_workspace_records(common).unwrap_or_default();
    let attestations = list_attestations(common).unwrap_or_default();
    let leases = collect_topology_leases(common);
    let conflict_hotspots = collect_conflict_hotspots(repo);

    json_response(
        200,
        &serde_json::json!({
            "ok": true,
            "workspaces": workspaces,
            "leases": leases,
            "attestations": attestations,
            "conflict_hotspots": conflict_hotspots,
        }),
    )
}

fn collect_topology_leases(common_dir: &Path) -> Vec<TopologyLeaseDto> {
    let mut out = Vec::new();
    // 1. Scoped Intent Leases under canonical `.git/arks/leases/intent.json`.
    let intent_file = common_dir.join("arks").join("leases").join("intent.json");
    if let Ok(raw) = fs::read_to_string(&intent_file) {
        if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&raw) {
            for v in arr {
                out.push(TopologyLeaseDto {
                    kind: "intent".into(),
                    name: v
                        .get("resource_id")
                        .and_then(|s| s.as_str())
                        .unwrap_or("intent")
                        .to_string(),
                    holder: v
                        .get("holder")
                        .and_then(|s| s.as_str())
                        .unwrap_or("agent")
                        .to_string(),
                    scope: v
                        .get("workspace_id")
                        .and_then(|s| s.as_str())
                        .unwrap_or("*")
                        .to_string(),
                });
            }
        }
    }
    // 2. Server agent leases under canonical `.git/arks/leases/server/` + legacy `.git/arks-leases/`.
    let mut seen_server_leases = BTreeSet::new();
    for dir in [
        super::store::server_leases_dir(common_dir),
        super::store::legacy_server_leases_dir(common_dir),
    ] {
        if let Ok(rd) = fs::read_dir(&dir) {
            for ent in rd.flatten() {
                if ent.path().is_file() {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    if seen_server_leases.insert(name.clone()) {
                        out.push(TopologyLeaseDto {
                            kind: "lease-v1".into(),
                            name,
                            holder: "session".into(),
                            scope: "repo".into(),
                        });
                    }
                }
            }
        }
    }
    out
}

fn collect_conflict_hotspots(repo: &Repository) -> Vec<ConflictHotspotDto> {
    let Ok(Some(kstore)) = KineticStore::open_readonly(repo.common_dir()) else {
        return Vec::new();
    };
    let (_, view) = kstore.journal().current_view().unwrap_or_default();
    let mut hotspots = Vec::new();
    for hex in &view.visible_heads {
        if let Ok(oid) = Oid::from_hex(hex) {
            if let Ok(Some(env)) = kstore.get_envelope(&oid) {
                if let Some(cid) = env.conflict_ref.as_deref() {
                    if let Ok(manifest) = kstore.get_conflict_manifest(cid) {
                        hotspots.push(ConflictHotspotDto {
                            commit_oid: hex.clone(),
                            change_uid: env.change_uid.to_base32(),
                            paths: manifest.paths.into_iter().map(|p| p.path).collect(),
                        });
                    }
                }
            }
        }
    }
    hotspots
}

/// Render strict-CSP SSR page `GET /graph` (Interactive Kinetic Smartlog DAG + Undo Scrubber).
pub fn render_kinetic_graph(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let state = collect_graph_state(repo, 50).unwrap_or_default();
    let (nodes, op_log) = (state.nodes, state.op_log);
    let mut ssr_rows = String::new();
    for n in &nodes {
        let mut badges = String::new();
        for b in &n.bookmarks {
            badges.push_str(&format!(" <span class=\"badge\">{}</span>", html_escape(b)));
        }
        if n.has_conflicts {
            badges.push_str(" <span class=\"badge u-text-red\">CONFLICT</span>");
        }
        if n.is_verified {
            badges.push_str(" <span class=\"badge badge-green\">VERIFIED</span>");
        }
        ssr_rows.push_str(&format!(
            "<tr><td class=\"mono\">{}</td><td class=\"mono\">{}</td><td>{}{}</td><td class=\"muted\">{}</td></tr>",
            html_escape(&n.short_change_uid),
            html_escape(&n.short_oid),
            html_escape(&n.subject),
            badges,
            html_escape(&n.author),
        ));
    }
    if ssr_rows.is_empty() {
        ssr_rows.push_str("<tr><td colspan=\"4\" class=\"muted\">No commits yet.</td></tr>");
    }

    let body = format!(
        "<div id=\"kinetic-graph-root\" data-api-prefix=\"{m}\">\
           <div class=\"toolbar u-flex u-between u-items-center\">\
             <div><strong>Kinetic Smartlog Graph</strong> \
               <span class=\"muted\">{} revision(s) · {} op(s) · drag any draft onto a new base to rebase non-modally</span>\
             </div>\
             <div class=\"u-flex u-gap-2\">\
               <a class=\"btn\" href=\"{m}/stacks\">Stacks</a>\
               <a class=\"btn\" href=\"{m}/agents/topology\">Swarm Topology</a>\
               <button type=\"button\" id=\"kinetic-undo-btn\" class=\"btn\">Undo Last Op</button>\
               <button type=\"button\" id=\"kinetic-refresh-btn\" class=\"btn btn-primary\">Refresh</button>\
             </div>\
           </div>\
           <div id=\"kinetic-status-banner\" class=\"kg-banner kg-banner-ok\">\
             Zero-Node Kinetic Graph ready (strict CSP: script-src 'self').\
           </div>\
           <div class=\"kg-layout\">\
             <div class=\"card\">\
               <div class=\"card-header\"><strong>Interactive DAG (Drag-and-Drop Rebase)</strong></div>\
               <div class=\"card-body\" id=\"kinetic-dag-canvas\">\
                 <table class=\"tree-table\">\
                   <thead><tr><th>ChangeUid</th><th>Commit</th><th>Subject</th><th>Author</th></tr></thead>\
                   <tbody>{ssr_rows}</tbody>\
                 </table>\
               </div>\
             </div>\
             <div class=\"u-stack u-gap-4\">\
               <div class=\"card\">\
                 <div class=\"card-header\"><strong>ChangeUid Evolution &amp; Inter-Diff</strong></div>\
                 <div class=\"card-body\" id=\"kinetic-evolution-panel\">\
                   <div class=\"kg-muted\">Click any node to inspect ChangeUid evolution and inter-diff.</div>\
                 </div>\
               </div>\
               <div class=\"card\">\
                 <div class=\"card-header\"><strong>K-Journal Undo Timeline</strong></div>\
                 <div class=\"card-body\" id=\"kinetic-op-scrubber\">\
                   <div class=\"kg-muted\">{} operation(s) in journal.</div>\
                 </div>\
               </div>\
             </div>\
           </div>\
         </div>",
        nodes.len(),
        op_log.len(),
        op_log.len(),
    );

    super::render_page_ext(
        200,
        ctx,
        crate::web::ui::shell::RepoTab::Custom("Graph"),
        &format!("Kinetic Graph — {}", ctx.name),
        &body,
        &["/assets/kinetic_graph.css"],
        &["/assets/kinetic_graph.js"],
    )
}

/// Render strict-CSP SSR page `GET /agents/topology` (Multi-Agent Swarm Topology).
pub fn render_agent_topology(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let common = repo.common_dir();
    let workspaces = list_workspace_records(common).unwrap_or_default();
    let leases = collect_topology_leases(common);
    let attestations = list_attestations(common).unwrap_or_default();
    let hotspots = collect_conflict_hotspots(repo);

    let mut ws_rows = String::new();
    for ws in &workspaces {
        ws_rows.push_str(&format!(
            "<tr><td><strong>{}</strong></td><td><span class=\"badge\">{:?}</span></td>\
             <td class=\"mono\">{}</td><td class=\"muted\">{}</td></tr>",
            html_escape(&ws.workspace_id),
            ws.tier,
            html_escape(&ws.current_commit_oid[..10.min(ws.current_commit_oid.len())]),
            html_escape(ws.profile.as_deref().unwrap_or("full")),
        ));
    }
    if ws_rows.is_empty() {
        ws_rows.push_str("<tr><td colspan=\"4\" class=\"muted\">No spawned agent workspaces yet (`arks ws spawn`).</td></tr>");
    }

    let mut lease_rows = String::new();
    for l in &leases {
        lease_rows.push_str(&format!(
            "<tr><td><span class=\"badge\">{}</span></td><td class=\"mono\">{}</td><td>{}</td><td class=\"mono\">{}</td></tr>",
            html_escape(&l.kind),
            html_escape(&l.name),
            html_escape(&l.holder),
            html_escape(&l.scope),
        ));
    }
    if lease_rows.is_empty() {
        lease_rows
            .push_str("<tr><td colspan=\"4\" class=\"muted\">0 active intent leases.</td></tr>");
    }

    let mut att_rows = String::new();
    for a in attestations.iter().take(25) {
        let badge = if a.exit_code == 0 {
            "<span class=\"badge badge-green\">PASS</span>"
        } else {
            "<span class=\"badge u-text-red\">FAIL</span>"
        };
        att_rows.push_str(&format!(
            "<tr><td class=\"mono\">k-{}</td><td class=\"mono\">{}</td><td>{}</td><td>{badge}</td></tr>",
            html_escape(&a.change_uid[..8.min(a.change_uid.len())]),
            html_escape(&a.policy_id),
            html_escape(&a.actor),
        ));
    }
    if att_rows.is_empty() {
        att_rows.push_str("<tr><td colspan=\"4\" class=\"muted\">No verification attestations recorded yet.</td></tr>");
    }

    let mut hot_rows = String::new();
    for h in &hotspots {
        hot_rows.push_str(&format!(
            "<tr><td class=\"mono\">k-{}</td><td class=\"mono\">{}</td><td class=\"mono\">{}</td></tr>",
            html_escape(&h.change_uid[..8.min(h.change_uid.len())]),
            html_escape(&h.commit_oid[..10.min(h.commit_oid.len())]),
            html_escape(&h.paths.join(", ")),
        ));
    }
    if hot_rows.is_empty() {
        hot_rows.push_str(
            "<tr><td colspan=\"3\" class=\"muted\">0 active conflict hotspots (clean).</td></tr>",
        );
    }

    let body = format!(
        "<div class=\"toolbar u-flex u-between\">\
           <div><strong>Multi-Agent Swarm Topology</strong> \
             <span class=\"muted\">{} workspaces · {} leases · {} attestations · {} hotspots</span>\
           </div>\
           <a class=\"btn\" href=\"{m}/graph\">Back to Kinetic Graph</a>\
         </div>\
         <div class=\"card u-mb-35\">\
           <div class=\"card-header\"><strong>Active Workspaces (Tier 1A / 1B / 3)</strong></div>\
           <table class=\"tree-table\"><thead><tr><th>Workspace</th><th>Tier</th><th>Head</th><th>Profile</th></tr></thead>\
           <tbody>{ws_rows}</tbody></table>\
         </div>\
         <div class=\"card u-mb-35\">\
           <div class=\"card-header\"><strong>Scoped Intent Leases</strong></div>\
           <table class=\"tree-table\"><thead><tr><th>Kind</th><th>Lease</th><th>Holder</th><th>Scope</th></tr></thead>\
           <tbody>{lease_rows}</tbody></table>\
         </div>\
         <div class=\"card u-mb-35\">\
           <div class=\"card-header\"><strong>Verification Attestations</strong></div>\
           <table class=\"tree-table\"><thead><tr><th>ChangeUid</th><th>Policy</th><th>Actor</th><th>Verdict</th></tr></thead>\
           <tbody>{att_rows}</tbody></table>\
         </div>\
         <div class=\"card\">\
           <div class=\"card-header\"><strong>Conflict Hotspots</strong></div>\
           <table class=\"tree-table\"><thead><tr><th>ChangeUid</th><th>Commit</th><th>Conflicted Paths</th></tr></thead>\
           <tbody>{hot_rows}</tbody></table>\
         </div>",
        workspaces.len(),
        leases.len(),
        attestations.len(),
        hotspots.len(),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Insights,
        &format!("Swarm Topology — {}", ctx.name),
        &body,
    )
}

/// Inject `<input type="hidden" name="_csrf" value="...">` immediately inside every
/// `<form ... method="post"...>` tag (case-insensitive) that does not already carry `_csrf`.
pub(crate) fn inject_csrf_into_post_forms(html: &str, csrf_token: &str) -> String {
    let hidden = format!(
        "<input type=\"hidden\" name=\"_csrf\" value=\"{}\" />",
        html_escape(csrf_token)
    );
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(html.len() + 256);
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        let Some(rel_start) = lower[cursor..].find("<form") else {
            out.push_str(&html[cursor..]);
            break;
        };
        let form_start = cursor + rel_start;
        // Ensure `<form` is followed by ASCII whitespace or `>`.
        let after_tag_name = form_start + 5;
        let valid_form_tag = lower_bytes
            .get(after_tag_name)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>');
        if !valid_form_tag {
            out.push_str(&html[cursor..after_tag_name]);
            cursor = after_tag_name;
            continue;
        }
        let Some(rel_gt) = html[form_start..].find('>') else {
            out.push_str(&html[cursor..]);
            break;
        };
        let tag_end = form_start + rel_gt + 1;
        out.push_str(&html[cursor..tag_end]);

        let tag_lower = &lower[form_start..tag_end];
        let is_post = tag_lower.contains("method=\"post\"")
            || tag_lower.contains("method='post'")
            || tag_lower.contains("method=post ")
            || tag_lower.contains("method=post>");

        if is_post {
            let form_close = lower[tag_end..]
                .find("</form>")
                .map(|r| tag_end + r)
                .unwrap_or(html.len());
            let body_lower = &lower[tag_end..form_close];
            if !body_lower.contains("name=\"_csrf\"") && !body_lower.contains("name='_csrf'") {
                out.push_str(&hidden);
            }
        }
        cursor = tag_end;
    }
    out
}

/// Build a dedicated loopback [`PageHandler`] for `arks ui` with mandatory per-process
/// CSRF token enforcement on every state-mutating request.
pub fn local_kinetic_ui_page_handler(
    git_dir: impl Into<PathBuf>,
    local_csrf_token: String,
) -> PageHandler {
    let dir = git_dir.into();
    Arc::new(move |req: &HttpRequest| {
        // Redirect `/` to `/graph` for instant local Kinetic Graph UX.
        if req.method == "GET" && (req.path == "/" || req.path.is_empty()) {
            return Some(redirect_see_other("/graph"));
        }

        // Enforce strict local CSRF token + Origin check on all state-mutating requests.
        if !matches!(req.method.as_str(), "GET" | "HEAD" | "OPTIONS") {
            if let (Some(origin), Some(host)) = (req.origin.as_deref(), req.host.as_deref()) {
                let origin_host = origin
                    .strip_prefix("http://")
                    .or_else(|| origin.strip_prefix("https://"))
                    .unwrap_or(origin)
                    .split('/')
                    .next()
                    .unwrap_or("");
                if !origin_host.eq_ignore_ascii_case(host.trim()) {
                    return Some(HttpResponse {
                        status: 403,
                        content_type: "application/json; charset=utf-8".into(),
                        body: b"{\"ok\":false,\"error\":\"Forbidden: cross-origin POST rejected\"}"
                            .to_vec(),
                        www_authenticate: None,
                        extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                    });
                }
            }
            let form = super::store::parse_form_urlencoded(&req.body);
            let provided = form
                .get("_csrf")
                .cloned()
                .or_else(|| {
                    serde_json::from_slice::<serde_json::Value>(&req.body)
                        .ok()
                        .and_then(|v| v.get("_csrf").and_then(|c| c.as_str()).map(String::from))
                })
                .unwrap_or_default();
            let valid = provided.len() == local_csrf_token.len()
                && bool::from(provided.as_bytes().ct_eq(local_csrf_token.as_bytes()));
            if !valid {
                return Some(HttpResponse {
                    status: 403,
                    content_type: "application/json; charset=utf-8".into(),
                    body: b"{\"ok\":false,\"error\":\"Forbidden: missing or invalid local UI CSRF token\"}"
                        .to_vec(),
                    www_authenticate: None,
                    extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
                });
            }
        }

        let mut resp = super::handle_web_ui_with_actions(&dir, req, false)?;
        if resp.content_type.starts_with("text/html") {
            if let Ok(html) = String::from_utf8(resp.body.clone()) {
                let meta = format!(
                    "<meta name=\"arks-csrf\" content=\"{}\">",
                    html_escape(&local_csrf_token)
                );
                let with_meta = if let Some(pos) = html.find("</head>") {
                    let mut injected = String::with_capacity(html.len() + meta.len());
                    injected.push_str(&html[..pos]);
                    injected.push_str(&meta);
                    injected.push_str(&html[pos..]);
                    injected
                } else {
                    html
                };
                let with_forms = inject_csrf_into_post_forms(&with_meta, &local_csrf_token);
                resp.body = with_forms.into_bytes();
            }
        }
        Some(resp)
    })
}

/// Generate a 192-bit CSPRNG CSRF token for local `arks ui`.
pub fn generate_local_ui_csrf_token() -> String {
    super::auth_api::generate_token("arks_ui_csrf_")
}

fn resolve_oid_or_ref(repo: &Repository, raw: &str) -> Option<Oid> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(oid) = Oid::from_hex(trimmed) {
        if repo.get_object(&oid).is_ok() {
            return Some(oid);
        }
    }
    for cand in [
        trimmed.to_string(),
        format!("refs/heads/{trimmed}"),
        format!("refs/tags/{trimmed}"),
    ] {
        if let Ok(oid) = repo.refs().resolve(&cand) {
            return Some(oid);
        }
    }
    None
}

fn commit_subject_and_paths(repo: &Repository, oid: &Oid) -> (String, Vec<String>) {
    let Ok(raw) = repo.get_object(oid) else {
        return ("(missing)".into(), Vec::new());
    };
    let Ok(commit) = Commit::decode(&raw.payload) else {
        return ("(invalid commit)".into(), Vec::new());
    };
    let subject = first_subject(&commit.message);
    let cur_files = flatten_tree_blobs(repo, commit.tree);
    let parent_files = commit
        .parents
        .first()
        .and_then(|p| repo.get_object(p).ok())
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|pc| flatten_tree_blobs(repo, pc.tree))
        .unwrap_or_default();

    let mut changed = Vec::new();
    for (p, o) in &cur_files {
        if parent_files.get(p) != Some(o) {
            changed.push(p.clone());
        }
    }
    for p in parent_files.keys() {
        if !cur_files.contains_key(p) {
            changed.push(p.clone());
        }
    }
    changed.sort();
    (subject, changed)
}

fn flatten_tree_blobs(repo: &Repository, tree_oid: Oid) -> BTreeMap<String, Oid> {
    let mut out = BTreeMap::new();
    let kind = repo.oid_kind();
    flatten_rec(repo, kind, tree_oid, "", &mut out);
    out
}

fn flatten_rec(
    repo: &Repository,
    kind: OidKind,
    tree_oid: Oid,
    prefix: &str,
    out: &mut BTreeMap<String, Oid>,
) {
    let Ok(raw) = repo.get_object(&tree_oid) else {
        return;
    };
    if raw.kind != ObjectKind::Tree {
        return;
    }
    let Ok(tree) = Tree::decode(&raw.payload, kind) else {
        return;
    };
    for ent in tree.entries {
        let full = if prefix.is_empty() {
            ent.name
        } else {
            format!("{prefix}/{}", ent.name)
        };
        if ent.mode.is_tree() {
            flatten_rec(repo, kind, ent.oid, &full, out);
        } else {
            out.insert(full, ent.oid);
        }
    }
}

fn render_simple_inter_diff(repo: &Repository, old_oid: &Oid, new_oid: &Oid) -> String {
    let old_tree = repo
        .get_object(old_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|c| flatten_tree_blobs(repo, c.tree))
        .unwrap_or_default();
    let new_tree = repo
        .get_object(new_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|c| flatten_tree_blobs(repo, c.tree))
        .unwrap_or_default();

    let mut paths: BTreeSet<String> = old_tree.keys().cloned().collect();
    paths.extend(new_tree.keys().cloned());

    let mut out = String::new();
    for path in paths {
        let a = old_tree.get(&path);
        let b = new_tree.get(&path);
        if a == b {
            continue;
        }
        out.push_str(&format!("--- a/{path}\n+++ b/{path}\n"));
        let a_txt = a
            .and_then(|o| repo.get_object(o).ok())
            .map(|r| String::from_utf8_lossy(&r.payload).into_owned())
            .unwrap_or_default();
        let b_txt = b
            .and_then(|o| repo.get_object(o).ok())
            .map(|r| String::from_utf8_lossy(&r.payload).into_owned())
            .unwrap_or_default();
        for line in a_txt.lines() {
            if !b_txt.lines().any(|l| l == line) {
                out.push_str(&format!("-{line}\n"));
            }
        }
        for line in b_txt.lines() {
            if !a_txt.lines().any(|l| l == line) {
                out.push_str(&format!("+{line}\n"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::store::{StackItemRecord, StackRecord};
    use arks_object::{RawObject, Signature, TreeEntry, TreeMode};
    use arks_store::ObjectStore as _;

    fn init_classic_repo() -> (tempfile::TempDir, PathBuf, Repository, Oid) {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "classic", "Classic").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let fmt = repo.object_format();
        let blob = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, b"hi\n".to_vec()))
            .unwrap();
        let tree = Tree::new(vec![TreeEntry {
            mode: TreeMode::File,
            name: "a.txt".into(),
            oid: blob,
        }])
        .unwrap();
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "dev".into(),
            email: "dev@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "seed commit\n".into(),
        };
        let oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &oid, None)
            .unwrap();
        (dir, bare, repo, oid)
    }

    #[test]
    fn get_kinetic_ui_routes_on_classic_repo_never_create_kinetic_sidecar() {
        let (_dir, _bare, repo, oid) = init_classic_repo();
        let ctx = RepoContext {
            name: "classic".into(),
            description: String::new(),
            default_branch: "main".into(),
            clone_url: "http://127.0.0.1/".into(),
            branches: vec![("main".into(), oid)],
            tags: Vec::new(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        };

        let g_api = api_get_graph(&repo, "");
        assert_eq!(g_api.status, 200);
        let gv: serde_json::Value = serde_json::from_slice(&g_api.body).unwrap();
        assert_eq!(gv["kinetic_enabled"], false);
        assert_eq!(gv["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(gv["nodes"][0]["commit_oid"], oid.to_hex());

        let g_html = render_kinetic_graph(&repo, &ctx);
        assert_eq!(g_html.status, 200);
        assert!(String::from_utf8_lossy(&g_html.body).contains("seed commit"));

        let top_html = render_agent_topology(&repo, &ctx);
        assert_eq!(top_html.status, 200);
        let top_api = api_get_topology(&repo);
        assert_eq!(top_api.status, 200);
        let evo = api_get_evolution(&repo, "aaaa");
        assert_eq!(evo.status, 404);

        assert!(!arks_kinetic::is_kinetic_enabled(repo.common_dir()));
        assert!(!repo.common_dir().join("arks").join("kinetic").exists());
    }

    #[test]
    fn inject_csrf_into_post_forms_handles_mixed_case_and_local_ui_stacks_page() {
        let sample = "<FORM class=\"x\" METHOD=\"POST\" action=\"/a\"><button>Go</button></FORM>\
                      <form method=\"get\" action=\"/b\"><button>Get</button></form>\
                      <form method='Post' action='/c'><input name=\"_csrf\" value=\"keep\"></form>";
        let injected = inject_csrf_into_post_forms(sample, "tok_123");
        assert!(injected.contains(
            "<FORM class=\"x\" METHOD=\"POST\" action=\"/a\"><input type=\"hidden\" name=\"_csrf\" value=\"tok_123\" />"
        ));
        assert!(
            !injected.contains(
                "<form method=\"get\" action=\"/b\"><input type=\"hidden\" name=\"_csrf\""
            )
        );
        // Does not duplicate when already present.
        assert_eq!(injected.matches("name=\"_csrf\"").count(), 2);

        // Verify local_kinetic_ui_page_handler injects hidden _csrf into `/stacks` POST forms.
        let (_dir, bare, repo, oid) = init_classic_repo();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.stacks.push(StackRecord {
                id: 1,
                title: "Stack 1".into(),
                trunk_branch: "main".into(),
                author: "dev".into(),
                items: vec![StackItemRecord {
                    change_uid: "aaaabbbbccccdddd".into(),
                    commit_oid: oid.to_hex(),
                    branch: "feat/one".into(),
                    base_branch: "main".into(),
                    pr_number: 1,
                    title: "One".into(),
                    state: "open".into(),
                }],
                created_at: 1,
                updated_at: 1,
            });
            st.commit().unwrap();
        }
        let handler = local_kinetic_ui_page_handler(&bare, "local_tok_abc".into());
        let resp = handler(&HttpRequest::new("GET", "/stacks", "", Vec::new())).unwrap();
        assert_eq!(resp.status, 200);
        let html = String::from_utf8(resp.body).unwrap();
        assert!(html.contains("<meta name=\"arks-csrf\" content=\"local_tok_abc\">"));
        assert!(html.contains("<input type=\"hidden\" name=\"_csrf\" value=\"local_tok_abc\" />"));
    }

    #[test]
    fn collect_topology_leases_reads_canonical_and_v1_and_ignores_unreleased_intents_dir() {
        let dir = tempfile::tempdir().unwrap();
        let common = dir.path();

        // 1. Canonical `.git/arks/leases/intent.json`.
        let leases_dir = common.join("arks").join("leases");
        fs::create_dir_all(&leases_dir).unwrap();
        fs::write(
            leases_dir.join("intent.json"),
            r#"[{"resource_id":"refs/heads/main","holder":"agent-a","workspace_id":"ws-1"}]"#,
        )
        .unwrap();

        // 2. Unreleased v2.0 `.git/arks/leases/intents/*.json` MUST be ignored.
        let intents_dir = leases_dir.join("intents");
        fs::create_dir_all(&intents_dir).unwrap();
        fs::write(
            intents_dir.join("stale.json"),
            r#"{"lease_id":"stale-intent","holder":"ghost","scope":"*"}"#,
        )
        .unwrap();

        // 3. Canonical server leases + GA v1.x `arks-leases/` (deduplicated by filename).
        let canonical_srv = super::super::store::server_leases_dir(common);
        let legacy_srv = super::super::store::legacy_server_leases_dir(common);
        fs::create_dir_all(&canonical_srv).unwrap();
        fs::create_dir_all(&legacy_srv).unwrap();
        fs::write(canonical_srv.join("shared.lease"), "v2").unwrap();
        fs::write(legacy_srv.join("shared.lease"), "v1").unwrap();
        fs::write(legacy_srv.join("legacy-only.lease"), "v1").unwrap();

        let leases = collect_topology_leases(common);
        assert!(
            leases.iter().any(|l| l.kind == "intent"
                && l.name == "refs/heads/main"
                && l.holder == "agent-a"),
            "canonical intent.json must be collected: {leases:?}"
        );
        assert!(
            !leases.iter().any(|l| l.name == "stale-intent"),
            "unreleased arks/leases/intents/ directory must be ignored: {leases:?}"
        );
        let srv_names: Vec<&str> = leases
            .iter()
            .filter(|l| l.kind == "lease-v1")
            .map(|l| l.name.as_str())
            .collect();
        assert_eq!(
            srv_names.len(),
            2,
            "duplicate server lease must be deduped: {srv_names:?}"
        );
        assert!(srv_names.contains(&"shared.lease"));
        assert!(srv_names.contains(&"legacy-only.lease"));
    }
}
