//! Provider-specific Stacked PR submission, sync, and live badge orchestration.

use super::http::{
    MAX_FORGE_PAGES, arks_serve_kinetic_exchange, forge_http_exchange, github_graphql_exchange,
    list_github_pulls, list_gitlab_mr_notes, list_gitlab_mr_notes_if_supported, list_gitlab_mrs,
};
use super::{
    LivePrBadge, StackCommitSpec, StackForgeProvider, StackSubmitOutcome, StackSyncOutcome,
    SubmittedStackItem, extract_change_uid_from_pr_text, extract_pr_arks_meta, extract_pr_trailers,
    inject_pr_arks_meta, is_arks_meta_note, normalize_base, render_gitlab_meta_note,
    render_stack_table, upsert_stack_table_in_body, url_encode_project_path,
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

fn validate_forge_slug_chars(repo_slug: &str) -> Result<&str, String> {
    if repo_slug.bytes().any(|b| {
        b.is_ascii_whitespace() || matches!(b, b'\r' | b'\n' | b'\0' | b'?' | b'#' | b'\\')
    }) || repo_slug
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid repository slug `{repo_slug}`"));
    }
    let slug = repo_slug.trim_matches('/');
    if slug.is_empty()
        || slug.contains("..")
        || slug.split('/').any(|seg| seg.is_empty() || seg == ".")
    {
        return Err(format!("invalid repository slug `{repo_slug}`"));
    }
    Ok(slug)
}

pub(super) fn validate_github_slug(repo_slug: &str) -> Result<&str, String> {
    let slug = validate_forge_slug_chars(repo_slug)?;
    let Some((owner, name)) = slug.split_once('/') else {
        return Err("GitHub stack submit requires `--repo owner/name`".into());
    };
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return Err(format!(
            "invalid GitHub repository slug `{repo_slug}` (expected `owner/name`)"
        ));
    }
    Ok(slug)
}

pub(super) fn validate_gitlab_slug(repo_slug: &str) -> Result<&str, String> {
    let slug = validate_forge_slug_chars(repo_slug)?;
    if !slug.contains('/') && !slug.bytes().all(|b| b.is_ascii_digit()) {
        return Err("GitLab stack submit requires `--repo group/project`".into());
    }
    Ok(slug)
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
    let slug = validate_github_slug(repo_slug)?;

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
    let slug = validate_gitlab_slug(repo_slug)?;
    let encoded_project = url_encode_project_path(slug);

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
                .unwrap_or_else(|| format!("{base}/{slug}/-/merge_requests/{iid}"));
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
                .unwrap_or_else(|| format!("{base}/{slug}/-/merge_requests/{iid}"));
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
        if embed_pr_meta {
            upsert_gitlab_mr_meta_note(base, &encoded_project, token, sub, &stack_change_uids)?;
        }
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitLab,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

fn upsert_gitlab_mr_meta_note(
    base: &str,
    encoded_project: &str,
    token: Option<&str>,
    sub: &SubmittedStackItem,
    stack_change_uids: &[String],
) -> Result<(), String> {
    let Some(notes) =
        list_gitlab_mr_notes_if_supported(base, encoded_project, sub.pr_number, token)?
    else {
        return Ok(());
    };
    let note_body = render_gitlab_meta_note(&sub.change_uid, stack_change_uids, &sub.commit_oid);
    let existing_note = notes.iter().find(|n| {
        let body = n.get("body").and_then(|v| v.as_str()).unwrap_or("");
        is_arks_meta_note(body)
    });

    if let Some(note) = existing_note {
        let existing_body = note.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if existing_body.trim() == note_body.trim() {
            return Ok(());
        }
        if let Some(note_id) = note.get("id").and_then(|v| v.as_u64()) {
            let payload = serde_json::json!({ "body": note_body });
            let payload_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
            let put_path = format!(
                "/api/v4/projects/{encoded_project}/merge_requests/{}/notes/{note_id}",
                sub.pr_number
            );
            let resp = forge_http_exchange(
                StackForgeProvider::GitLab,
                base,
                "PUT",
                &put_path,
                token,
                Some(&payload_str),
            )?;
            if !matches!(resp.status, 200 | 201 | 404 | 405 | 501) {
                return Err(format!(
                    "GitLab PUT MR !{} note #{note_id} failed (HTTP {}): {}",
                    sub.pr_number, resp.status, resp.body
                ));
            }
            return Ok(());
        }
    }

    let payload = serde_json::json!({ "body": note_body });
    let payload_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let post_path = format!(
        "/api/v4/projects/{encoded_project}/merge_requests/{}/notes",
        sub.pr_number
    );
    let resp = forge_http_exchange(
        StackForgeProvider::GitLab,
        base,
        "POST",
        &post_path,
        token,
        Some(&payload_str),
    )?;
    if !matches!(resp.status, 200 | 201 | 404 | 405 | 501) {
        return Err(format!(
            "GitLab POST MR !{} note failed (HTTP {}): {}",
            sub.pr_number, resp.status, resp.body
        ));
    }
    Ok(())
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
        if let Some(b) = badge
            && b.pr_state.eq_ignore_ascii_case("merged")
        {
            merged_change_uids.push(spec.change_uid.clone());
            merged_branches.push(spec.branch.clone());
            continue;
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
                        let slug = validate_github_slug(repo_slug)?;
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
                        let slug = validate_gitlab_slug(repo_slug)?;
                        let proj = url_encode_project_path(slug);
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
    let slug = validate_github_slug(slug).ok()?;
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

pub(super) fn fetch_github_check_runs_status(
    base: &str,
    slug: &str,
    head_sha: &str,
    token: Option<&str>,
) -> Option<&'static str> {
    if !(4..=64).contains(&head_sha.len()) || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let slug = validate_github_slug(slug).ok()?;
    let path = format!("/repos/{slug}/commits/{head_sha}/check-runs?per_page=100");
    let resp =
        forge_http_exchange(StackForgeProvider::GitHub, base, "GET", &path, token, None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let runs = val.get("check_runs").and_then(|v| v.as_array())?;
    Some(compute_github_check_runs_status(runs))
}

const GITHUB_STACK_PRS_GRAPHQL: &str = "\
query ArksStackPullRequests($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(first: 100, after: $cursor, states: [OPEN, MERGED, CLOSED]) {
      pageInfo {
        hasNextPage
        endCursor
      }
      nodes {
        number
        state
        merged
        headRefName
        baseRefName
        headRefOid
        title
        body
        url
        reviewDecision
        commits(last: 1) {
          nodes {
            commit {
              statusCheckRollup {
                state
              }
            }
          }
        }
      }
    }
  }
}";

fn map_github_status_rollup(raw: Option<&str>) -> String {
    match raw.map(|s| s.trim().to_ascii_uppercase()).as_deref() {
        Some("SUCCESS") => "success".to_string(),
        Some("FAILURE" | "ERROR") => "failure".to_string(),
        Some("PENDING" | "EXPECTED") => "pending".to_string(),
        Some("") | None => "none".to_string(),
        Some(other) => other.to_ascii_lowercase(),
    }
}

fn map_github_graphql_pr_node(node: &serde_json::Value) -> Option<LivePrBadge> {
    if !node.is_object() {
        return None;
    }
    let pr_number = node.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
    let branch = node
        .get("headRefName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let base_branch = node
        .get("baseRefName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let merged = node
        .get("merged")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let raw_state = node.get("state").and_then(|v| v.as_str()).unwrap_or("OPEN");
    let pr_state = if merged || raw_state.eq_ignore_ascii_case("merged") {
        "merged".to_string()
    } else {
        raw_state.to_ascii_lowercase()
    };
    let review_state = node
        .get("reviewDecision")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| "pending".to_string());
    let ci_raw = node
        .get("commits")
        .and_then(|c| c.get("nodes"))
        .and_then(|n| n.as_array())
        .and_then(|arr| arr.last())
        .and_then(|item| item.get("commit"))
        .and_then(|c| c.get("statusCheckRollup"))
        .and_then(|r| r.get("state"))
        .and_then(|v| v.as_str());
    let ci_status = map_github_status_rollup(ci_raw);
    let body = node.get("body").and_then(|v| v.as_str()).unwrap_or("");
    let change_uid = extract_change_uid_from_pr_text(body)
        .or_else(|| extract_uid_from_stack_branch(&branch))
        .unwrap_or_default();

    Some(LivePrBadge {
        change_uid,
        branch,
        pr_number,
        pr_state,
        base_branch,
        review_state,
        ci_status,
        stack_id: None,
    })
}

fn fetch_github_pr_badges_graphql(
    base: &str,
    slug: &str,
    token: Option<&str>,
) -> Result<Option<Vec<LivePrBadge>>, String> {
    let slug = validate_github_slug(slug)?;
    let Some((owner, name)) = slug.split_once('/') else {
        return Ok(None);
    };

    let mut cursor: Option<String> = None;
    let mut badges = Vec::new();
    for page in 0..MAX_FORGE_PAGES {
        let variables = serde_json::json!({
            "owner": owner,
            "name": name,
            "cursor": cursor,
        });
        let Some(data) = github_graphql_exchange(base, token, GITHUB_STACK_PRS_GRAPHQL, variables)?
        else {
            if page == 0 {
                return Ok(None);
            }
            return Err("GitHub GraphQL pagination endpoint became unavailable".into());
        };
        let Some(repo) = data.get("repository") else {
            if page == 0 {
                return Ok(None);
            }
            return Err("GitHub GraphQL response missing `repository` field".into());
        };
        if repo.is_null() {
            return Err(format!("GitHub GraphQL repository `{slug}` not found"));
        }
        let Some(pr_conn) = repo.get("pullRequests") else {
            if page == 0 {
                return Ok(None);
            }
            return Err("GitHub GraphQL response missing `pullRequests` field".into());
        };
        let Some(nodes) = pr_conn.get("nodes").and_then(|v| v.as_array()) else {
            if page == 0 {
                return Ok(None);
            }
            return Err("GitHub GraphQL response missing `pullRequests.nodes` array".into());
        };
        for node in nodes {
            if let Some(badge) = map_github_graphql_pr_node(node) {
                badges.push(badge);
            }
        }
        let has_next = pr_conn
            .get("pageInfo")
            .and_then(|pi| pi.get("hasNextPage"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let end_cursor = pr_conn
            .get("pageInfo")
            .and_then(|pi| pi.get("endCursor"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        if has_next
            && let Some(next_c) = end_cursor
            && cursor.as_deref() != Some(next_c.as_str())
        {
            cursor = Some(next_c);
        } else {
            break;
        }
    }
    Ok(Some(badges))
}

fn map_gitlab_pipeline_status(mr: &serde_json::Value) -> String {
    let raw = mr
        .get("head_pipeline")
        .and_then(|p| p.get("status"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            mr.get("pipeline")
                .and_then(|p| p.get("status"))
                .and_then(|v| v.as_str())
        });
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("success") => "success".to_string(),
        Some("failed" | "canceled" | "cancelled") => "failure".to_string(),
        Some("running") => "running".to_string(),
        Some("pending" | "created" | "waiting_for_resource" | "preparing" | "scheduled") => {
            "pending".to_string()
        }
        Some("skipped" | "manual" | "") | None => "none".to_string(),
        Some(other) => other.to_string(),
    }
}

fn map_gitlab_review_state(mr: &serde_json::Value) -> String {
    let detailed = mr
        .get("detailed_merge_status")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase());
    if matches!(
        detailed.as_deref(),
        Some("requested_changes" | "discussions_not_resolved")
    ) {
        return "changes_requested".to_string();
    }
    let has_approval = mr
        .get("approved_by")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| !arr.is_empty())
        || mr
            .get("approved")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    if has_approval {
        return "approved".to_string();
    }
    match detailed.as_deref() {
        Some("not_approved") => "review_required".to_string(),
        Some("mergeable") => "mergeable".to_string(),
        Some("draft_status") => "draft".to_string(),
        Some("checking" | "unchecked" | "ci_still_running" | "ci_must_pass" | "preparing" | "")
        | None => "pending".to_string(),
        Some(other) => other.to_string(),
    }
}

fn extract_gitlab_mr_change_uid(
    base: &str,
    encoded_project: &str,
    iid: u64,
    token: Option<&str>,
    description: &str,
    branch: &str,
) -> String {
    if let Some(meta) = extract_pr_arks_meta(description) {
        let uid = meta.change_uid.trim();
        if !uid.is_empty() {
            return uid.to_string();
        }
    }
    let notes = list_gitlab_mr_notes(base, encoded_project, iid, token).unwrap_or_default();
    for note in notes.iter().rev() {
        let body = note.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(meta) = extract_pr_arks_meta(body) {
            let uid = meta.change_uid.trim();
            if !uid.is_empty() {
                return uid.to_string();
            }
        }
    }
    if let Some(uid) = extract_pr_trailers(description).effective_change_id {
        return uid;
    }
    for note in notes.iter().rev() {
        let body = note.get("body").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(uid) = extract_pr_trailers(body).effective_change_id {
            return uid;
        }
    }
    extract_uid_from_stack_branch(branch).unwrap_or_default()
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
            let slug = validate_github_slug(repo_slug)?;
            if let Some(gql_badges) = fetch_github_pr_badges_graphql(&base, slug, token)? {
                return Ok(gql_badges);
            }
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
                let body = pr.get("body").and_then(|v| v.as_str()).unwrap_or("");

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

                let change_uid = extract_change_uid_from_pr_text(body)
                    .or_else(|| extract_uid_from_stack_branch(&branch))
                    .unwrap_or_default();

                out.push(LivePrBadge {
                    change_uid,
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
            let slug = validate_gitlab_slug(repo_slug)?;
            let proj = url_encode_project_path(slug);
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
                let pr_number = mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
                let pr_state = gitlab_mr_normalized_state(&mr);
                let description = mr.get("description").and_then(|v| v.as_str()).unwrap_or("");
                let change_uid = extract_gitlab_mr_change_uid(
                    &base,
                    &proj,
                    pr_number,
                    token,
                    description,
                    &branch,
                );
                out.push(LivePrBadge {
                    change_uid,
                    branch,
                    pr_number,
                    pr_state,
                    base_branch,
                    review_state: map_gitlab_review_state(&mr),
                    ci_status: map_gitlab_pipeline_status(&mr),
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
