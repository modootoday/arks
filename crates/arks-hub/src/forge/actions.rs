//! Local forge Actions workflow-runs routes (`GET/POST /repos/{o}/{r}/actions/runs`,
//! `GET /repos/{o}/{r}/actions/runs/{id}`, `GET /repos/{o}/{r}/actions/workflows`).
//!
//! Returns honest empty collections (`[]`) for existing repositories with zero runs
//! and `404` for unknown repositories, allowing `arks run list` and governance sweep
//! tooling to operate end-to-end against a self-hosted `arks serve` forge.

use super::{Req, RouteResult, iso8601, next_id, not_found, segments, str_field};
use crate::store::{HubStore, now_secs};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowRun {
    pub id: u64,
    pub owner: String,
    pub repo: String,
    pub name: String,
    pub head_branch: String,
    #[serde(default)]
    pub head_sha: String,
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub run_number: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

fn run_json(st: &HubStore, r: &WorkflowRun) -> Value {
    let full = format!("{}/{}", r.owner, r.repo);
    json!({
        "id": r.id,
        "name": r.name,
        "display_title": r.name,
        "head_branch": r.head_branch,
        "head_sha": r.head_sha,
        "status": r.status,
        "conclusion": r.conclusion,
        "event": if r.event.is_empty() { "push" } else { r.event.as_str() },
        "run_number": r.run_number.max(1),
        "run_attempt": 1,
        "created_at": iso8601(r.created_at),
        "updated_at": iso8601(r.updated_at),
        "html_url": format!("{}/{full}/actions/runs/{}", st.public_base, r.id),
        "url": format!("{}/repos/{full}/actions/runs/{}", st.public_base, r.id),
    })
}

pub(crate) fn route(st: &mut HubStore, req: &Req<'_>) -> RouteResult {
    let Some(seg) = segments(req.path, "/repos/") else {
        return Ok(None);
    };
    let (owner, repo) = match seg.as_slice() {
        [o, r, ..] => (o.to_string(), r.to_string()),
        _ => return Ok(None),
    };
    let rest = &seg[2..];
    match (req.method, rest) {
        ("GET", ["actions", "runs"]) => {
            if st.find_repo(&owner, &repo).is_none() {
                return Ok(Some(not_found()));
            }
            let branch = req.query_param("branch");
            let status = req.query_param("status");
            let per_page: usize = req
                .query_param("per_page")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30)
                .clamp(1, 100);
            let runs: Vec<Value> = st
                .db
                .workflow_runs
                .iter()
                .rev()
                .filter(|r| r.owner == owner && r.repo == repo)
                .filter(|r| branch.as_deref().is_none_or(|b| r.head_branch == b))
                .filter(|r| status.as_deref().is_none_or(|s| r.status == s))
                .take(per_page)
                .map(|r| run_json(st, r))
                .collect();
            Ok(Some((
                200,
                json!({
                    "total_count": runs.len(),
                    "workflow_runs": runs,
                }),
            )))
        }
        ("POST", ["actions", "runs"]) => {
            if st.find_repo(&owner, &repo).is_none() {
                return Ok(Some(not_found()));
            }
            let v = req.json();
            let now = now_secs();
            let id = next_id(&mut st.db.next_workflow_run);
            let name = str_field(&v, "name")
                .or_else(|| str_field(&v, "workflowName"))
                .unwrap_or("ci")
                .to_string();
            let head_branch = str_field(&v, "head_branch")
                .or_else(|| str_field(&v, "branch"))
                .unwrap_or("main")
                .to_string();
            let head_sha = str_field(&v, "head_sha")
                .or_else(|| str_field(&v, "headSha"))
                .unwrap_or("")
                .to_string();
            let status = str_field(&v, "status").unwrap_or("completed").to_string();
            let conclusion = str_field(&v, "conclusion").map(str::to_string);
            let event = str_field(&v, "event").unwrap_or("push").to_string();
            let run = WorkflowRun {
                id,
                owner,
                repo,
                name,
                head_branch,
                head_sha,
                status,
                conclusion,
                event,
                run_number: id,
                created_at: now,
                updated_at: now,
            };
            let out = run_json(st, &run);
            st.db.workflow_runs.push(run);
            st.save()?;
            Ok(Some((201, out)))
        }
        ("GET", ["actions", "runs", id_str]) => {
            if st.find_repo(&owner, &repo).is_none() {
                return Ok(Some(not_found()));
            }
            let Ok(id) = id_str.parse::<u64>() else {
                return Ok(Some(not_found()));
            };
            let Some(run) = st
                .db
                .workflow_runs
                .iter()
                .find(|r| r.owner == owner && r.repo == repo && r.id == id)
            else {
                return Ok(Some(not_found()));
            };
            Ok(Some((200, run_json(st, run))))
        }
        ("GET", ["actions", "workflows"]) => {
            if st.find_repo(&owner, &repo).is_none() {
                return Ok(Some(not_found()));
            }
            Ok(Some((
                200,
                json!({
                    "total_count": 0,
                    "workflows": [],
                }),
            )))
        }
        _ => Ok(None),
    }
}
