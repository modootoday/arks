//! Forge-agnostic Stacked Pull Request orchestration (`arks stack submit|sync|status`)
//! and live PR/review/CI badge queries (`arks sl --live`).
//!
//! Supports three providers natively in pure Rust (zero `gh`/`git` spawns):
//! - **`ArksServe`**: first-class native `StackRecord` API (`/api/v1/kinetic/stacks`, `/badges`).
//! - **`GitHub`**: standard GitHub REST v3 `/repos/{owner}/{repo}/pulls` with cascading
//!   `arks/stack/<short-uid>` branches, synchronized markdown stack navigation tables, and
//!   automatic base retargeting when bottom PRs merge.
//! - **`GitLab`**: standard GitLab REST v4 `/api/v4/projects/{id}/merge_requests` with
//!   cascading `source_branch`/`target_branch`, synchronized stack tables, and auto-retargeting.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.2, §8.2.

use crate::http_min::http_exchange;
use serde::{Deserialize, Serialize};

const STACK_TABLE_START: &str = "<!-- arks-stack-table-start -->";
const STACK_TABLE_END: &str = "<!-- arks-stack-table-end -->";

/// Supported forge backend for Stacked PR orchestration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StackForgeProvider {
    ArksServe,
    GitHub,
    GitLab,
}

impl StackForgeProvider {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "arks" | "arks-serve" | "serve" => Ok(Self::ArksServe),
            "github" | "gh" => Ok(Self::GitHub),
            "gitlab" | "gl" => Ok(Self::GitLab),
            other => Err(format!(
                "unknown stack forge provider `{other}` (expected arks|github|gitlab)"
            )),
        }
    }

    pub fn detect_from_url(url: &str) -> Self {
        let lower = url.to_ascii_lowercase();
        if lower.contains("github.com") || lower.contains("api.github.") {
            Self::GitHub
        } else if lower.contains("gitlab.com") || lower.contains("gitlab.") {
            Self::GitLab
        } else {
            Self::ArksServe
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ArksServe => "arks",
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }
}

/// Input commit specification for one layer of a stack (ordered bottom-to-top).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackCommitSpec {
    pub change_uid: String,
    pub commit_oid: String,
    pub branch: String,
    pub title: String,
    pub body: String,
}

/// Resulting PR/MR descriptor for one stack item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmittedStackItem {
    pub change_uid: String,
    pub commit_oid: String,
    pub branch: String,
    pub base_branch: String,
    pub pr_number: u64,
    pub state: String,
    pub title: String,
    pub url: String,
}

/// Summary returned by `submit_stack`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSubmitOutcome {
    pub provider: StackForgeProvider,
    pub stack_id: Option<u64>,
    pub trunk: String,
    pub items: Vec<SubmittedStackItem>,
}

/// Summary returned by `sync_stack_with_forge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSyncOutcome {
    pub provider: StackForgeProvider,
    pub merged_change_uids: Vec<String>,
    pub merged_branches: Vec<String>,
    pub retargeted_prs: Vec<(u64, String)>,
    pub open_items: Vec<SubmittedStackItem>,
}

/// Live PR/MR + review + CI badge rendered by `arks sl --live`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LivePrBadge {
    pub change_uid: String,
    pub branch: String,
    pub pr_number: u64,
    pub pr_state: String,
    pub base_branch: String,
    pub review_state: String,
    pub ci_status: String,
    pub stack_id: Option<u64>,
}

/// Render a deterministic synchronized markdown stack navigation table for PR/MR bodies.
pub fn render_stack_table(trunk: &str, items: &[SubmittedStackItem], current_idx: usize) -> String {
    let mut out = String::new();
    out.push_str(STACK_TABLE_START);
    out.push_str(&format!("\n### Stacked PRs (base: `{trunk}`)\n"));
    for (idx, item) in items.iter().enumerate() {
        let marker = if idx == current_idx {
            " <- **current**"
        } else {
            ""
        };
        let short_uid = &item.change_uid[..8.min(item.change_uid.len())];
        out.push_str(&format!(
            "- #{} [`k-{short_uid}`] `{}` -> `{}` ({}) — {}{marker}\n",
            item.pr_number, item.branch, item.base_branch, item.state, item.title
        ));
    }
    out.push_str(STACK_TABLE_END);
    out
}

/// Upsert the stack navigation table block into an existing PR/MR body cleanly.
pub fn upsert_stack_table_in_body(existing_body: &str, table: &str) -> String {
    if let (Some(s), Some(e)) = (
        existing_body.find(STACK_TABLE_START),
        existing_body.find(STACK_TABLE_END),
    ) {
        let mut rebuilt = String::new();
        rebuilt.push_str(existing_body[..s].trim_end());
        if !rebuilt.is_empty() {
            rebuilt.push_str("\n\n");
        }
        rebuilt.push_str(table);
        let tail = existing_body[e + STACK_TABLE_END.len()..].trim_start();
        if !tail.is_empty() {
            rebuilt.push_str("\n\n");
            rebuilt.push_str(tail);
        }
        rebuilt
    } else if existing_body.trim().is_empty() {
        table.to_string()
    } else {
        format!("{}\n\n{table}", existing_body.trim_end())
    }
}

fn url_encode_project_path(repo_slug: &str) -> String {
    let mut out = String::with_capacity(repo_slug.len() + 8);
    for ch in repo_slug.trim().trim_matches('/').chars() {
        match ch {
            '/' => out.push_str("%2F"),
            ' ' => out.push_str("%20"),
            other => out.push(other),
        }
    }
    out
}

fn normalize_base(api_base: &str) -> String {
    let trimmed = api_base.trim().trim_end_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_string()
}

/// Submit or update a stack of commits as cascading Pull Requests / Merge Requests.
pub fn submit_stack(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    if items.is_empty() {
        return Err("stack has no commits to submit".into());
    }
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => submit_stack_arks_serve(&base, trunk, token, items),
        StackForgeProvider::GitHub => submit_stack_github(&base, repo_slug, trunk, token, items),
        StackForgeProvider::GitLab => submit_stack_gitlab(&base, repo_slug, trunk, token, items),
    }
}

fn submit_stack_arks_serve(
    base: &str,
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
    let (status, resp) = http_exchange(
        base,
        "POST",
        "/api/v1/kinetic/stacks",
        token,
        Some(&body_str),
    )?;
    if status != 200 && status != 201 {
        return Err(format!(
            "arks serve stack submit failed (HTTP {status}): {resp}"
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&resp).map_err(|e| format!("invalid arks serve JSON: {e}"))?;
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

fn submit_stack_github(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    let slug = repo_slug.trim().trim_matches('/');
    if slug.is_empty() || !slug.contains('/') {
        return Err("GitHub stack submit requires `--repo owner/name`".into());
    }

    let list_path = format!("/repos/{slug}/pulls?state=all");
    let (status, list_body) = http_exchange(base, "GET", &list_path, token, None)?;
    if status != 200 {
        return Err(format!(
            "GitHub list pulls failed (HTTP {status}): {list_body}"
        ));
    }
    let existing: Vec<serde_json::Value> =
        serde_json::from_str(&list_body).map_err(|e| format!("invalid GitHub pulls JSON: {e}"))?;

    let mut submitted = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let base_branch = prev_base.clone();
        let found = existing.iter().find(|pr| {
            pr.get("head")
                .and_then(|h| h.get("ref"))
                .and_then(|r| r.as_str())
                == Some(spec.branch.as_str())
        });

        let (pr_number, state, url) = if let Some(pr) = found {
            let num = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let st = pr
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("open")
                .to_string();
            let merged = pr.get("merged_at").is_some_and(|v| !v.is_null())
                || pr.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
            let eff_state = if merged { "merged".to_string() } else { st };
            let patch = serde_json::json!({
                "title": spec.title,
                "base": base_branch,
            });
            let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
            let patch_path = format!("/repos/{slug}/pulls/{num}");
            let (pstat, pbody) =
                http_exchange(base, "PATCH", &patch_path, token, Some(&patch_str))?;
            if pstat != 200 {
                return Err(format!(
                    "GitHub PATCH PR #{num} failed (HTTP {pstat}): {pbody}"
                ));
            }
            let html_url = pr
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            (num, eff_state, html_url)
        } else {
            let create = serde_json::json!({
                "title": spec.title,
                "body": spec.body,
                "head": spec.branch,
                "base": base_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let create_path = format!("/repos/{slug}/pulls");
            let (cstat, cbody) =
                http_exchange(base, "POST", &create_path, token, Some(&create_str))?;
            if cstat != 200 && cstat != 201 {
                return Err(format!(
                    "GitHub POST PR for `{}` failed (HTTP {cstat}): {cbody}",
                    spec.branch
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cbody)
                .map_err(|e| format!("invalid GitHub create PR JSON: {e}"))?;
            let num = created.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let html_url = created
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            (num, "open".to_string(), html_url)
        };

        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch,
            pr_number,
            state,
            title: spec.title.clone(),
            url,
        });
        prev_base = spec.branch.clone();
    }

    // Second pass: inject synchronized stack navigation table into every PR body.
    for (idx, (spec, sub)) in items.iter().zip(submitted.iter()).enumerate() {
        let table = render_stack_table(trunk, &submitted, idx);
        let merged_body = upsert_stack_table_in_body(&spec.body, &table);
        let patch = serde_json::json!({ "body": merged_body });
        let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
        let patch_path = format!("/repos/{slug}/pulls/{}", sub.pr_number);
        let _ = http_exchange(base, "PATCH", &patch_path, token, Some(&patch_str));
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitHub,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

fn submit_stack_gitlab(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    let encoded_project = url_encode_project_path(repo_slug);
    if encoded_project.is_empty() {
        return Err("GitLab stack submit requires `--repo group/project`".into());
    }

    let list_path = format!("/api/v4/projects/{encoded_project}/merge_requests?state=all");
    let (status, list_body) = http_exchange(base, "GET", &list_path, token, None)?;
    if status != 200 {
        return Err(format!(
            "GitLab list MRs failed (HTTP {status}): {list_body}"
        ));
    }
    let existing: Vec<serde_json::Value> =
        serde_json::from_str(&list_body).map_err(|e| format!("invalid GitLab MRs JSON: {e}"))?;

    let mut submitted = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let target_branch = prev_base.clone();
        let found = existing.iter().find(|mr| {
            mr.get("source_branch").and_then(|s| s.as_str()) == Some(spec.branch.as_str())
        });

        let (iid, state, web_url) = if let Some(mr) = found {
            let iid = mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let st = mr
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("opened")
                .to_string();
            let norm_state = if st == "opened" {
                "open".to_string()
            } else {
                st
            };
            let upd = serde_json::json!({
                "title": spec.title,
                "target_branch": target_branch,
            });
            let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
            let put_path = format!("/api/v4/projects/{encoded_project}/merge_requests/{iid}");
            let (pstat, pbody) = http_exchange(base, "PUT", &put_path, token, Some(&upd_str))?;
            if pstat != 200 {
                return Err(format!(
                    "GitLab PUT MR !{iid} failed (HTTP {pstat}): {pbody}"
                ));
            }
            let url = mr
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            (iid, norm_state, url)
        } else {
            let create = serde_json::json!({
                "title": spec.title,
                "description": spec.body,
                "source_branch": spec.branch,
                "target_branch": target_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let post_path = format!("/api/v4/projects/{encoded_project}/merge_requests");
            let (cstat, cbody) = http_exchange(base, "POST", &post_path, token, Some(&create_str))?;
            if cstat != 200 && cstat != 201 {
                return Err(format!(
                    "GitLab POST MR for `{}` failed (HTTP {cstat}): {cbody}",
                    spec.branch
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cbody)
                .map_err(|e| format!("invalid GitLab create MR JSON: {e}"))?;
            let iid = created.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let url = created
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            (iid, "open".to_string(), url)
        };

        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch: target_branch,
            pr_number: iid,
            state,
            title: spec.title.clone(),
            url: web_url,
        });
        prev_base = spec.branch.clone();
    }

    // Second pass: inject synchronized stack table into MR descriptions.
    for (idx, (spec, sub)) in items.iter().zip(submitted.iter()).enumerate() {
        let table = render_stack_table(trunk, &submitted, idx);
        let merged_desc = upsert_stack_table_in_body(&spec.body, &table);
        let upd = serde_json::json!({ "description": merged_desc });
        let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
        let put_path = format!(
            "/api/v4/projects/{encoded_project}/merge_requests/{}",
            sub.pr_number
        );
        let _ = http_exchange(base, "PUT", &put_path, token, Some(&upd_str));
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
    let badges = fetch_live_pr_badges(provider, &base, repo_slug, token)?;

    let mut merged_change_uids = Vec::new();
    let mut merged_branches = Vec::new();
    let mut open_specs: Vec<(StackCommitSpec, Option<LivePrBadge>)> = Vec::new();

    for spec in items {
        let badge = badges.iter().find(|b| {
            (!b.change_uid.is_empty() && b.change_uid == spec.change_uid) || b.branch == spec.branch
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

    // Retarget cascading base branches of remaining open PRs/MRs.
    let mut retargeted_prs = Vec::new();
    let mut open_items = Vec::new();
    let mut expected_base = trunk.to_string();

    for (spec, badge_opt) in &open_specs {
        if let Some(b) = badge_opt {
            if b.base_branch != expected_base && b.pr_number > 0 {
                match provider {
                    StackForgeProvider::GitHub => {
                        let slug = repo_slug.trim().trim_matches('/');
                        let patch = serde_json::json!({ "base": expected_base });
                        let body = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
                        let path = format!("/repos/{slug}/pulls/{}", b.pr_number);
                        let (st, resp) = http_exchange(&base, "PATCH", &path, token, Some(&body))?;
                        if st != 200 {
                            return Err(format!(
                                "GitHub retarget PR #{} failed (HTTP {st}): {resp}",
                                b.pr_number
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
                        let (st, resp) = http_exchange(&base, "PUT", &path, token, Some(&body))?;
                        if st != 200 {
                            return Err(format!(
                                "GitLab retarget MR !{} failed (HTTP {st}): {resp}",
                                b.pr_number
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
                base_branch: expected_base.clone(),
                pr_number: b.pr_number,
                state: b.pr_state.clone(),
                title: spec.title.clone(),
                url: String::new(),
            });
        }
        expected_base = spec.branch.clone();
    }

    Ok(StackSyncOutcome {
        provider,
        merged_change_uids,
        merged_branches,
        retargeted_prs,
        open_items,
    })
}

/// Query live PR/MR numbers, states, review verdicts, and CI status for `arks sl --live`.
pub fn fetch_live_pr_badges(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
) -> Result<Vec<LivePrBadge>, String> {
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => {
            let (status, body) =
                http_exchange(&base, "GET", "/api/v1/kinetic/badges", token, None)?;
            if status != 200 {
                return Err(format!("arks serve badges failed (HTTP {status}): {body}"));
            }
            let val: serde_json::Value =
                serde_json::from_str(&body).map_err(|e| format!("invalid badges JSON: {e}"))?;
            serde_json::from_value(
                val.get("badges")
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
            )
            .map_err(|e| format!("decode badges: {e}"))
        }
        StackForgeProvider::GitHub => {
            let slug = repo_slug.trim().trim_matches('/');
            let (status, body) = http_exchange(
                &base,
                "GET",
                &format!("/repos/{slug}/pulls?state=all"),
                token,
                None,
            )?;
            if status != 200 {
                return Err(format!("GitHub pulls failed (HTTP {status}): {body}"));
            }
            let prs: Vec<serde_json::Value> =
                serde_json::from_str(&body).map_err(|e| format!("invalid GitHub JSON: {e}"))?;
            let mut out = Vec::with_capacity(prs.len());
            for pr in prs {
                let branch = pr
                    .get("head")
                    .and_then(|h| h.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let base_branch = pr
                    .get("base")
                    .and_then(|b| b.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let merged = pr.get("merged_at").is_some_and(|v| !v.is_null())
                    || pr.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
                let pr_state = if merged {
                    "merged".to_string()
                } else {
                    pr.get("state")
                        .and_then(|v| v.as_str())
                        .unwrap_or("open")
                        .to_string()
                };
                out.push(LivePrBadge {
                    change_uid: extract_uid_from_stack_branch(&branch).unwrap_or_default(),
                    branch,
                    pr_number: pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0),
                    pr_state,
                    base_branch,
                    review_state: pr
                        .get("review_decision")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending")
                        .to_ascii_lowercase(),
                    ci_status: pr
                        .get("ci_status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("none")
                        .to_ascii_lowercase(),
                    stack_id: None,
                });
            }
            Ok(out)
        }
        StackForgeProvider::GitLab => {
            let proj = url_encode_project_path(repo_slug);
            let (status, body) = http_exchange(
                &base,
                "GET",
                &format!("/api/v4/projects/{proj}/merge_requests?state=all"),
                token,
                None,
            )?;
            if status != 200 {
                return Err(format!("GitLab MRs failed (HTTP {status}): {body}"));
            }
            let mrs: Vec<serde_json::Value> =
                serde_json::from_str(&body).map_err(|e| format!("invalid GitLab JSON: {e}"))?;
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
                let raw_st = mr.get("state").and_then(|v| v.as_str()).unwrap_or("opened");
                let pr_state = if raw_st == "opened" {
                    "open".to_string()
                } else {
                    raw_st.to_string()
                };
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_min::{read_http_request, write_http_response};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[test]
    fn stack_table_upsert_is_idempotent() {
        let items = vec![
            SubmittedStackItem {
                change_uid: "0123456789abcdef".into(),
                commit_oid: "aaaa".into(),
                branch: "arks/stack/01234567".into(),
                base_branch: "main".into(),
                pr_number: 10,
                state: "open".into(),
                title: "Part 1".into(),
                url: String::new(),
            },
            SubmittedStackItem {
                change_uid: "fedcba9876543210".into(),
                commit_oid: "bbbb".into(),
                branch: "arks/stack/fedcba98".into(),
                base_branch: "arks/stack/01234567".into(),
                pr_number: 11,
                state: "open".into(),
                title: "Part 2".into(),
                url: String::new(),
            },
        ];
        let t1 = render_stack_table("main", &items, 0);
        let body1 = upsert_stack_table_in_body("Initial description", &t1);
        assert!(body1.contains("Initial description"));
        assert!(body1.contains("#10 [`k-01234567`]"));
        assert!(body1.contains("<- **current**"));

        let body2 = upsert_stack_table_in_body(&body1, &t1);
        assert_eq!(body1, body2, "table upsert must be strictly idempotent");
    }

    #[test]
    fn mock_github_and_gitlab_cascading_stack_submit_and_retarget() {
        // Spawn a dual-protocol loopback mock forge speaking both GitHub REST v3 and GitLab REST v4.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock forge");
        let addr = listener.local_addr().expect("local addr");
        let gh_prs: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let gl_mrs: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let gh_srv = gh_prs.clone();
        let gl_srv = gl_mrs.clone();

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let body_str = String::from_utf8_lossy(&req.body).into_owned();
                let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap_or_default();

                // GitHub endpoints
                if req.path.starts_with("/repos/acme/demo/pulls") {
                    let mut list = gh_srv.lock().expect("lock gh");
                    if req.method == "GET" {
                        let out = serde_json::to_string(&*list).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            200,
                            "OK",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "POST" {
                        let num = (list.len() as u64) + 1;
                        let pr = serde_json::json!({
                            "number": num,
                            "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            "body": parsed.get("body").and_then(|v| v.as_str()).unwrap_or(""),
                            "head": { "ref": parsed.get("head").and_then(|v| v.as_str()).unwrap_or("") },
                            "base": { "ref": parsed.get("base").and_then(|v| v.as_str()).unwrap_or("") },
                            "state": "open",
                            "merged_at": serde_json::Value::Null,
                            "html_url": format!("http://{addr}/acme/demo/pull/{num}")
                        });
                        list.push(pr.clone());
                        let out = serde_json::to_string(&pr).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            201,
                            "Created",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "PATCH" {
                        let num: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(pr) = list
                            .iter_mut()
                            .find(|p| p.get("number").and_then(|v| v.as_u64()) == Some(num))
                        {
                            if let Some(b) = parsed.get("base").and_then(|v| v.as_str()) {
                                pr["base"]["ref"] = serde_json::json!(b);
                            }
                            if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                                pr["body"] = serde_json::json!(body);
                            }
                            if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                                pr["title"] = serde_json::json!(t);
                            }
                            let out = serde_json::to_string(pr).unwrap_or_default();
                            let _ = write_http_response(
                                &mut stream,
                                200,
                                "OK",
                                "application/json",
                                out.as_bytes(),
                            );
                        }
                    }
                    continue;
                }

                // GitLab endpoints
                if req
                    .path
                    .starts_with("/api/v4/projects/acme%2Fdemo/merge_requests")
                {
                    let mut list = gl_srv.lock().expect("lock gl");
                    if req.method == "GET" {
                        let out = serde_json::to_string(&*list).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            200,
                            "OK",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "POST" {
                        let iid = (list.len() as u64) + 1;
                        let mr = serde_json::json!({
                            "iid": iid,
                            "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            "description": parsed.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                            "source_branch": parsed.get("source_branch").and_then(|v| v.as_str()).unwrap_or(""),
                            "target_branch": parsed.get("target_branch").and_then(|v| v.as_str()).unwrap_or(""),
                            "state": "opened",
                            "web_url": format!("http://{addr}/acme/demo/-/merge_requests/{iid}")
                        });
                        list.push(mr.clone());
                        let out = serde_json::to_string(&mr).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            201,
                            "Created",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "PUT" {
                        let iid: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(mr) = list
                            .iter_mut()
                            .find(|m| m.get("iid").and_then(|v| v.as_u64()) == Some(iid))
                        {
                            if let Some(tb) = parsed.get("target_branch").and_then(|v| v.as_str()) {
                                mr["target_branch"] = serde_json::json!(tb);
                            }
                            if let Some(desc) = parsed.get("description").and_then(|v| v.as_str()) {
                                mr["description"] = serde_json::json!(desc);
                            }
                            let out = serde_json::to_string(mr).unwrap_or_default();
                            let _ = write_http_response(
                                &mut stream,
                                200,
                                "OK",
                                "application/json",
                                out.as_bytes(),
                            );
                        }
                    }
                }
            }
        });

        let api_base = format!("http://{addr}");
        let specs = vec![
            StackCommitSpec {
                change_uid: "1111aaaa2222bbbb".into(),
                commit_oid: "0000000000000000000000000000000000000001".into(),
                branch: "arks/stack/1111aaaa".into(),
                title: "Layer 1".into(),
                body: "First layer".into(),
            },
            StackCommitSpec {
                change_uid: "3333cccc4444dddd".into(),
                commit_oid: "0000000000000000000000000000000000000002".into(),
                branch: "arks/stack/3333cccc".into(),
                title: "Layer 2".into(),
                body: "Second layer".into(),
            },
        ];

        // 1. GitHub submit -> cascading bases + synchronized stack table.
        let gh_out = submit_stack(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh submit");
        assert_eq!(gh_out.items.len(), 2);
        assert_eq!(gh_out.items[0].base_branch, "main");
        assert_eq!(gh_out.items[1].base_branch, "arks/stack/1111aaaa");

        // Simulate merging PR #1 on GitHub, then run sync -> PR #2 auto-retargets to `main`!
        {
            let mut list = gh_prs.lock().expect("lock gh");
            assert!(
                list[1]["body"]
                    .as_str()
                    .unwrap_or("")
                    .contains("arks-stack-table-start")
            );
            list[0]["state"] = serde_json::json!("closed");
            list[0]["merged_at"] = serde_json::json!("2026-11-29T17:30:00Z");
        }
        let gh_sync = sync_stack_with_forge(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh sync");
        assert_eq!(gh_sync.merged_change_uids, vec!["1111aaaa2222bbbb"]);
        assert_eq!(gh_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gh_prs.lock().expect("lock")[1]["base"]["ref"].as_str(),
            Some("main")
        );

        // 2. GitLab submit -> cascading target_branch + auto-retarget on merge.
        let gl_out = submit_stack(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl submit");
        assert_eq!(gl_out.items[0].base_branch, "main");
        assert_eq!(gl_out.items[1].base_branch, "arks/stack/1111aaaa");
        {
            let mut list = gl_mrs.lock().expect("lock gl");
            list[0]["state"] = serde_json::json!("merged");
        }
        let gl_sync = sync_stack_with_forge(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl sync");
        assert_eq!(gl_sync.merged_change_uids, vec!["1111aaaa2222bbbb"]);
        assert_eq!(gl_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gl_mrs.lock().expect("lock")[1]["target_branch"].as_str(),
            Some("main")
        );
    }
}
