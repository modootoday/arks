//! `arks sl`: Concise Kinetic Smartlog renderer (supports `-r <revset>`, `--all`, `--live`, `--json`, `--at-op`).

use crate::cmd::kinetic::push_onto::resolve_remote_url;
use crate::cmd::kinetic::{
    build_revset_ctx, colocated, commit_subject, emit_kinetic_disabled_notice,
    evaluate_revset_with_git_fallback, load_view_and_dag, open_kinetic_if_enabled, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_hub::stack::{
    LivePrBadge, StackForgeProvider, derive_forge_endpoint_from_remote, fetch_live_pr_badges,
};
use arks_kinetic::cow_ws::load_workspace_share_cache;
use arks_kinetic::{
    LaneLandedBy, Visibility, lane_landed, list_lanes, list_workspace_records,
    verified_commit_and_change_sets,
};
use arks_object::Commit;
use arks_oid::Oid;
use arks_revset::evaluate;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
struct SmartlogLaneInfo {
    name: String,
    applied: bool,
    base_commit_oid: String,
    head_commit_oid: String,
    change_uid: String,
    owned_files_count: usize,
    owned_hunks_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    bookmark: Option<String>,
    /// Same decision as `arks lane retire` (`lane_landed`); omitted when not landed.
    #[serde(skip_serializing_if = "Option::is_none")]
    landed: Option<LaneLandedBy>,
    /// The lane has committed but `refs/arks/lanes/<name>` is gone; omitted otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ref_missing: bool,
}

#[derive(Debug, Clone, Serialize)]
struct SmartlogWorkspaceInfo {
    id: String,
    kind: &'static str,
    tier: String,
    commit_oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    #[serde(default)]
    locked: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    shared_cache_paths: Vec<String>,
}

#[derive(Debug, Serialize)]
struct SmartlogRow {
    commit_oid: String,
    short_oid: String,
    change_uid: String,
    short_change_uid: String,
    is_working_copy: bool,
    is_trunk: bool,
    has_conflicts: bool,
    is_verified: bool,
    is_leased: bool,
    bookmarks: Vec<String>,
    parents: Vec<String>,
    subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_pr: Option<LivePrBadge>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lanes: Vec<SmartlogLaneInfo>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    workspaces: Vec<SmartlogWorkspaceInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    head_detached_by: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reattach_hint: Option<String>,
}

pub fn cmd_sl(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks sl [-r <revset>] [--all] [--snapshot] [--live] [--remote <name|url>] [--provider arks|github|gitlab] [--repo <o/r>] [--json]\n\n\
             Render a concise Kinetic Smartlog DAG (read-only by default; pass `--snapshot` to snapshot working-copy edits; also `arks kinetic sl` or `arks log --smart`)."
        );
        return Ok(());
    }
    let mut revset_arg: Option<String> = None;
    let mut show_all = false;
    let mut snapshot_opt = false;
    let mut live_mode = false;
    let mut api_base_arg: Option<String> = None;
    let mut remote_arg: Option<String> = None;
    let mut provider_arg: Option<String> = None;
    let mut repo_slug_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" | "--revset" if i + 1 < args.len() => {
                revset_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "-r" | "--revset" => {
                return Err(CliError::Usage(format!(
                    "option `{}` requires a revset expression",
                    args[i]
                )));
            }
            s if s.starts_with("--revset=") => {
                revset_arg = Some(s["--revset=".len()..].to_string());
                i += 1;
            }
            "--all" => {
                show_all = true;
                i += 1;
            }
            "--snapshot" => {
                snapshot_opt = true;
                i += 1;
            }
            "--live" => {
                live_mode = true;
                i += 1;
            }
            "--api-base" if i + 1 < args.len() => {
                api_base_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--remote" | "-R" if i + 1 < args.len() => {
                remote_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--provider" if i + 1 < args.len() => {
                provider_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--repo" if i + 1 < args.len() => {
                repo_slug_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                token_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks sl`"
                )));
            }
        }
    }

    if snapshot_opt {
        colocated::preflight_mutation("sl --snapshot")?;
    }

    let Some((repo, kstore, _)) = open_kinetic_if_enabled(snapshot_opt)? else {
        return emit_kinetic_disabled_notice("sl", json_out);
    };
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);

    let default_expr = if show_all {
        "all()"
    } else {
        "trunk() | mutable() | @"
    };
    let expr = revset_arg.as_deref().unwrap_or(default_expr);
    let mut oids = evaluate_revset_with_git_fallback(expr, &repo, &ctx)?;

    let active_lanes = list_lanes(repo.common_dir()).unwrap_or_default();
    let registered_ws = list_workspace_records(repo.common_dir()).unwrap_or_default();
    let linked_wts = crate::cmd::worktree::list_linked_worktrees(&repo);

    // Ensure commits targeted by active lanes, linked worktrees, or workspaces are visible
    // in default Smartlog view when no explicit `-r` revset filter was requested.
    if revset_arg.is_none() {
        let mut present: BTreeSet<String> = oids.iter().map(Oid::to_hex).collect();
        let extra_hexes = active_lanes
            .iter()
            .map(|l| l.head_commit_oid.as_str())
            .chain(
                linked_wts
                    .iter()
                    .filter(|w| !w.is_main)
                    .map(|w| w.head_oid.as_str()),
            )
            .chain(registered_ws.iter().map(|w| w.current_commit_oid.as_str()));
        for hex in extra_hexes {
            if !present.contains(hex)
                && let Ok(oid) = Oid::from_hex(hex)
                && repo.get_object(&oid).is_ok()
                && present.insert(hex.to_string())
            {
                oids.push(oid);
            }
        }
    }

    let mut lanes_by_oid: BTreeMap<String, Vec<SmartlogLaneInfo>> = BTreeMap::new();
    for l in &active_lanes {
        lanes_by_oid
            .entry(l.head_commit_oid.clone())
            .or_default()
            .push(SmartlogLaneInfo {
                name: l.name.clone(),
                applied: l.applied,
                base_commit_oid: l.base_commit_oid.clone(),
                head_commit_oid: l.head_commit_oid.clone(),
                change_uid: l.change_uid.clone(),
                owned_files_count: l.owned_files.len(),
                owned_hunks_count: l.owned_hunks.len(),
                bookmark: l.bookmark.clone(),
                landed: lane_landed(&repo, l),
                ref_missing: arks_kinetic::lane_ref_missing(&repo, l),
            });
    }

    let mut ws_by_oid: BTreeMap<String, Vec<SmartlogWorkspaceInfo>> = BTreeMap::new();
    let mut seen_ws_ids: BTreeSet<String> = BTreeSet::new();
    for w in &registered_ws {
        let live_oid = colocated::linked_worktree_info_for_workspace(&repo, &w.workspace_id)
            .and_then(|info| info.head_oid)
            .unwrap_or_else(|| w.current_commit_oid.clone());
        let shared_cache_paths = load_workspace_share_cache(repo.common_dir(), &w.workspace_id)
            .ok()
            .flatten()
            .map(|m| m.shared_cache_paths)
            .unwrap_or_default();
        let tier = format!("{:?}", w.tier).to_ascii_lowercase();
        seen_ws_ids.insert(w.workspace_id.clone());
        seen_ws_ids.insert(format!("arks-{}", w.workspace_id));
        ws_by_oid
            .entry(live_oid.clone())
            .or_default()
            .push(SmartlogWorkspaceInfo {
                id: w.workspace_id.clone(),
                kind: "workspace",
                tier,
                commit_oid: live_oid,
                root_path: w.root_path.clone(),
                profile: w.profile.clone(),
                branch: None,
                locked: false,
                shared_cache_paths,
            });
    }
    for wt in &linked_wts {
        if wt.is_main || seen_ws_ids.contains(&wt.id) {
            continue;
        }
        ws_by_oid
            .entry(wt.head_oid.clone())
            .or_default()
            .push(SmartlogWorkspaceInfo {
                id: wt.id.clone(),
                kind: "worktree",
                tier: "physical".into(),
                commit_oid: wt.head_oid.clone(),
                root_path: Some(wt.path.clone()),
                profile: None,
                branch: wt.branch.clone(),
                locked: wt.locked,
                shared_cache_paths: Vec::new(),
            });
    }

    let trunk_set: BTreeSet<String> = evaluate("trunk()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    let wc_hex = colocated::current_wc_oid_for_repo(&repo, &view).map(|o| o.to_hex());
    let is_detached_head = colocated::current_symbolic_head(&repo).is_none();
    let reattach_branch = colocated::detect_reattach_branch_name(&repo);
    let (v_commits, v_changes) =
        verified_commit_and_change_sets(kstore.common_dir()).unwrap_or_default();

    // Optional live PR / review / CI badges (`arks sl --live`).
    let live_badges: Vec<LivePrBadge> = if live_mode {
        let remote_url = resolve_remote_url(&repo, remote_arg.as_deref())
            .ok()
            .map(|(_, u)| u)
            .unwrap_or_default();
        let provider_override = match provider_arg.as_deref() {
            Some(p) => Some(StackForgeProvider::parse(p).map_err(CliError::Usage)?),
            None => None,
        };
        if let Ok((provider, api_base, slug)) = derive_forge_endpoint_from_remote(
            &remote_url,
            provider_override,
            api_base_arg.as_deref(),
            repo_slug_arg.as_deref(),
        ) {
            let env_non_empty = |k: &str| std::env::var(k).ok().filter(|s| !s.trim().is_empty());
            let tok =
                token_arg
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| match provider {
                        StackForgeProvider::GitHub => env_non_empty("GITHUB_TOKEN")
                            .or_else(|| env_non_empty("ARKS_HUB_TOKEN")),
                        StackForgeProvider::GitLab => env_non_empty("GITLAB_TOKEN")
                            .or_else(|| env_non_empty("ARKS_HUB_TOKEN")),
                        StackForgeProvider::ArksServe => env_non_empty("ARKS_HUB_TOKEN")
                            .or_else(|| env_non_empty("GITHUB_TOKEN"))
                            .or_else(|| env_non_empty("GITLAB_TOKEN")),
                    });
            fetch_live_pr_badges(provider, &api_base, &slug, tok.as_deref()).unwrap_or_default()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    // Map commit OID -> bookmark/branch names.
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

    let mut rows = Vec::with_capacity(oids.len());
    for oid in &oids {
        let hex = oid.to_hex();
        let env = kstore
            .get_or_synth_envelope(&repo, oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let uid = env.change_uid.to_base32();
        let raw = repo.get_object(oid)?;
        let commit = Commit::decode(&raw.payload)?;
        let is_wc = wc_hex.as_deref() == Some(hex.as_str());
        let is_trunk = trunk_set.contains(&hex) || env.visibility == Visibility::Public;
        let is_verified = v_commits.contains(&hex) || v_changes.contains(&uid);
        let is_leased = ctx.active_leased_changes.contains(&uid);
        let bookmarks = bookmarks_by_oid.remove(&hex).unwrap_or_default();
        let short_uid = &uid[..8.min(uid.len())];
        let stack_branch = format!("arks/stack/{short_uid}");
        let live_pr = live_badges
            .iter()
            .find(|b| {
                (!b.change_uid.is_empty()
                    && (b.change_uid == uid || uid.starts_with(&b.change_uid)))
                    || b.branch == stack_branch
                    || bookmarks.iter().any(|bm| bm == &b.branch)
            })
            .cloned();

        let row_lanes = lanes_by_oid.remove(&hex).unwrap_or_default();
        let row_workspaces = ws_by_oid.remove(&hex).unwrap_or_default();
        let detached_by_draft = is_detached_head && is_wc && env.visibility == Visibility::Draft;
        let row_reattach_hint = if detached_by_draft {
            Some(format!("arks switch {reattach_branch}"))
        } else {
            None
        };

        rows.push(SmartlogRow {
            short_oid: hex[..8.min(hex.len())].to_string(),
            commit_oid: hex,
            short_change_uid: format!("k-{short_uid}"),
            change_uid: uid,
            is_working_copy: is_wc,
            is_trunk,
            has_conflicts: env.has_conflicts(),
            is_verified,
            is_leased,
            bookmarks,
            parents: commit.parents.iter().map(|p| p.to_hex()).collect(),
            subject: commit_subject(&commit.message),
            live_pr,
            lanes: row_lanes,
            workspaces: row_workspaces,
            head_detached_by: if detached_by_draft {
                Some("draft")
            } else {
                None
            },
            reattach_hint: row_reattach_hint,
        });
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }

    if rows.is_empty() {
        println!("(empty smartlog — create a draft with `arks draft` or commit)");
        return Ok(());
    }

    for (idx, row) in rows.iter().enumerate() {
        let glyph = if row.is_working_copy {
            "@"
        } else if row.is_trunk {
            "◆"
        } else {
            "○"
        };
        let mut badges = Vec::new();
        for b in &row.bookmarks {
            badges.push(format!("[{b}]"));
        }
        for l in &row.lanes {
            let state = if l.applied { "" } else { ":unapplied" };
            let landed = l
                .landed
                .map(|by| format!(":landed:{}", by.as_str()))
                .unwrap_or_default();
            let ref_missing = if l.ref_missing { ":ref-missing" } else { "" };
            badges.push(format!("[lane:{}{state}{landed}{ref_missing}]", l.name));
        }
        for w in &row.workspaces {
            let tag = if w.kind == "worktree" { "wt" } else { "ws" };
            badges.push(format!("[{tag}:{}({})]", w.id, w.tier));
        }
        if let Some(ref pr) = row.live_pr {
            badges.push(format!("[PR #{} {}]", pr.pr_number, pr.pr_state));
            if pr.review_state != "pending" && !pr.review_state.is_empty() {
                badges.push(format!("[REVIEW {}]", pr.review_state));
            }
            if pr.ci_status != "none" && !pr.ci_status.is_empty() {
                badges.push(format!("[CI {}]", pr.ci_status));
            }
        }
        if row.has_conflicts {
            badges.push("[CONFLICT]".to_string());
        }
        if row.is_verified {
            badges.push("[VERIFIED]".to_string());
        }
        if row.is_leased {
            badges.push("[LEASED]".to_string());
        }
        let badge_str = if badges.is_empty() {
            String::new()
        } else {
            format!(" {}", badges.join(" "))
        };
        println!(
            "{glyph}  {} {}{} {}",
            row.short_change_uid, row.short_oid, badge_str, row.subject
        );
        if idx + 1 < rows.len() {
            println!("│");
        }
    }
    let linked_count = linked_wts.iter().filter(|w| !w.is_main).count();
    if !active_lanes.is_empty() || !registered_ws.is_empty() || linked_count > 0 {
        println!(
            "\nConcurrency: {} virtual lane(s), {} linked worktree(s), {} workspace(s)",
            active_lanes.len(),
            linked_count,
            registered_ws.len()
        );
    }
    if let Some(row) = rows.iter().find(|r| r.head_detached_by.is_some())
        && let Some(ref hint) = row.reattach_hint
    {
        println!(
            "HEAD detached by Kinetic draft {}; run `{hint}` (or `arks swarm integrate ... --onto {reattach_branch}`) to reattach.",
            row.short_change_uid
        );
    }
    Ok(())
}
