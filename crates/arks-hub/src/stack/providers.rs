//! Provider-specific Stacked PR submission, sync, and live badge orchestration.

use super::http::{
    arks_serve_kinetic_exchange, forge_http_exchange, list_github_pulls, list_gitlab_mrs,
};
use super::{
    LivePrBadge, StackCommitSpec, StackForgeProvider, StackSubmitOutcome, StackSyncOutcome,
    SubmittedStackItem, inject_pr_arks_meta, normalize_base, render_stack_table,
    upsert_stack_table_in_body, url_encode_project_path,
};
use std::collections::BTreeMap;

/// Submit or update a stack of commits as cascading Pull Requests / Merge Requests
/// (embedding `<!-- arks:meta {...} -->` lineage comments by default).
pub fn submit_stack(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    submit_stack_opts(provider, api_base, repo_slug, trunk, token, items, true)
}

/// Submit or update a stack of commits with explicit control over embedding
/// `<!-- arks:meta {...} -->` metadata in GitHub/GitLab PR/MR bodies.
pub fn submit_stack_opts(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    if items.is_empty() {
        return Err("stack has no commits to submit".into());
    }
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => {
            submit_stack_arks_serve(&base, repo_slug, trunk, token, items)
        }
        StackForgeProvider::GitHub => {
            submit_stack_github(&base, repo_slug, trunk, token, items, embed_pr_meta)
        }
        StackForgeProvider::GitLab => {
            submit_stack_gitlab(&base, repo_slug, trunk, token, items, embed_pr_meta)
        }
    }
}

fn submit_stack_arks_serve(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    let payload = serde_json::json!({
        "trunk_branch": trunk,
        "items": items.iter().map(|i| serde_json::json!({
            "change_uid": i.change_uid,
            "commit_oid": i.commit_oid,
            "branch": i.branch,
            "title": i.title,
            "body": i.body,
        })).collect::<Vec<_>>(),
    });
    let body_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let resp =
        arks_serve_kinetic_exchange(base, repo_slug, "POST", "stacks", token, Some(&body_str))?;
    if resp.status != 200 && resp.status != 201 {
        return Err(format!(
            "arks serve stack submit failed (HTTP {}): {}",
            resp.status, resp.body
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&resp.body).map_err(|e| format!("invalid arks serve JSON: {e}"))?;
    let stack = parsed
        .get("stack")
        .ok_or_else(|| "arks serve response missing `stack` field".to_string())?;
    let stack_id = stack.get("id").and_then(|v| v.as_u64());
    let raw_items = stack
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "arks serve stack missing `items` array".to_string())?;
    let mut out_items = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let pr_number = item.get("pr_number").and_then(|v| v.as_u64()).unwrap_or(0);
        let branch = item
            .get("branch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out_items.push(SubmittedStackItem {
            change_uid: item
                .get("change_uid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            commit_oid: item
                .get("commit_oid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            base_branch: item
                .get("base_branch")
                .and_then(|v| v.as_str())
                .unwrap_or(trunk)
                .to_string(),
            pr_number,
            state: item
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("open")
                .to_string(),
            title: item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            url: format!("{base}/pulls/{branch}"),
            branch,
        });
    }
    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::ArksServe,
        stack_id,
        trunk: trunk.to_string(),
        items: out_items,
    })
}

fn github_pr_effective_state(pr: &serde_json::Value) -> String {
    let merged = pr.get("merged_at").is_some_and(|v| !v.is_null())
        || pr.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
    if merged {
        "merged".to_string()
    } else {
        pr.get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("open")
            .to_ascii_lowercase()
    }
}

fn submit_stack_github(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    let slug = repo_slug.trim().trim_matches('/');
    if slug.is_empty() || !slug.contains('/') {
        return Err("GitHub stack submit requires `--repo owner/name`".into());
    }

    let existing = list_github_pulls(base, slug, token)?;
    let stack_change_uids: Vec<String> = items.iter().map(|i| i.change_uid.clone()).collect();

    let mut submitted = Vec::with_capacity(items.len());
    let mut remote_bodies = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let base_branch = prev_base.clone();
        // Prefer matching an open PR for this head branch over a closed/merged one.
        let found = existing
            .iter()
            .find(|pr| {
                pr.get("head")
                    .and_then(|h| h.get("ref"))
                    .and_then(|r| r.as_str())
                    == Some(spec.branch.as_str())
                    && github_pr_effective_state(pr) == "open"
            })
            .or_else(|| {
                existing.iter().find(|pr| {
                    pr.get("head")
                        .and_then(|h| h.get("ref"))
                        .and_then(|r| r.as_str())
                        == Some(spec.branch.as_str())
                })
            });

        let (pr_number, state, url, remote_body) = if let Some(pr) = found {
            let num = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let eff_state = github_pr_effective_state(pr);
            let existing_remote_body = pr
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Never PATCH already closed or merged PRs.
            let final_remote_body = if eff_state == "open" {
                let patch = serde_json::json!({
                    "title": spec.title,
                    "base": base_branch,
                });
                let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
                let patch_path = format!("/repos/{slug}/pulls/{num}");
                let presp = forge_http_exchange(
                    StackForgeProvider::GitHub,
                    base,
                    "PATCH",
                    &patch_path,
                    token,
                    Some(&patch_str),
                )?;
                if presp.status != 200 {
                    return Err(format!(
                        "GitHub PATCH PR #{num} failed (HTTP {}): {}",
                        presp.status, presp.body
                    ));
                }
                serde_json::from_str::<serde_json::Value>(&presp.body)
                    .ok()
                    .and_then(|v| v.get("body").and_then(|b| b.as_str()).map(String::from))
                    .unwrap_or(existing_remote_body)
            } else {
                existing_remote_body
            };

            let html_url = pr
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            (num, eff_state, html_url, final_remote_body)
        } else {
            let initial_body = if embed_pr_meta {
                inject_pr_arks_meta(
                    &spec.body,
                    &spec.change_uid,
                    &stack_change_uids,
                    &spec.commit_oid,
                )
            } else {
                spec.body.clone()
            };
            let create = serde_json::json!({
                "title": spec.title,
                "body": initial_body,
                "head": spec.branch,
                "base": base_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let create_path = format!("/repos/{slug}/pulls");
            let cresp = forge_http_exchange(
                StackForgeProvider::GitHub,
                base,
                "POST",
                &create_path,
                token,
                Some(&create_str),
            )?;
            if cresp.status != 200 && cresp.status != 201 {
                return Err(format!(
                    "GitHub POST PR for `{}` failed (HTTP {}): {}",
                    spec.branch, cresp.status, cresp.body
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cresp.body)
                .map_err(|e| format!("invalid GitHub create PR JSON: {e}"))?;
            let num = created.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let html_url = created
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            let created_body = created
                .get("body")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or(initial_body);
            (num, "open".to_string(), html_url, created_body)
        };

        let is_active =
            !state.eq_ignore_ascii_case("merged") && !state.eq_ignore_ascii_case("closed");
        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch: base_branch.clone(),
            pr_number,
            state,
            title: spec.title.clone(),
            url,
        });
        remote_bodies.push(remote_body);
        if is_active {
            prev_base = spec.branch.clone();
        }
    }

    // Second pass: inject synchronized stack navigation table (and optional `<!-- arks:meta -->`)
    // into OPEN PR bodies only, preserving existing remote PR prose outside the markers.
    for (idx, (sub, existing_remote_body)) in submitted.iter().zip(remote_bodies.iter()).enumerate()
    {
        if sub.state != "open" || sub.pr_number == 0 {
            continue;
        }
        let table = render_stack_table(trunk, &submitted, idx);
        let mut merged_body = upsert_stack_table_in_body(existing_remote_body, &table);
        if embed_pr_meta {
            merged_body = inject_pr_arks_meta(
                &merged_body,
                &sub.change_uid,
                &stack_change_uids,
                &sub.commit_oid,
            );
        }
        let patch = serde_json::json!({ "body": merged_body });
        let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
        let patch_path = format!("/repos/{slug}/pulls/{}", sub.pr_number);
        let _ = forge_http_exchange(
            StackForgeProvider::GitHub,
            base,
            "PATCH",
            &patch_path,
            token,
            Some(&patch_str),
        );
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitHub,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

fn gitlab_mr_normalized_state(mr: &serde_json::Value) -> String {
    let raw = mr
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("opened")
        .to_ascii_lowercase();
    if raw == "opened" {
        "open".to_string()
    } else {
        raw
    }
}

fn submit_stack_gitlab(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    let encoded_project = url_encode_project_path(repo_slug);
    if encoded_project.is_empty() {
        return Err("GitLab stack submit requires `--repo group/project`".into());
    }

    let existing = list_gitlab_mrs(base, &encoded_project, token)?;
    let stack_change_uids: Vec<String> = items.iter().map(|i| i.change_uid.clone()).collect();

    let mut submitted = Vec::with_capacity(items.len());
    let mut remote_descriptions = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let target_branch = prev_base.clone();
        // Prefer matching an open MR over a closed/merged one.
        let found = existing
            .iter()
            .find(|mr| {
                mr.get("source_branch").and_then(|s| s.as_str()) == Some(spec.branch.as_str())
                    && gitlab_mr_normalized_state(mr) == "open"
            })
            .or_else(|| {
                existing.iter().find(|mr| {
                    mr.get("source_branch").and_then(|s| s.as_str()) == Some(spec.branch.as_str())
                })
            });

        let (iid, state, web_url, remote_desc) = if let Some(mr) = found {
            let iid = mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let norm_state = gitlab_mr_normalized_state(mr);
            let existing_desc = mr
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Never PUT already closed or merged MRs.
            let final_desc = if norm_state == "open" {
                let upd = serde_json::json!({
                    "title": spec.title,
                    "target_branch": target_branch,
                });
                let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
                let put_path = format!("/api/v4/projects/{encoded_project}/merge_requests/{iid}");
                let presp = forge_http_exchange(
                    StackForgeProvider::GitLab,
                    base,
                    "PUT",
                    &put_path,
                    token,
                    Some(&upd_str),
                )?;
                if presp.status != 200 {
                    return Err(format!(
                        "GitLab PUT MR !{iid} failed (HTTP {}): {}",
                        presp.status, presp.body
                    ));
                }
                serde_json::from_str::<serde_json::Value>(&presp.body)
                    .ok()
                    .and_then(|v| {
                        v.get("description")
                            .and_then(|d| d.as_str())
                            .map(String::from)
                    })
                    .unwrap_or(existing_desc)
            } else {
                existing_desc
            };

            let url = mr
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            (iid, norm_state, url, final_desc)
        } else {
            let initial_desc = if embed_pr_meta {
                inject_pr_arks_meta(
                    &spec.body,
                    &spec.change_uid,
                    &stack_change_uids,
                    &spec.commit_oid,
                )
            } else {
                spec.body.clone()
            };
            let create = serde_json::json!({
                "title": spec.title,
                "description": initial_desc,
                "source_branch": spec.branch,
                "target_branch": target_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let post_path = format!("/api/v4/projects/{encoded_project}/merge_requests");
            let cresp = forge_http_exchange(
                StackForgeProvider::GitLab,
                base,
                "POST",
                &post_path,
                token,
                Some(&create_str),
            )?;
            if cresp.status != 200 && cresp.status != 201 {
                return Err(format!(
                    "GitLab POST MR for `{}` failed (HTTP {}): {}",
                    spec.branch, cresp.status, cresp.body
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cresp.body)
                .map_err(|e| format!("invalid GitLab create MR JSON: {e}"))?;
            let iid = created.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let url = created
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            let created_desc = created
                .get("description")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or(initial_desc);
            (iid, "open".to_string(), url, created_desc)
        };

        let is_active =
            !state.eq_ignore_ascii_case("merged") && !state.eq_ignore_ascii_case("closed");
        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch: target_branch.clone(),
            pr_number: iid,
            state,
            title: spec.title.clone(),
            url: web_url,
        });
        remote_descriptions.push(remote_desc);
        if is_active {
            prev_base = spec.branch.clone();
        }
    }

    // Second pass: inject synchronized stack table (and optional `<!-- arks:meta -->`)
    // into OPEN MR descriptions only, preserving remote MR prose outside the markers.
    for (idx, (sub, existing_remote_desc)) in
        submitted.iter().zip(remote_descriptions.iter()).enumerate()
    {
        if sub.state != "open" || sub.pr_number == 0 {
            continue;
        }
        let table = render_stack_table(trunk, &submitted, idx);
        let mut merged_desc = upsert_stack_table_in_body(existing_remote_desc, &table);
        if embed_pr_meta {
            merged_desc = inject_pr_arks_meta(
                &merged_desc,
                &sub.change_uid,
                &stack_change_uids,
                &sub.commit_oid,
            );
        }
        let upd = serde_json::json!({ "description": merged_desc });
        let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
        let put_path = format!(
            "/api/v4/projects/{encoded_project}/merge_requests/{}",
            sub.pr_number
        );
        let _ = forge_http_exchange(
            StackForgeProvider::GitLab,
            base,
            "PUT",
            &put_path,
            token,
            Some(&upd_str),
        );
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitLab,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

/// Sync stack state against the forge, detect merged PRs/MRs, and automatically
/// retarget remaining open PRs/MRs onto `trunk` or the lowest remaining open base.
pub fn sync_stack_with_forge(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSyncOutcome, String> {
    let base = normalize_base(api_base);
    let badges = fetch_live_pr_badges_inner(provider, &base, repo_slug, token, false)?;

    let mut merged_change_uids = Vec::new();
    let mut merged_branches = Vec::new();
    let mut open_specs: Vec<(StackCommitSpec, Option<LivePrBadge>)> = Vec::new();

    for spec in items {
        // Prefer an open badge if multiple historical PRs share a branch name.
        let badge = badges
            .iter()
            .find(|b| {
                ((!b.change_uid.is_empty() && b.change_uid == spec.change_uid)
                    || b.branch == spec.branch)
                    && b.pr_state.eq_ignore_ascii_case("open")
            })
            .or_else(|| {
                badges.iter().find(|b| {
                    (!b.change_uid.is_empty() && b.change_uid == spec.change_uid)
                        || b.branch == spec.branch
                })
            });
        if let Some(b) = badge {
            if b.pr_state.eq_ignore_ascii_case("merged") {
                merged_change_uids.push(spec.change_uid.clone());
                merged_branches.push(spec.branch.clone());
                continue;
            }
        }
        open_specs.push((spec.clone(), badge.cloned()));
    }

    // Retarget cascading base branches of remaining OPEN PRs/MRs only.
    let mut retargeted_prs = Vec::new();
    let mut open_items = Vec::new();
    let mut expected_base = trunk.to_string();

    for (spec, badge_opt) in &open_specs {
        if let Some(b) = badge_opt {
            let is_active = !b.pr_state.eq_ignore_ascii_case("merged")
                && !b.pr_state.eq_ignore_ascii_case("closed");
            if b.pr_state.eq_ignore_ascii_case("open")
                && b.base_branch != expected_base
                && b.pr_number > 0
            {
                match provider {
                    StackForgeProvider::GitHub => {
                        let slug = repo_slug.trim().trim_matches('/');
                        let patch = serde_json::json!({ "base": expected_base });
                        let body = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
                        let path = format!("/repos/{slug}/pulls/{}", b.pr_number);
                        let resp = forge_http_exchange(
                            StackForgeProvider::GitHub,
                            &base,
                            "PATCH",
                            &path,
                            token,
                            Some(&body),
                        )?;
                        if resp.status != 200 {
                            return Err(format!(
                                "GitHub retarget PR #{} failed (HTTP {}): {}",
                                b.pr_number, resp.status, resp.body
                            ));
                        }
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                    StackForgeProvider::GitLab => {
                        let proj = url_encode_project_path(repo_slug);
                        let upd = serde_json::json!({ "target_branch": expected_base });
                        let body = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
                        let path =
                            format!("/api/v4/projects/{proj}/merge_requests/{}", b.pr_number);
                        let resp = forge_http_exchange(
                            StackForgeProvider::GitLab,
                            &base,
                            "PUT",
                            &path,
                            token,
                            Some(&body),
                        )?;
                        if resp.status != 200 {
                            return Err(format!(
                                "GitLab retarget MR !{} failed (HTTP {}): {}",
                                b.pr_number, resp.status, resp.body
                            ));
                        }
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                    StackForgeProvider::ArksServe => {
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                }
            }
            open_items.push(SubmittedStackItem {
                change_uid: spec.change_uid.clone(),
                commit_oid: spec.commit_oid.clone(),
                branch: spec.branch.clone(),
                base_branch: if b.pr_state.eq_ignore_ascii_case("open") {
                    expected_base.clone()
                } else {
                    b.base_branch.clone()
                },
                pr_number: b.pr_number,
                state: b.pr_state.clone(),
                title: spec.title.clone(),
                url: String::new(),
            });
            if is_active {
                expected_base = spec.branch.clone();
            }
        }
    }

    Ok(StackSyncOutcome {
        provider,
        merged_change_uids,
        merged_branches,
        retargeted_prs,
        open_items,
    })
}

fn compute_github_review_decision(reviews: &[serde_json::Value]) -> Option<&'static str> {
    let mut latest_by_user: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut saw_valid_review_state = false;

    for (idx, rv) in reviews.iter().enumerate() {
        // Guard against naive prefix-matching mocks returning PR objects instead of reviews.
        if rv.get("head").is_some() && rv.get("base").is_some() {
            return None;
        }
        let Some(state_raw) = rv.get("state").and_then(|v| v.as_str()) else {
            continue;
        };
        let state_up = state_raw.to_ascii_uppercase();
        let reviewer = rv
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(|l| l.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("__anon_{idx}"));

        match state_up.as_str() {
            "APPROVED" => {
                saw_valid_review_state = true;
                latest_by_user.insert(reviewer, "APPROVED");
            }
            "CHANGES_REQUESTED" => {
                saw_valid_review_state = true;
                latest_by_user.insert(reviewer, "CHANGES_REQUESTED");
            }
            "DISMISSED" => {
                saw_valid_review_state = true;
                latest_by_user.remove(&reviewer);
            }
            "COMMENTED" | "PENDING" => {
                saw_valid_review_state = true;
            }
            _ => {}
        }
    }

    if !reviews.is_empty() && !saw_valid_review_state {
        return None;
    }
    if latest_by_user.values().any(|&s| s == "CHANGES_REQUESTED") {
        Some("CHANGES_REQUESTED")
    } else if latest_by_user.values().any(|&s| s == "APPROVED") {
        Some("APPROVED")
    } else {
        Some("REVIEW_REQUIRED")
    }
}

fn fetch_github_review_decision(
    base: &str,
    slug: &str,
    pr_number: u64,
    token: Option<&str>,
) -> Option<&'static str> {
    if pr_number == 0 {
        return None;
    }
    let path = format!("/repos/{slug}/pulls/{pr_number}/reviews?per_page=100");
    let resp =
        forge_http_exchange(StackForgeProvider::GitHub, base, "GET", &path, token, None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let reviews: Vec<serde_json::Value> = serde_json::from_str(&resp.body).ok()?;
    compute_github_review_decision(&reviews)
}

fn compute_github_check_runs_status(runs: &[serde_json::Value]) -> &'static str {
    if runs.is_empty() {
        return "none";
    }
    let mut has_failure = false;
    let mut has_pending = false;
    let mut has_success = false;
    for run in runs {
        let status = run
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if status != "completed" {
            has_pending = true;
            continue;
        }
        let conclusion = run
            .get("conclusion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match conclusion.as_str() {
            "failure" | "timed_out" | "cancelled" | "action_required" => has_failure = true,
            "success" | "neutral" | "skipped" => has_success = true,
            _ => has_pending = true,
        }
    }
    if has_failure {
        "failure"
    } else if has_pending {
        "pending"
    } else if has_success {
        "success"
    } else {
        "none"
    }
}

fn fetch_github_check_runs_status(
    base: &str,
    slug: &str,
    head_sha: &str,
    token: Option<&str>,
) -> Option<&'static str> {
    let sha = head_sha.trim();
    if sha.is_empty() {
        return None;
    }
    let path = format!("/repos/{slug}/commits/{sha}/check-runs?per_page=100");
    let resp =
        forge_http_exchange(StackForgeProvider::GitHub, base, "GET", &path, token, None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let runs = val.get("check_runs").and_then(|v| v.as_array())?;
    Some(compute_github_check_runs_status(runs))
}

/// Query live PR/MR numbers, states, review verdicts, and CI status for `arks sl --live`.
pub fn fetch_live_pr_badges(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
) -> Result<Vec<LivePrBadge>, String> {
    fetch_live_pr_badges_inner(provider, api_base, repo_slug, token, true)
}

fn fetch_live_pr_badges_inner(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
    include_github_subqueries: bool,
) -> Result<Vec<LivePrBadge>, String> {
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => {
            let resp = arks_serve_kinetic_exchange(&base, repo_slug, "GET", "badges", token, None)?;
            if resp.status != 200 {
                return Err(format!(
                    "arks serve badges failed (HTTP {}): {}",
                    resp.status, resp.body
                ));
            }
            let val: serde_json::Value = serde_json::from_str(&resp.body)
                .map_err(|e| format!("invalid badges JSON: {e}"))?;
            serde_json::from_value(
                val.get("badges")
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
            )
            .map_err(|e| format!("decode badges: {e}"))
        }
        StackForgeProvider::GitHub => {
            let slug = repo_slug.trim().trim_matches('/');
            let prs = list_github_pulls(&base, slug, token)?;
            let mut out = Vec::with_capacity(prs.len());
            for pr in prs {
                let branch = pr
                    .get("head")
                    .and_then(|h| h.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let head_sha = pr
                    .get("head")
                    .and_then(|h| h.get("sha"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let base_branch = pr
                    .get("base")
                    .and_then(|b| b.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let pr_state = github_pr_effective_state(&pr);
                let pr_number = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);

                let review_state = match pr
                    .get("review_decision")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(rd) => rd.to_ascii_lowercase(),
                    None if include_github_subqueries => {
                        fetch_github_review_decision(&base, slug, pr_number, token)
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "pending".to_string())
                    }
                    None => "pending".to_string(),
                };

                let ci_status = match pr
                    .get("ci_status")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(ci) => ci.to_ascii_lowercase(),
                    None if include_github_subqueries => {
                        fetch_github_check_runs_status(&base, slug, head_sha, token)
                            .unwrap_or("none")
                            .to_string()
                    }
                    None => "none".to_string(),
                };

                out.push(LivePrBadge {
                    change_uid: extract_uid_from_stack_branch(&branch).unwrap_or_default(),
                    branch,
                    pr_number,
                    pr_state,
                    base_branch,
                    review_state,
                    ci_status,
                    stack_id: None,
                });
            }
            Ok(out)
        }
        StackForgeProvider::GitLab => {
            let proj = url_encode_project_path(repo_slug);
            let mrs = list_gitlab_mrs(&base, &proj, token)?;
            let mut out = Vec::with_capacity(mrs.len());
            for mr in mrs {
                let branch = mr
                    .get("source_branch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let base_branch = mr
                    .get("target_branch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let pr_state = gitlab_mr_normalized_state(&mr);
                out.push(LivePrBadge {
                    change_uid: extract_uid_from_stack_branch(&branch).unwrap_or_default(),
                    branch,
                    pr_number: mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0),
                    pr_state,
                    base_branch,
                    review_state: mr
                        .get("detailed_merge_status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending")
                        .to_ascii_lowercase(),
                    ci_status: mr
                        .get("head_pipeline")
                        .and_then(|p| p.get("status"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("none")
                        .to_ascii_lowercase(),
                    stack_id: None,
                });
            }
            Ok(out)
        }
    }
}

fn extract_uid_from_stack_branch(branch: &str) -> Option<String> {
    branch
        .strip_prefix("arks/stack/")
        .map(|s| s.strip_prefix("k-").unwrap_or(s).to_ascii_lowercase())
}
