//! Server-Sent Events (WHATWG / RFC 8895) live event stream endpoint for `arks serve`
//! (`GET /api/v1/events/stream`, `GET /api/v1/repos/{owner}/{repo}/events/stream`).
//!
//! Strictly read-only: collects ordered events from `ForgeStore` (`audit_log`, `workflow_runs`),
//! `ci_state.db` (`ci_jobs`, when present), and `merge_queue.db` (`merge_queue_entries`, when
//! present) without ever creating database files on clean repositories.

use super::WEB_UI_CSP;
use super::auth_api::{
    corrupt_store_json_response, enforce_admin_rbac, enforce_read_visibility, json_response,
};
use super::merge_queue::merge_queue_db_path;
use super::sqlite_compat::{self, Connection, OpenFlags};
use super::store::{
    ForgeStore, active_forge_dir, parse_form_urlencoded, resolve_forge_file_for_read,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_SSE_LIMIT: usize = 100;
const MAX_SSE_LIMIT: usize = 200;
const SSE_RETRY_MS: u32 = 3000;

fn parse_topic(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "all" => Some("all"),
        "audit" => Some("audit"),
        "ci" => Some("ci"),
        "merge_queue" => Some("merge_queue"),
        _ => None,
    }
}

/// One ordered event rendered as an RFC 8895 / WHATWG SSE frame.
#[derive(Debug, Clone)]
pub struct SseEvent {
    pub id: u64,
    pub topic: &'static str,
    pub kind: &'static str,
    pub timestamp: i64,
    pub run_id: Option<i64>,
    pub payload: Value,
    source_rank: u8,
    native_id: u64,
}

impl SseEvent {
    fn new(meta: (&'static str, &'static str, u8), ts: i64, nid: u64, payload: Value) -> Self {
        Self {
            id: 0,
            topic: meta.0,
            kind: meta.1,
            timestamp: ts,
            run_id: None,
            payload,
            source_rank: meta.2,
            native_id: nid,
        }
    }

    fn with_run(mut self, run_id: i64) -> Self {
        self.run_id = Some(run_id);
        self
    }
}

fn is_sse_stream_path(path: &str) -> bool {
    if path == "/api/v1/events/stream" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/api/v1/repos/") else {
        return false;
    };
    let mut p = rest.split('/');
    matches!(
        (p.next(), p.next(), p.next(), p.next(), p.next()),
        (Some(o), Some(r), Some("events"), Some("stream"), None) if !o.is_empty() && !r.is_empty()
    )
}

fn query_readonly_sqlite(
    common_dir: &Path,
    primary: PathBuf,
    rel: &str,
    sql: &str,
    map_row: fn(&sqlite_compat::Row<'_>) -> sqlite_compat::Result<SseEvent>,
    out: &mut Vec<SseEvent>,
) {
    let path = if primary.is_file() {
        primary
    } else {
        let fb = resolve_forge_file_for_read(common_dir, rel);
        if fb.is_file() { fb } else { return }
    };
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(mut conn) = Connection::open_with_flags(&path, flags) else {
        return;
    };
    let _ = conn.busy_timeout(Duration::from_millis(2_000));
    if let Ok(mut stmt) = conn.prepare(sql)
        && let Ok(rows) = stmt.query_map([], map_row)
    {
        out.extend(rows.flatten());
    }
}

fn map_ci_job_row(r: &sqlite_compat::Row<'_>) -> sqlite_compat::Result<SseEvent> {
    let (rowid, run_id, c_at, u_at): (i64, i64, i64, i64) =
        (r.get(0)?, r.get(2)?, r.get(8)?, r.get(9)?);
    let ts = if u_at > 0 { u_at } else { c_at };
    let payload = json!({
        "topic": "ci", "kind": "ci.job", "job_id": r.get::<_, String>(1)?,
        "run_id": run_id, "workflow": r.get::<_, String>(3)?,
        "job_name": r.get::<_, String>(4)?, "status": r.get::<_, String>(5)?,
        "runner_id": r.get::<_, Option<String>>(6)?,
        "exit_code": r.get::<_, Option<i32>>(7)?, "timestamp": ts,
    });
    Ok(SseEvent::new(
        ("ci", "ci.job", 2),
        ts,
        u64::try_from(rowid).unwrap_or(0),
        payload,
    )
    .with_run(run_id))
}

fn map_merge_queue_row(r: &sqlite_compat::Row<'_>) -> sqlite_compat::Result<SseEvent> {
    let (id, pr_n, ci_p): (i64, i64, i64) = (r.get(0)?, r.get(1)?, r.get(6)?);
    let (c_at, u_at): (i64, i64) = (r.get(8)?, r.get(9)?);
    let ts = if u_at > 0 { u_at } else { c_at };
    let payload = json!({
        "topic": "merge_queue", "kind": "merge_queue", "entry_id": id,
        "pr_number": u64::try_from(pr_n).unwrap_or(0),
        "head_branch": r.get::<_, String>(2)?, "target_branch": r.get::<_, String>(3)?,
        "position": r.get::<_, i64>(4)?, "status": r.get::<_, String>(5)?,
        "ci_passed": ci_p != 0, "reason": r.get::<_, Option<String>>(7)?,
        "timestamp": ts,
    });
    Ok(SseEvent::new(
        ("merge_queue", "merge_queue", 3),
        ts,
        u64::try_from(id).unwrap_or(0),
        payload,
    ))
}

fn collect_all_ordered_events(
    common_dir: &Path,
    store: &ForgeStore,
    include_audit: bool,
) -> Vec<SseEvent> {
    let audit_cap = if include_audit {
        store.audit_log.len()
    } else {
        0
    };
    let mut events = Vec::with_capacity(audit_cap + store.workflow_runs.len() + 16);
    if include_audit {
        for e in &store.audit_log {
            let p = json!({
                "topic": "audit", "kind": "audit", "audit_id": e.id,
                "actor": e.actor, "action": e.action, "target": e.target, "timestamp": e.created_at,
            });
            events.push(SseEvent::new(("audit", "audit", 0), e.created_at, e.id, p));
        }
    }
    for r in &store.workflow_runs {
        let ts = if r.finished_at > 0 {
            r.finished_at
        } else {
            r.started_at
        };
        let mut tail: Vec<&str> = r.log.lines().rev().take(3).collect();
        tail.reverse();
        let p = json!({
            "topic": "ci", "kind": "ci.run", "run_id": r.id,
            "workflow": r.workflow, "status": r.status, "exit_code": r.exit_code,
            "log_tail": tail.join(" | "), "timestamp": ts,
        });
        let rid = i64::try_from(r.id).unwrap_or(i64::MAX);
        events.push(SseEvent::new(("ci", "ci.run", 1), ts, r.id, p).with_run(rid));
    }
    query_readonly_sqlite(
        common_dir,
        active_forge_dir(common_dir).join("ci_state.db"),
        "ci_state.db",
        "SELECT rowid,job_id,run_id,workflow,job_name,status,runner_id,exit_code,created_at,updated_at FROM ci_jobs ORDER BY updated_at ASC, rowid ASC",
        map_ci_job_row,
        &mut events,
    );
    query_readonly_sqlite(
        common_dir,
        merge_queue_db_path(common_dir),
        "merge_queue.db",
        "SELECT id,pr_number,head_branch,target_branch,position,status,ci_passed,reason,created_at,updated_at FROM merge_queue_entries ORDER BY updated_at ASC, id ASC",
        map_merge_queue_row,
        &mut events,
    );

    events.sort_by_key(|ev| (ev.timestamp, ev.source_rank, ev.native_id));
    for (idx, ev) in events.iter_mut().enumerate() {
        ev.id = (idx + 1) as u64;
        if let Some(obj) = ev.payload.as_object_mut() {
            obj.insert("id".into(), json!(ev.id));
        }
    }
    events
}

/// Format ordered [`SseEvent`] items into WHATWG / RFC 8895 `text/event-stream` wire frames.
pub fn format_sse_stream(events: &[SseEvent]) -> String {
    let mut out = String::with_capacity(64 + events.len() * 192);
    let _ = write!(&mut out, "retry: {SSE_RETRY_MS}\n\n");
    for ev in events {
        let raw = serde_json::to_string(&ev.payload).unwrap_or_else(|_| "{}".into());
        let data = if raw.contains(['\r', '\n']) {
            raw.replace(['\r', '\n'], " ")
        } else {
            raw
        };
        let _ = write!(
            &mut out,
            "id: {}\nevent: {}\ndata: {}\n\n",
            ev.id, ev.kind, data
        );
    }
    out.push_str(": heartbeat\n\n");
    out
}

/// Handle `GET /api/v1/events/stream` and `GET /api/v1/repos/{owner}/{repo}/events/stream`.
pub fn handle_sse_route(repo: &Repository, req: &HttpRequest) -> Option<HttpResponse> {
    if !is_sse_stream_path(req.path.as_str()) {
        return None;
    }
    let store = ForgeStore::load_shared(repo.common_dir());
    if store.corrupt {
        return Some(corrupt_store_json_response());
    }
    if let Err(denied) = enforce_read_visibility(&store, req) {
        return Some(denied);
    }
    if !matches!(req.method.as_str(), "GET" | "HEAD") {
        return Some(json_response(
            405,
            &json!({"ok": false, "error": "method not allowed"}),
        ));
    }

    let query = parse_form_urlencoded(req.query.as_bytes());
    let since_id = query
        .get("since_id")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0)
        .max(
            req.header("last-event-id")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0),
        );
    let run_id_filter = match query
        .get("run_id")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match raw.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => {
                return Some(json_response(
                    400,
                    &json!({"ok": false, "error": format!("invalid run_id `{raw}`")}),
                ));
            }
        },
        None => None,
    };
    let topic = match query.get("topic") {
        Some(raw) => match parse_topic(raw) {
            Some(t) => t,
            None => {
                return Some(json_response(
                    400,
                    &json!({"ok": false, "error": format!("invalid topic `{raw}`")}),
                ));
            }
        },
        None => "all",
    };
    let include_audit = match enforce_admin_rbac(&store, req) {
        Ok(()) => true,
        Err(denied) => {
            if topic == "audit" {
                return Some(denied);
            }
            false
        }
    };
    let limit = query
        .get("limit")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_SSE_LIMIT)
        .clamp(1, MAX_SSE_LIMIT);

    let filtered: Vec<SseEvent> =
        collect_all_ordered_events(repo.common_dir(), &store, include_audit)
            .into_iter()
            .filter(|ev| ev.id > since_id && (topic == "all" || ev.topic == topic))
            .filter(|ev| run_id_filter.is_none_or(|rid| ev.run_id == Some(rid)))
            .take(limit)
            .collect();
    let body = if req.method == "HEAD" {
        Vec::new()
    } else {
        format_sse_stream(&filtered).into_bytes()
    };

    Some(HttpResponse {
        status: 200,
        content_type: "text/event-stream; charset=utf-8".into(),
        body,
        www_authenticate: None,
        extra_headers: vec![
            ("Cache-Control".into(), "no-cache".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
            ("Content-Security-Policy".into(), WEB_UI_CSP.into()),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::auth_api::hash_user_password;
    use crate::web_ui::store::{AuditEntry, SessionRecord, UserAccount, WorkflowRun, forge_dir};
    use std::fs;

    fn seed_repo() -> (tempfile::TempDir, Repository) {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "demo", "Demo").unwrap();
        (dir, Repository::open(&bare).unwrap())
    }

    fn sse_body(repo: &Repository, path: &str, q: &str, last_id: Option<&str>) -> String {
        let mut req = HttpRequest::new("GET", path, q, Vec::new());
        if let Some(id) = last_id {
            req = req.with_header("Last-Event-ID", id);
        }
        let resp = handle_sse_route(repo, &req).unwrap();
        assert_eq!(resp.status, 200);
        String::from_utf8(resp.body).unwrap()
    }

    #[test]
    fn clean_repo_emits_valid_sse_heartbeat_with_zero_side_effect_db_files() {
        let (_dir, repo) = seed_repo();
        let resp = handle_sse_route(
            &repo,
            &HttpRequest::new("GET", "/api/v1/events/stream", "", Vec::new()),
        )
        .expect("SSE route matches");
        assert_eq!(
            (resp.status, resp.content_type.as_str()),
            (200, "text/event-stream; charset=utf-8")
        );
        let has_hdr =
            |k: &str, v: &str| resp.extra_headers.iter().any(|(hk, hv)| hk == k && hv == v);
        assert!(
            has_hdr("Cache-Control", "no-cache") && has_hdr("Content-Security-Policy", WEB_UI_CSP)
        );
        let text = String::from_utf8(resp.body).unwrap();
        assert!(text.starts_with("retry: 3000\n\n") && text.ends_with(": heartbeat\n\n"));
        assert!(
            !forge_dir(repo.common_dir()).exists()
                && !merge_queue_db_path(repo.common_dir()).exists()
        );
        assert!(
            !active_forge_dir(repo.common_dir())
                .join("ci_state.db")
                .exists()
        );
    }

    #[test]
    fn sse_framing_resume_topic_and_run_id_filtering() {
        let (_dir, repo) = seed_repo();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.audit_log.push(AuditEntry {
                id: 1,
                actor: "alice".into(),
                action: "repo.push".into(),
                target: "refs/heads/main".into(),
                created_at: 100,
            });
            st.workflow_runs.push(WorkflowRun {
                id: 7,
                workflow: "ci.yml".into(),
                status: "success".into(),
                exit_code: 0,
                log: "l1\nl2\n".into(),
                started_at: 150,
                finished_at: 160,
            });
            st.commit().unwrap();
        }
        let fdir = active_forge_dir(repo.common_dir());
        fs::create_dir_all(&fdir).unwrap();
        Connection::open(fdir.join("ci_state.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE ci_jobs(job_id TEXT PRIMARY KEY,run_id INTEGER NOT NULL,\
                 workflow TEXT NOT NULL,job_name TEXT NOT NULL,matrix_json TEXT NOT NULL,\
                 needs_json TEXT NOT NULL,steps_json TEXT NOT NULL,status TEXT NOT NULL,\
                 runner_id TEXT,exit_code INTEGER,log_text TEXT NOT NULL,\
                 run_always INTEGER NOT NULL DEFAULT 0,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);\
                 INSERT INTO ci_jobs VALUES('j1',7,'ci.yml','test','{}','[]','[]','succeeded','r1',0,'ok',0,200,205);",
            )
            .unwrap();
        Connection::open(fdir.join("merge_queue.db"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE merge_queue_entries(id INTEGER PRIMARY KEY AUTOINCREMENT,\
                 pr_number INTEGER NOT NULL,head_branch TEXT NOT NULL,head_oid TEXT NOT NULL,\
                 target_branch TEXT NOT NULL,stack_id TEXT,position INTEGER NOT NULL,\
                 status TEXT NOT NULL,speculative_tree_oid TEXT,speculative_commit_oid TEXT,\
                 required_checks_json TEXT NOT NULL,ci_passed INTEGER NOT NULL DEFAULT 0,\
                 reason TEXT,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL);\
                 INSERT INTO merge_queue_entries(pr_number,head_branch,head_oid,target_branch,\
                 position,status,required_checks_json,ci_passed,created_at,updated_at) \
                 VALUES(42,'feat/a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','main',1,'testing','[]',1,300,305);",
            )
            .unwrap();

        let all = sse_body(&repo, "/api/v1/repos/acme/demo/events/stream", "", None);
        for s in [
            "id: 1\nevent: audit\n",
            "id: 2\nevent: ci.run\n",
            "id: 3\nevent: ci.job\n",
            "id: 4\nevent: merge_queue\n",
        ] {
            assert!(all.contains(s), "missing `{s}`");
        }
        for line in all.lines().filter_map(|l| l.strip_prefix("data: ")) {
            assert!(
                serde_json::from_str::<Value>(line)
                    .unwrap()
                    .get("id")
                    .is_some()
            );
        }
        let since = sse_body(&repo, "/api/v1/events/stream", "since_id=2", None);
        assert!(
            !since.contains("id: 2\n") && since.contains("id: 3\n") && since.contains("id: 4\n")
        );
        let hdr = sse_body(&repo, "/api/v1/events/stream", "", Some("3"));
        assert!(!hdr.contains("id: 3\n") && hdr.contains("id: 4\nevent: merge_queue\n"));
        let ci = sse_body(&repo, "/api/v1/events/stream", "topic=ci&run_id=7", None);
        assert!(
            !ci.contains("event: audit")
                && ci.contains("event: ci.run")
                && ci.contains("event: ci.job")
        );
    }

    #[test]
    fn private_repo_visibility_and_corrupt_store_fail_closed() {
        let (_dir, repo) = seed_repo();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            st.visibility = "private".into();
            for (u, role) in [("owner", "admin"), ("outsider", "reader")] {
                st.users.push(UserAccount {
                    username: u.into(),
                    password_hash: hash_user_password(u, "secret1234"),
                    role: role.into(),
                    ssh_keys: Vec::new(),
                    created_at: 1,
                    totp_secret_b32: None,
                    recovery_codes: Vec::new(),
                    external_ids: Vec::new(),
                });
            }
            st.sessions.push(SessionRecord {
                token: "tok_outsider".into(),
                username: "outsider".into(),
                csrf_token: "csrf_out".into(),
                expires_at: i64::MAX / 2,
                last_seen_at: 0,
            });
            st.commit().unwrap();
        }
        let req = HttpRequest::new("GET", "/api/v1/events/stream", "", vec![]);
        assert_eq!(handle_sse_route(&repo, &req).unwrap().status, 401);
        let mut req_r = req.clone();
        req_r.cookie = Some("arks_session=tok_outsider".into());
        assert_eq!(handle_sse_route(&repo, &req_r).unwrap().status, 403);

        let (_dir2, repo2) = seed_repo();
        let fdir2 = forge_dir(repo2.common_dir());
        fs::create_dir_all(&fdir2).unwrap();
        fs::write(fdir2.join("store.json"), b"{corrupt").unwrap();
        assert_eq!(handle_sse_route(&repo2, &req).unwrap().status, 503);
    }

    #[test]
    fn audit_topic_and_all_stream_enforce_admin_rbac() {
        let (_dir, repo) = seed_repo();
        {
            let mut st = ForgeStore::lock_mut(repo.common_dir());
            for (u, role, tok) in [
                ("owner", "admin", "tok_admin"),
                ("dev", "maintainer", "tok_dev"),
                ("viewer", "reader", "tok_viewer"),
            ] {
                st.users.push(UserAccount {
                    username: u.into(),
                    password_hash: "pw_unused".into(),
                    role: role.into(),
                    ssh_keys: Vec::new(),
                    created_at: 1,
                    totp_secret_b32: None,
                    recovery_codes: Vec::new(),
                    external_ids: Vec::new(),
                });
                st.sessions.push(SessionRecord {
                    token: tok.into(),
                    username: u.into(),
                    csrf_token: format!("csrf_{u}"),
                    expires_at: i64::MAX / 2,
                    last_seen_at: 0,
                });
            }
            st.audit_log.push(AuditEntry {
                id: 1,
                actor: "owner".into(),
                action: "user.role.update".into(),
                target: "dev->maintainer".into(),
                created_at: 100,
            });
            st.workflow_runs.push(WorkflowRun {
                id: 9,
                workflow: "ci.yml".into(),
                status: "success".into(),
                exit_code: 0,
                log: "ok\n".into(),
                started_at: 150,
                finished_at: 160,
            });
            st.commit().unwrap();
        }

        let call = |query: &str, tok: Option<&str>| {
            let mut req = HttpRequest::new("GET", "/api/v1/events/stream", query, vec![]);
            if let Some(t) = tok {
                req.cookie = Some(format!("arks_session={t}"));
            }
            handle_sse_route(&repo, &req).unwrap()
        };

        assert_eq!(call("topic=audit", None).status, 401);
        assert_eq!(call("topic=audit", Some("tok_viewer")).status, 403);
        assert_eq!(call("topic=audit", Some("tok_dev")).status, 403);
        let admin_audit = call("topic=audit", Some("tok_admin"));
        assert_eq!(admin_audit.status, 200);
        let admin_audit_text = String::from_utf8(admin_audit.body).unwrap();
        assert!(
            admin_audit_text.contains("event: audit\n")
                && admin_audit_text.contains("user.role.update")
                && !admin_audit_text.contains("event: ci.run")
        );

        for (q, tok) in [
            ("", None),
            ("topic=all", None),
            ("", Some("tok_viewer")),
            ("topic=all", Some("tok_dev")),
        ] {
            let resp = call(q, tok);
            assert_eq!(resp.status, 200);
            let text = String::from_utf8(resp.body).unwrap();
            assert!(text.contains("event: ci.run\n"));
            assert!(!text.contains("event: audit") && !text.contains("user.role.update"));
        }

        let admin_all = call("", Some("tok_admin"));
        assert_eq!(admin_all.status, 200);
        let admin_all_text = String::from_utf8(admin_all.body).unwrap();
        assert!(
            admin_all_text.contains("event: audit\n")
                && admin_all_text.contains("user.role.update")
                && admin_all_text.contains("event: ci.run\n")
        );
    }
}
