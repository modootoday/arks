use super::*;
use crate::http_min::{read_http_request, write_http_response};
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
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

fn write_http_response_with_headers(
    stream: &mut impl Write,
    status: u16,
    reason: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[test]
fn derive_forge_endpoint_parses_github_gitlab_ssh_and_arks_serve() {
    // GitHub HTTPS, SCP-style SSH, and ssh:// URLs -> https://api.github.com + owner/repo.
    assert_eq!(
        derive_forge_endpoint_from_remote("https://github.com/owner/repo.git", None, None, None,)
            .expect("gh https"),
        (
            StackForgeProvider::GitHub,
            "https://api.github.com".to_string(),
            "owner/repo".to_string(),
        )
    );
    assert_eq!(
        derive_forge_endpoint_from_remote("git@github.com:owner/repo.git", None, None, None)
            .expect("gh scp"),
        (
            StackForgeProvider::GitHub,
            "https://api.github.com".to_string(),
            "owner/repo".to_string(),
        )
    );
    assert_eq!(
        derive_forge_endpoint_from_remote(
            "ssh://git@github.com:22/owner/repo.git",
            None,
            None,
            None,
        )
        .expect("gh ssh url"),
        (
            StackForgeProvider::GitHub,
            "https://api.github.com".to_string(),
            "owner/repo".to_string(),
        )
    );

    // GitLab nested subgroups over HTTPS and SSH -> https://gitlab.com + full subgroup path.
    assert_eq!(
        derive_forge_endpoint_from_remote(
            "https://gitlab.com/group/sub/repo.git",
            None,
            None,
            None,
        )
        .expect("gl https subgroup"),
        (
            StackForgeProvider::GitLab,
            "https://gitlab.com".to_string(),
            "group/sub/repo".to_string(),
        )
    );
    assert_eq!(
        derive_forge_endpoint_from_remote(
            "git@gitlab.com:group/sub/deep/repo.git",
            None,
            None,
            None,
        )
        .expect("gl scp subgroup"),
        (
            StackForgeProvider::GitLab,
            "https://gitlab.com".to_string(),
            "group/sub/deep/repo".to_string(),
        )
    );
    assert_eq!(
        url_encode_project_path("group/sub/repo"),
        "group%2Fsub%2Frepo"
    );

    // Local/custom arks serve HTTP origins preserve origin cleanly for g46/g47 compatibility.
    assert_eq!(
        derive_forge_endpoint_from_remote("http://127.0.0.1:8080/repo.git", None, None, None)
            .expect("arks serve with .git"),
        (
            StackForgeProvider::ArksServe,
            "http://127.0.0.1:8080".to_string(),
            "repo".to_string(),
        )
    );
    assert_eq!(
        derive_forge_endpoint_from_remote("http://127.0.0.1:8080", None, None, None)
            .expect("arks serve bare origin"),
        (
            StackForgeProvider::ArksServe,
            "http://127.0.0.1:8080".to_string(),
            "local/repo".to_string(),
        )
    );

    // Explicit api_base_override & slug_override take precedence cleanly.
    assert_eq!(
        derive_forge_endpoint_from_remote(
            "git@github.com:owner/repo.git",
            None,
            Some("http://127.0.0.1:9999/"),
            Some("custom/slug"),
        )
        .expect("overrides"),
        (
            StackForgeProvider::GitHub,
            "http://127.0.0.1:9999".to_string(),
            "custom/slug".to_string(),
        )
    );
}

#[test]
fn github_headers_pagination_reviews_and_check_runs() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gh mock");
    let addr = listener.local_addr().expect("local addr");
    type CapturedHeaders = Arc<Mutex<Vec<Vec<(String, String)>>>>;
    let seen_headers: CapturedHeaders = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = seen_headers.clone();

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let Ok(req) = read_http_request(&mut stream) else {
                continue;
            };
            seen_srv
                .lock()
                .expect("lock hdrs")
                .push(req.headers.clone());

            if req.method == "GET" && req.path.starts_with("/repos/acme/demo/pulls?") {
                if req.path.contains("page=2") {
                    let page2 = serde_json::json!([
                        {
                            "number": 2,
                            "state": "open",
                            "merged_at": serde_json::Value::Null,
                            "head": { "ref": "arks/stack/2222bbbb", "sha": "2222bbbb" },
                            "base": { "ref": "arks/stack/1111aaaa" }
                        },
                        {
                            "number": 3,
                            "state": "open",
                            "merged_at": serde_json::Value::Null,
                            "head": { "ref": "arks/stack/3333cccc", "sha": "3333cccc" },
                            "base": { "ref": "arks/stack/2222bbbb" }
                        }
                    ]);
                    let body = serde_json::to_vec(&page2).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                } else {
                    let page1 = serde_json::json!([
                        {
                            "number": 1,
                            "state": "open",
                            "merged_at": serde_json::Value::Null,
                            "head": { "ref": "arks/stack/1111aaaa", "sha": "1111aaaa" },
                            "base": { "ref": "main" }
                        }
                    ]);
                    let next_link = format!(
                        "<http://{addr}/repos/acme/demo/pulls?state=all&per_page=100&page=2>; rel=\"next\""
                    );
                    let body = serde_json::to_vec(&page1).expect("json");
                    write_http_response_with_headers(
                        &mut stream,
                        200,
                        "OK",
                        &[("Link", &next_link)],
                        &body,
                    );
                }
            } else if req.path.starts_with("/repos/acme/demo/pulls/1/reviews") {
                // Reviewer approved after an earlier comment.
                let reviews = serde_json::json!([
                    { "user": { "login": "alice" }, "state": "COMMENTED" },
                    { "user": { "login": "alice" }, "state": "APPROVED" }
                ]);
                let body = serde_json::to_vec(&reviews).expect("json");
                write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
            } else if req.path.starts_with("/repos/acme/demo/pulls/2/reviews") {
                // One approval and one changes_requested => changes_requested wins.
                let reviews = serde_json::json!([
                    { "user": { "login": "alice" }, "state": "APPROVED" },
                    { "user": { "login": "bob" }, "state": "CHANGES_REQUESTED" }
                ]);
                let body = serde_json::to_vec(&reviews).expect("json");
                write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
            } else if req.path.starts_with("/repos/acme/demo/pulls/3/reviews") {
                // Empty reviews array => review_required.
                write_http_response_with_headers(&mut stream, 200, "OK", &[], b"[]");
            } else if req
                .path
                .starts_with("/repos/acme/demo/commits/1111aaaa/check-runs")
            {
                let checks = serde_json::json!({
                    "total_count": 2,
                    "check_runs": [
                        { "name": "test", "status": "completed", "conclusion": "success" },
                        { "name": "lint", "status": "completed", "conclusion": "skipped" }
                    ]
                });
                let body = serde_json::to_vec(&checks).expect("json");
                write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
            } else if req
                .path
                .starts_with("/repos/acme/demo/commits/2222bbbb/check-runs")
            {
                let checks = serde_json::json!({
                    "total_count": 2,
                    "check_runs": [
                        { "name": "test", "status": "completed", "conclusion": "success" },
                        { "name": "clippy", "status": "completed", "conclusion": "failure" }
                    ]
                });
                let body = serde_json::to_vec(&checks).expect("json");
                write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
            } else {
                // PR #3 check-runs returns 404 to test graceful fallback!
                write_http_response_with_headers(
                    &mut stream,
                    404,
                    "Not Found",
                    &[],
                    br#"{"message":"Not Found"}"#,
                );
            }
        }
    });

    let api_base = format!("http://{addr}");
    let badges = fetch_live_pr_badges(
        StackForgeProvider::GitHub,
        &api_base,
        "acme/demo",
        Some("ghp_test"),
    )
    .expect("fetch badges across pages");

    assert_eq!(badges.len(), 3, "must aggregate page=1 and page=2 PRs");
    assert_eq!(badges[0].pr_number, 1);
    assert_eq!(badges[0].review_state, "approved");
    assert_eq!(badges[0].ci_status, "success");

    assert_eq!(badges[1].pr_number, 2);
    assert_eq!(badges[1].review_state, "changes_requested");
    assert_eq!(badges[1].ci_status, "failure");

    assert_eq!(badges[2].pr_number, 3);
    assert_eq!(badges[2].review_state, "review_required");
    assert_eq!(badges[2].ci_status, "none");

    // Verify GitHub REST v3 required headers were sent on every request.
    let captured = seen_headers.lock().expect("lock hdrs");
    assert!(!captured.is_empty());
    for req_hdrs in captured.iter() {
        let get_hdr = |name: &str| {
            req_hdrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get_hdr("Accept"), Some("application/vnd.github+json"));
        assert_eq!(get_hdr("X-GitHub-Api-Version"), Some("2022-11-28"));
        assert_eq!(get_hdr("User-Agent"), Some("arks/2.0"));
        assert_eq!(get_hdr("Authorization"), Some("Bearer ghp_test"));
    }
}

#[test]
fn gitlab_subgroup_pagination_via_x_next_page() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind gl mock");
    let addr = listener.local_addr().expect("local addr");

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let Ok(req) = read_http_request(&mut stream) else {
                continue;
            };
            assert!(
                req.path
                    .starts_with("/api/v4/projects/group%2Fsub%2Frepo/merge_requests"),
                "unexpected GitLab subgroup path: {}",
                req.path
            );
            if req.path.contains("page=2") {
                let page2 = serde_json::json!([
                    {
                        "iid": 2,
                        "state": "opened",
                        "source_branch": "arks/stack/2222bbbb",
                        "target_branch": "arks/stack/1111aaaa",
                        "detailed_merge_status": "mergeable",
                        "head_pipeline": { "status": "running" }
                    }
                ]);
                let body = serde_json::to_vec(&page2).expect("json");
                write_http_response_with_headers(
                    &mut stream,
                    200,
                    "OK",
                    &[("X-Next-Page", "")],
                    &body,
                );
            } else {
                let page1 = serde_json::json!([
                    {
                        "iid": 1,
                        "state": "merged",
                        "source_branch": "arks/stack/1111aaaa",
                        "target_branch": "main",
                        "detailed_merge_status": "not_open",
                        "head_pipeline": { "status": "success" }
                    }
                ]);
                let body = serde_json::to_vec(&page1).expect("json");
                write_http_response_with_headers(
                    &mut stream,
                    200,
                    "OK",
                    &[("X-Next-Page", "2")],
                    &body,
                );
            }
        }
    });

    let api_base = format!("http://{addr}");
    let badges = fetch_live_pr_badges(
        StackForgeProvider::GitLab,
        &api_base,
        "group/sub/repo",
        Some("glpat_test"),
    )
    .expect("gitlab subgroup badges");
    assert_eq!(badges.len(), 2);
    assert_eq!(badges[0].pr_number, 1);
    assert_eq!(badges[0].pr_state, "merged");
    assert_eq!(badges[1].pr_number, 2);
    assert_eq!(badges[1].pr_state, "open");
    assert_eq!(badges[1].ci_status, "running");
}

#[test]
fn submit_preserves_remote_body_and_skips_closed_or_merged_prs() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("local addr");

    let gh_prs = Arc::new(Mutex::new(vec![
        serde_json::json!({
            "number": 10,
            "title": "Merged bottom",
            "body": "Merged prose",
            "head": { "ref": "arks/stack/1111aaaa" },
            "base": { "ref": "main" },
            "state": "closed",
            "merged_at": "2026-11-29T12:00:00Z",
            "html_url": format!("http://{addr}/acme/demo/pull/10")
        }),
        serde_json::json!({
            "number": 11,
            "title": "Closed middle",
            "body": "Closed prose",
            "head": { "ref": "arks/stack/2222bbbb" },
            "base": { "ref": "arks/stack/1111aaaa" },
            "state": "closed",
            "merged_at": serde_json::Value::Null,
            "html_url": format!("http://{addr}/acme/demo/pull/11")
        }),
        serde_json::json!({
            "number": 12,
            "title": "Open top",
            "body": "Hand-edited reviewer notes\n\n<!-- arks-stack-table-start -->\nold table\n<!-- arks-stack-table-end -->\n\n- [x] QA checklist",
            "head": { "ref": "arks/stack/3333cccc" },
            "base": { "ref": "arks/stack/2222bbbb" },
            "state": "open",
            "merged_at": serde_json::Value::Null,
            "html_url": format!("http://{addr}/acme/demo/pull/12")
        }),
    ]));
    let patched_nums: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));

    let gh_srv = gh_prs.clone();
    let patched_srv = patched_nums.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let Ok(req) = read_http_request(&mut stream) else {
                continue;
            };
            let body_str = String::from_utf8_lossy(&req.body).into_owned();
            let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap_or_default();
            let mut list = gh_srv.lock().expect("lock prs");
            if req.method == "GET" && req.path.starts_with("/repos/acme/demo/pulls") {
                let out = serde_json::to_vec(&*list).expect("json");
                write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
            } else if req.method == "PATCH" && req.path.starts_with("/repos/acme/demo/pulls/") {
                let num: u64 = req
                    .path
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                patched_srv.lock().expect("lock patched").push(num);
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
                    let out = serde_json::to_vec(pr).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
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
            title: "Merged bottom".into(),
            body: "Local commit body 1".into(),
        },
        StackCommitSpec {
            change_uid: "2222bbbb3333cccc".into(),
            commit_oid: "0000000000000000000000000000000000000002".into(),
            branch: "arks/stack/2222bbbb".into(),
            title: "Closed middle".into(),
            body: "Local commit body 2".into(),
        },
        StackCommitSpec {
            change_uid: "3333cccc4444dddd".into(),
            commit_oid: "0000000000000000000000000000000000000003".into(),
            branch: "arks/stack/3333cccc".into(),
            title: "Open top updated".into(),
            body: "Local commit body that MUST NOT clobber remote prose".into(),
        },
    ];

    let outcome = submit_stack(
        StackForgeProvider::GitHub,
        &api_base,
        "acme/demo",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("submit succeeds without patching closed/merged PRs");
    assert_eq!(outcome.items.len(), 3);

    let patched = patched_nums.lock().expect("lock patched");
    assert!(
        !patched.contains(&10),
        "merged PR #10 must NEVER be PATCHed: {patched:?}"
    );
    assert!(
        !patched.contains(&11),
        "closed PR #11 must NEVER be PATCHed: {patched:?}"
    );
    assert!(
        patched.contains(&12),
        "open PR #12 must be updated: {patched:?}"
    );

    let prs = gh_prs.lock().expect("lock prs");
    assert_eq!(
        outcome.items[2].base_branch, "main",
        "open PR #12 must NOT chain onto closed unmerged PR #11"
    );
    assert_eq!(
        prs[2]["base"]["ref"].as_str(),
        Some("main"),
        "open PR #12 remote base must be retargeted to main past closed PR #11"
    );
    let open_body = prs[2]["body"].as_str().expect("open PR body");
    assert!(
        open_body.contains("Hand-edited reviewer notes"),
        "prefix prose outside stack table must be preserved:\n{open_body}"
    );
    assert!(
        open_body.contains("- [x] QA checklist"),
        "suffix prose outside stack table must be preserved:\n{open_body}"
    );
    assert!(
        !open_body.contains("Local commit body that MUST NOT clobber remote prose"),
        "local commit body must not clobber existing remote PR body:\n{open_body}"
    );
    assert!(
        open_body.contains("#12 [`k-3333cccc`]"),
        "updated stack table must be rendered:\n{open_body}"
    );
}

#[test]
fn render_stack_table_handles_multibyte_utf8_change_uid_safely() {
    let items = vec![SubmittedStackItem {
        change_uid: "αβγδεζηθικλ".into(),
        commit_oid: "aaaa".into(),
        branch: "arks/stack/utf8".into(),
        base_branch: "main".into(),
        pr_number: 7,
        state: "open".into(),
        title: "Unicode UID".into(),
        url: String::new(),
    }];
    let table = render_stack_table("main", &items, 0);
    assert!(
        table.contains("[`k-αβγδεζηθ`]"),
        "must take 8 UTF-8 chars without panicking:\n{table}"
    );
}

#[test]
fn arks_serve_kinetic_url_and_multi_repo_routing_with_404_fallback() {
    assert_eq!(
        arks_serve_kinetic_url("http://127.0.0.1:8080/", "", "stacks"),
        "http://127.0.0.1:8080/api/v1/kinetic/stacks"
    );
    assert_eq!(
        arks_serve_kinetic_url("http://127.0.0.1:8080", "local/repo", "/badges"),
        "http://127.0.0.1:8080/api/v1/kinetic/badges"
    );
    assert_eq!(
        arks_serve_kinetic_url("http://127.0.0.1:8080", "acme/alpha.git", "stacks"),
        "http://127.0.0.1:8080/api/v1/repos/acme/alpha/kinetic/stacks"
    );
    assert_eq!(
        arks_serve_kinetic_url("http://127.0.0.1:8080", "alpha.git", "badges"),
        "http://127.0.0.1:8080/alpha/api/v1/kinetic/badges"
    );

    // Mock server exercising:
    // 1. Multi-repo `owner/repo` -> `/api/v1/repos/acme/alpha/kinetic/{stacks,badges}`
    // 2. Multi-repo single-segment -> `/beta/api/v1/kinetic/{stacks,badges}`
    // 3. Single-repo fallback when `/legacy/api/v1/kinetic/*` returns 404 -> `/api/v1/kinetic/*`
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind arks serve mock");
    let addr = listener.local_addr().expect("local addr");
    let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = seen_paths.clone();

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let Ok(req) = read_http_request(&mut stream) else {
                continue;
            };
            seen_srv.lock().expect("lock paths").push(req.path.clone());

            let stack_ok = serde_json::json!({
                "stack": {
                    "id": 42,
                    "items": [{
                        "change_uid": "1111aaaa2222bbbb",
                        "commit_oid": "0000000000000000000000000000000000000001",
                        "branch": "arks/stack/1111aaaa",
                        "base_branch": "main",
                        "pr_number": 1,
                        "state": "open",
                        "title": "Layer 1"
                    }]
                }
            });
            let badges_ok = serde_json::json!({
                "badges": [{
                    "change_uid": "1111aaaa2222bbbb",
                    "branch": "arks/stack/1111aaaa",
                    "pr_number": 1,
                    "pr_state": "open",
                    "base_branch": "main",
                    "review_state": "approved",
                    "ci_status": "success",
                    "stack_id": 42
                }]
            });

            match (req.method.as_str(), req.path.as_str()) {
                (
                    "POST",
                    "/api/v1/repos/acme/alpha/kinetic/stacks"
                    | "/beta/api/v1/kinetic/stacks"
                    | "/api/v1/kinetic/stacks",
                ) => {
                    let body = serde_json::to_vec(&stack_ok).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                }
                (
                    "GET",
                    "/api/v1/repos/acme/alpha/kinetic/badges"
                    | "/beta/api/v1/kinetic/badges"
                    | "/api/v1/kinetic/badges",
                ) => {
                    let body = serde_json::to_vec(&badges_ok).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                }
                _ => {
                    write_http_response_with_headers(
                        &mut stream,
                        404,
                        "Not Found",
                        &[],
                        br#"{"error":"not found"}"#,
                    );
                }
            }
        }
    });

    let api_base = format!("http://{addr}");
    let specs = vec![StackCommitSpec {
        change_uid: "1111aaaa2222bbbb".into(),
        commit_oid: "0000000000000000000000000000000000000001".into(),
        branch: "arks/stack/1111aaaa".into(),
        title: "Layer 1".into(),
        body: "Body 1".into(),
    }];

    // 1. Two-segment owner/repo routes directly to `/api/v1/repos/{owner}/{repo}/kinetic/*`.
    let out_owner = submit_stack(
        StackForgeProvider::ArksServe,
        &api_base,
        "acme/alpha",
        "main",
        None,
        &specs,
    )
    .expect("owner/repo submit");
    assert_eq!(out_owner.stack_id, Some(42));
    let badges_owner =
        fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "acme/alpha", None)
            .expect("owner/repo badges");
    assert_eq!(badges_owner.len(), 1);

    // 2. Single-segment repo routes to `/{repo}/api/v1/kinetic/*`.
    let out_single = submit_stack(
        StackForgeProvider::ArksServe,
        &api_base,
        "beta",
        "main",
        None,
        &specs,
    )
    .expect("single-segment submit");
    assert_eq!(out_single.stack_id, Some(42));
    let badges_single =
        fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "beta", None)
            .expect("single-segment badges");
    assert_eq!(badges_single.len(), 1);

    // 3. Unrecognized repo prefix gets 404 and falls back to `/api/v1/kinetic/*`.
    let out_fallback = submit_stack(
        StackForgeProvider::ArksServe,
        &api_base,
        "legacy",
        "main",
        None,
        &specs,
    )
    .expect("fallback submit");
    assert_eq!(out_fallback.stack_id, Some(42));
    let badges_fallback =
        fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "legacy", None)
            .expect("fallback badges");
    assert_eq!(badges_fallback.len(), 1);

    let paths = seen_paths.lock().expect("lock paths");
    assert_eq!(
        *paths,
        vec![
            "/api/v1/repos/acme/alpha/kinetic/stacks",
            "/api/v1/repos/acme/alpha/kinetic/badges",
            "/beta/api/v1/kinetic/stacks",
            "/beta/api/v1/kinetic/badges",
            "/legacy/api/v1/kinetic/stacks",
            "/api/v1/kinetic/stacks",
            "/legacy/api/v1/kinetic/badges",
            "/api/v1/kinetic/badges",
        ]
    );
}

#[test]
fn closed_unmerged_bottom_pr_does_not_trap_upper_open_prs_in_submit_or_sync() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind closed-pr mock");
    let addr = listener.local_addr().expect("local addr");

    // Bottom PR #1 / MR !1 is closed (unmerged); upper PR #2 / MR !2 is open on the closed branch.
    let gh_prs = Arc::new(Mutex::new(vec![
        serde_json::json!({
            "number": 1,
            "title": "Abandoned bottom",
            "body": "Closed without merging",
            "head": { "ref": "arks/stack/1111aaaa" },
            "base": { "ref": "main" },
            "state": "closed",
            "merged_at": serde_json::Value::Null,
            "html_url": format!("http://{addr}/acme/demo/pull/1")
        }),
        serde_json::json!({
            "number": 2,
            "title": "Active upper",
            "body": "Upper body",
            "head": { "ref": "arks/stack/2222bbbb" },
            "base": { "ref": "arks/stack/1111aaaa" },
            "state": "open",
            "merged_at": serde_json::Value::Null,
            "html_url": format!("http://{addr}/acme/demo/pull/2")
        }),
    ]));
    let gl_mrs = Arc::new(Mutex::new(vec![
        serde_json::json!({
            "iid": 1,
            "title": "Abandoned bottom",
            "description": "Closed without merging",
            "source_branch": "arks/stack/1111aaaa",
            "target_branch": "main",
            "state": "closed",
            "web_url": format!("http://{addr}/acme/demo/-/merge_requests/1")
        }),
        serde_json::json!({
            "iid": 2,
            "title": "Active upper",
            "description": "Upper desc",
            "source_branch": "arks/stack/2222bbbb",
            "target_branch": "arks/stack/1111aaaa",
            "state": "opened",
            "web_url": format!("http://{addr}/acme/demo/-/merge_requests/2")
        }),
    ]));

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

            if req.path.starts_with("/repos/acme/demo/pulls") {
                let mut list = gh_srv.lock().expect("lock gh");
                if req.method == "GET" {
                    let out = serde_json::to_vec(&*list).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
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
                        let out = serde_json::to_vec(pr).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                    }
                }
                continue;
            }

            if req
                .path
                .starts_with("/api/v4/projects/acme%2Fdemo/merge_requests")
            {
                let mut list = gl_srv.lock().expect("lock gl");
                if req.method == "GET" {
                    let out = serde_json::to_vec(&*list).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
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
                        if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                            mr["title"] = serde_json::json!(t);
                        }
                        let out = serde_json::to_vec(mr).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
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
            title: "Abandoned bottom".into(),
            body: "Body 1".into(),
        },
        StackCommitSpec {
            change_uid: "2222bbbb3333cccc".into(),
            commit_oid: "0000000000000000000000000000000000000002".into(),
            branch: "arks/stack/2222bbbb".into(),
            title: "Active upper".into(),
            body: "Body 2".into(),
        },
    ];

    // 1. sync_stack_with_forge retargets open PR #2 / MR !2 off the closed bottom PR onto `main`.
    let gh_sync = sync_stack_with_forge(
        StackForgeProvider::GitHub,
        &api_base,
        "acme/demo",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("gh sync past closed PR");
    assert!(gh_sync.merged_change_uids.is_empty());
    assert_eq!(gh_sync.retargeted_prs, vec![(2, "main".to_string())]);
    assert_eq!(
        gh_prs.lock().expect("lock gh")[1]["base"]["ref"].as_str(),
        Some("main")
    );

    let gl_sync = sync_stack_with_forge(
        StackForgeProvider::GitLab,
        &api_base,
        "acme/demo",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("gl sync past closed MR");
    assert!(gl_sync.merged_change_uids.is_empty());
    assert_eq!(gl_sync.retargeted_prs, vec![(2, "main".to_string())]);
    assert_eq!(
        gl_mrs.lock().expect("lock gl")[1]["target_branch"].as_str(),
        Some("main")
    );

    // 2. Reset bases to the dead branch and verify submit_stack also chains onto `main`!
    gh_prs.lock().expect("lock gh")[1]["base"]["ref"] = serde_json::json!("arks/stack/1111aaaa");
    gl_mrs.lock().expect("lock gl")[1]["target_branch"] = serde_json::json!("arks/stack/1111aaaa");

    let gh_sub = submit_stack(
        StackForgeProvider::GitHub,
        &api_base,
        "acme/demo",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("gh submit past closed PR");
    assert_eq!(gh_sub.items[1].base_branch, "main");
    assert_eq!(
        gh_prs.lock().expect("lock gh")[1]["base"]["ref"].as_str(),
        Some("main")
    );

    let gl_sub = submit_stack(
        StackForgeProvider::GitLab,
        &api_base,
        "acme/demo",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("gl submit past closed MR");
    assert_eq!(gl_sub.items[1].base_branch, "main");
    assert_eq!(
        gl_mrs.lock().expect("lock gl")[1]["target_branch"].as_str(),
        Some("main")
    );
}

#[test]
fn tree_patch_fingerprint_matches_squashed_pr_across_unrelated_trunk_changes() {
    // Local stack commit modified `src/lib.rs` and added `src/new.rs`.
    let local_parent = vec![
        ("README.md".to_string(), "100644:aaa".to_string()),
        ("src/lib.rs".to_string(), "100644:bbb".to_string()),
    ];
    let local_commit = vec![
        ("src/new.rs".to_string(), "100644:ddd".to_string()),
        ("README.md".to_string(), "100644:aaa".to_string()),
        ("src/lib.rs".to_string(), "100644:ccc".to_string()),
    ];

    // Trunk moved forward with an unrelated `docs/guide.md` file before PR was squash-merged.
    let trunk_parent = vec![
        ("docs/guide.md".to_string(), "100644:eee".to_string()),
        ("README.md".to_string(), "100644:aaa".to_string()),
        ("src/lib.rs".to_string(), "100644:bbb".to_string()),
    ];
    let trunk_squash = vec![
        ("README.md".to_string(), "100644:aaa".to_string()),
        ("src/lib.rs".to_string(), "100644:ccc".to_string()),
        ("docs/guide.md".to_string(), "100644:eee".to_string()),
        ("src/new.rs".to_string(), "100644:ddd".to_string()),
    ];

    let fp_local = compute_tree_patch_fingerprint(&local_parent, &local_commit);
    let fp_squash = compute_tree_patch_fingerprint(&trunk_parent, &trunk_squash);
    assert_eq!(fp_local.len(), 64);
    assert_eq!(
        fp_local, fp_squash,
        "patch fingerprint must match squashed commit across unrelated trunk changes and entry order"
    );

    // Deleting a file yields a distinct fingerprint from adding or modifying.
    let deleted_commit = vec![("README.md".to_string(), "100644:aaa".to_string())];
    let fp_deleted = compute_tree_patch_fingerprint(&local_parent, &deleted_commit);
    assert_ne!(fp_local, fp_deleted);
}

#[test]
fn pr_arks_meta_inject_extract_idempotent_survives_edits_and_utf8_malformed_safety() {
    let stack = vec![
        "aaaa1111bbbb2222".to_string(),
        "cccc3333dddd4444".to_string(),
    ];
    let oid_v1 = "1111111111111111111111111111111111111111";
    let oid_v2 = "2222222222222222222222222222222222222222";

    // 1. Fresh injection on empty body and extraction round-trip.
    let bare = inject_pr_arks_meta("", "aaaa1111bbbb2222", &stack, oid_v1);
    assert!(bare.starts_with("<!-- arks:meta "));
    assert!(bare.ends_with(" -->"));
    let extracted = extract_pr_arks_meta(&bare).expect("extract bare meta");
    assert_eq!(
        extracted,
        PrArksMeta {
            schema: 1,
            change_uid: "aaaa1111bbbb2222".into(),
            commit_oid: oid_v1.into(),
            stack: stack.clone(),
        }
    );

    // 2. Idempotent re-injection produces identical output.
    let prose = "Summary: fix caf\u{00e9} parser \u{2713}\n\n- [x] Unit tests";
    let once = inject_pr_arks_meta(prose, "aaaa1111bbbb2222", &stack, oid_v1);
    let twice = inject_pr_arks_meta(&once, "aaaa1111bbbb2222", &stack, oid_v1);
    assert_eq!(once, twice, "inject_pr_arks_meta must be idempotent");
    assert_eq!(once.matches("<!-- arks:meta").count(), 1);

    // 3. Survives human edits before and after the marker, and updates commit_oid in place.
    let human_edited = format!("Prefix note\n\n{once}\n\nReviewer checklist: approved \u{1f680}");
    let updated = inject_pr_arks_meta(&human_edited, "aaaa1111bbbb2222", &stack, oid_v2);
    assert!(updated.contains("Prefix note"));
    assert!(updated.contains("Summary: fix caf\u{00e9} parser \u{2713}"));
    assert!(updated.contains("Reviewer checklist: approved \u{1f680}"));
    assert_eq!(updated.matches("<!-- arks:meta").count(), 1);
    let extracted_v2 = extract_pr_arks_meta(&updated).expect("extract updated meta");
    assert_eq!(extracted_v2.commit_oid, oid_v2);
    assert_eq!(extracted_v2.stack, stack);

    // 4. Malformed / unclosed / UTF-8 markers never panic and skip broken markers cleanly.
    assert_eq!(
        extract_pr_arks_meta("no marker here \u{00e9}\u{2603}"),
        None
    );
    assert_eq!(extract_pr_arks_meta("<!-- arks:meta {not json -->"), None);
    assert_eq!(extract_pr_arks_meta("<!-- arks:meta {\"schema\":1"), None);
    assert_eq!(
        extract_pr_arks_meta(
            "<!-- arks:meta {\"schema\":0,\"change_uid\":\"x\",\"commit_oid\":\"y\"} -->"
        ),
        None
    );

    // Broken earlier marker followed by valid marker extracts the valid marker safely.
    let mixed = format!("bad <!-- arks:meta {{broken -->\n\n{once}");
    assert_eq!(extract_pr_arks_meta(&mixed), Some(extracted.clone()));

    // Unclosed earlier marker followed by inject appends cleanly and extracts validly.
    let unclosed = "note <!-- arks:meta {unclosed \u{00e9}";
    let recovered = inject_pr_arks_meta(unclosed, "aaaa1111bbbb2222", &stack, oid_v1);
    assert_eq!(extract_pr_arks_meta(&recovered), Some(extracted));

    // 5. Payload containing `-->` cannot break out of HTML comment wrapper.
    let tricky = inject_pr_arks_meta("prose", "uid-->evil", &[], oid_v1);
    assert_eq!(tricky.matches("-->").count(), 1);
    let tricky_meta = extract_pr_arks_meta(&tricky).expect("extract escaped marker");
    assert_eq!(tricky_meta.change_uid, "uid-->evil");
}

#[test]
fn inject_pr_arks_meta_prefers_valid_marker_over_malformed_prefix() {
    let stack = vec!["aaaa1111bbbb2222".to_string()];
    let oid_v1 = "1111111111111111111111111111111111111111";
    let oid_v2 = "2222222222222222222222222222222222222222";

    // 1. Malformed prefix followed by a valid later marker:
    //    Pass 1 must update the valid later marker in place and preserve the malformed prefix.
    let valid_v1 = inject_pr_arks_meta("", "aaaa1111bbbb2222", &stack, oid_v1);
    let body_with_malformed_prefix =
        format!("Example broken tag: <!-- arks:meta {{broken -->\n\n{valid_v1}");
    let updated = inject_pr_arks_meta(
        &body_with_malformed_prefix,
        "aaaa1111bbbb2222",
        &stack,
        oid_v2,
    );
    assert!(
        updated.starts_with("Example broken tag: <!-- arks:meta {broken -->\n\n"),
        "malformed prose prefix must be preserved verbatim: {updated}"
    );
    assert_eq!(
        updated.matches("<!-- arks:meta").count(),
        2,
        "must replace valid marker in place without duplicating: {updated}"
    );
    let extracted = extract_pr_arks_meta(&updated).expect("extract updated valid meta");
    assert_eq!(extracted.commit_oid, oid_v2);
    assert_eq!(extracted.change_uid, "aaaa1111bbbb2222");

    // 2. Unclosed prefix followed by a valid later marker:
    //    Pass 1 must still replace only the valid later marker.
    let body_with_unclosed_prefix = format!("Unclosed <!-- arks:meta {{oops\n\n{valid_v1}");
    let updated_unclosed = inject_pr_arks_meta(
        &body_with_unclosed_prefix,
        "aaaa1111bbbb2222",
        &stack,
        oid_v2,
    );
    assert!(
        updated_unclosed.starts_with("Unclosed <!-- arks:meta {oops\n\n"),
        "unclosed prefix must stay intact: {updated_unclosed}"
    );
    assert_eq!(
        extract_pr_arks_meta(&updated_unclosed)
            .expect("extract after unclosed")
            .commit_oid,
        oid_v2
    );

    // 3. Malformed closed marker alone (no valid marker anywhere):
    //    Pass 2 falls back to replacing the malformed marker in place.
    let malformed_only = "Header\n\n<!-- arks:meta {broken -->\n\nFooter";
    let repaired = inject_pr_arks_meta(malformed_only, "aaaa1111bbbb2222", &stack, oid_v2);
    assert!(repaired.starts_with("Header\n\n<!-- arks:meta "));
    assert!(repaired.ends_with("\n\nFooter"));
    assert_eq!(repaired.matches("<!-- arks:meta").count(), 1);
    assert_eq!(
        extract_pr_arks_meta(&repaired)
            .expect("extract repaired")
            .commit_oid,
        oid_v2
    );
}

#[test]
fn submit_stack_opts_embeds_or_omits_pr_arks_meta_on_github_and_gitlab() {
    let gh_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gl_descs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gh_bodies_bg = Arc::clone(&gh_bodies);
    let gl_descs_bg = Arc::clone(&gl_descs);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind meta mock");
    let addr = listener.local_addr().expect("local addr");
    let base = format!("http://{addr}");

    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let Ok(req) = read_http_request(&mut stream) else {
                continue;
            };
            let p = req.path.split('?').next().unwrap_or(&req.path);
            let parsed: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let (status, reason, body) = if p == "/repos/acme/meta/pulls" && req.method == "GET" {
                (200, "OK", "[]".to_string())
            } else if p == "/repos/acme/meta/pulls" && req.method == "POST" {
                let body = parsed["body"].as_str().unwrap_or("").to_string();
                gh_bodies_bg.lock().unwrap().push(body.clone());
                (
                    201,
                    "Created",
                    serde_json::json!({
                        "number": 7,
                        "state": "open",
                        "body": body,
                        "html_url": "https://example.invalid/acme/meta/pull/7"
                    })
                    .to_string(),
                )
            } else if p == "/repos/acme/meta/pulls/7" && req.method == "PATCH" {
                if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                    gh_bodies_bg.lock().unwrap().push(body.to_string());
                }
                (
                    200,
                    "OK",
                    serde_json::json!({"number": 7, "state": "open"}).to_string(),
                )
            } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests" && req.method == "GET" {
                (200, "OK", "[]".to_string())
            } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests" && req.method == "POST" {
                let desc = parsed["description"].as_str().unwrap_or("").to_string();
                gl_descs_bg.lock().unwrap().push(desc.clone());
                (
                    201,
                    "Created",
                    serde_json::json!({
                        "iid": 9,
                        "state": "opened",
                        "description": desc,
                        "web_url": "https://example.invalid/acme/meta/-/merge_requests/9"
                    })
                    .to_string(),
                )
            } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests/9" && req.method == "PUT" {
                if let Some(desc) = parsed.get("description").and_then(|v| v.as_str()) {
                    gl_descs_bg.lock().unwrap().push(desc.to_string());
                }
                (
                    200,
                    "OK",
                    serde_json::json!({"iid": 9, "state": "opened"}).to_string(),
                )
            } else {
                (404, "Not Found", "{}".to_string())
            };
            write_http_response_with_headers(&mut stream, status, reason, &[], body.as_bytes());
        }
    });

    let specs = vec![StackCommitSpec {
        change_uid: "9999aaaa8888bbbb".into(),
        commit_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
        branch: "arks/stack/9999aaaa".into(),
        title: "feat: embed meta".into(),
        body: "Human PR description".into(),
    }];

    // Default `submit_stack` embeds `<!-- arks:meta {...} -->` on GitHub and GitLab.
    submit_stack(
        StackForgeProvider::GitHub,
        &base,
        "acme/meta",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("github submit");
    submit_stack(
        StackForgeProvider::GitLab,
        &base,
        "acme/meta",
        "main",
        Some("tok"),
        &specs,
    )
    .expect("gitlab submit");

    let gh_final = gh_bodies.lock().unwrap().last().cloned().expect("gh body");
    let gh_meta = extract_pr_arks_meta(&gh_final).expect("gh pr meta");
    assert_eq!(gh_meta.change_uid, "9999aaaa8888bbbb");
    assert_eq!(
        gh_meta.commit_oid,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(gh_meta.stack, vec!["9999aaaa8888bbbb".to_string()]);
    assert_eq!(gh_final.matches("<!-- arks:meta").count(), 1);

    let gl_final = gl_descs.lock().unwrap().last().cloned().expect("gl desc");
    let gl_meta = extract_pr_arks_meta(&gl_final).expect("gl mr meta");
    assert_eq!(gl_meta, gh_meta);
    assert_eq!(gl_final.matches("<!-- arks:meta").count(), 1);

    // `embed_pr_meta = false` omits `<!-- arks:meta ... -->`.
    gh_bodies.lock().unwrap().clear();
    submit_stack_opts(
        StackForgeProvider::GitHub,
        &base,
        "acme/meta",
        "main",
        Some("tok"),
        &specs,
        false,
    )
    .expect("github submit without meta");
    let gh_no_meta = gh_bodies.lock().unwrap().last().cloned().expect("gh body");
    assert_eq!(extract_pr_arks_meta(&gh_no_meta), None);
}

fn reply(s: &mut impl Write, st: u16, hdrs: &[(&str, &str)], body: &[u8]) {
    write_http_response_with_headers(s, st, "Status", hdrs, body);
}

fn reply_json(s: &mut impl Write, st: u16, hdrs: &[(&str, &str)], v: &serde_json::Value) {
    reply(s, st, hdrs, &serde_json::to_vec(v).expect("json"));
}

fn start_mock(
    mut handle: impl FnMut(&crate::http_min::HttpRequest, &mut std::net::TcpStream) + Send + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            if let Ok(req) = read_http_request(&mut s) {
                handle(&req, &mut s);
            }
        }
    });
    format!("http://{addr}")
}

fn mk_spec(uid: &str, ch: &str, branch: &str) -> StackCommitSpec {
    StackCommitSpec {
        change_uid: uid.into(),
        commit_oid: ch.repeat(40),
        branch: branch.into(),
        title: format!("Layer {ch}"),
        body: String::new(),
    }
}

fn assert_badge(b: &LivePrBadge, uid: &str, rev: &str, ci: &str) {
    assert_eq!(b.change_uid, uid);
    assert_eq!(b.review_state, rev);
    assert_eq!(b.ci_status, ci);
}

fn gql_pr(
    num: u64,
    st: &str,
    hb: (&str, &str),
    body: &str,
    rev: Option<&str>,
    ci: Option<&str>,
) -> serde_json::Value {
    let rollup = ci.map_or(serde_json::Value::Null, |s| serde_json::json!({"state": s}));
    serde_json::json!({
        "number": num, "state": st, "merged": st == "MERGED",
        "headRefName": hb.0, "baseRefName": hb.1, "headRefOid": format!("{num:040x}"),
        "title": format!("PR #{num}"), "body": body,
        "url": format!("http://127.0.0.1/acme/demo/pull/{num}"), "reviewDecision": rev,
        "commits": {"nodes": [{"commit": {"statusCheckRollup": rollup}}]}
    })
}

fn gql_page(next: bool, cur: Option<&str>, nodes: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "data": {"repository": {"pullRequests": {
            "pageInfo": {"hasNextPage": next, "endCursor": cur}, "nodes": nodes
        }}}
    })
}

#[test]
fn github_graphql_batch_pagination_badges_and_sync_without_n_plus_1() {
    #[derive(Default)]
    struct GhState {
        gql: usize,
        rest: usize,
        retargeted: Vec<(u64, String)>,
    }
    let st = Arc::new(Mutex::new(GhState::default()));
    let st_s = Arc::clone(&st);
    let base = start_mock(move |req, s| {
        let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let mut g = st_s.lock().expect("lock");
        if req.method == "POST" && req.path == "/graphql" {
            g.gql += 1;
            let q = v["query"].as_str().unwrap_or("");
            assert!(q.contains("pullRequests(first: 100") && q.contains("statusCheckRollup"));
            let page = if v["variables"]["cursor"].is_null() {
                let b1 = "Ship\n\nArks-Change-Id: 01arz3ndektsv4rrffq69g5fav\nArks-Stack: s-1";
                let n1 = gql_pr(
                    1,
                    "MERGED",
                    ("feat/c1", "main"),
                    b1,
                    Some("APPROVED"),
                    Some("SUCCESS"),
                );
                gql_page(true, Some("cur_1"), vec![n1])
            } else {
                assert_eq!(v["variables"]["cursor"].as_str(), Some("cur_1"));
                let b2 = "```text\nArks-Change-Id: arks-chg-decoy999\n```\n\nChange-Id: I0123456789abcdef";
                let n2 = gql_pr(
                    2,
                    "OPEN",
                    ("feat/c2", "feat/c1"),
                    b2,
                    Some("CHANGES_REQUESTED"),
                    Some("FAILURE"),
                );
                let n3 = gql_pr(
                    3,
                    "OPEN",
                    ("arks/stack/3333cccc", "feat/c2"),
                    "",
                    None,
                    Some("PENDING"),
                );
                gql_page(false, Some("cur_2"), vec![n2, n3])
            };
            reply_json(s, 200, &[], &page);
        } else if req.method == "PATCH" && req.path.starts_with("/repos/acme/demo/pulls/") {
            let num: u64 = req
                .path
                .rsplit('/')
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
            if let Some(b) = v["base"].as_str() {
                g.retargeted.push((num, b.to_string()));
            }
            reply(s, 200, &[], br#"{"state":"open"}"#);
        } else {
            g.rest += 1;
            reply(s, 404, &[], b"{}");
        }
    });

    let badges = fetch_live_pr_badges(StackForgeProvider::GitHub, &base, "acme/demo", Some("t"))
        .expect("gql badges");
    {
        let g = st.lock().expect("l");
        assert_eq!((g.gql, g.rest), (2, 0));
    }
    assert_eq!(badges.len(), 3);
    assert_eq!(badges[0].pr_state, "merged");
    let uid = "01arz3ndektsv4rrffq69g5fav";
    let gid = "I0123456789abcdef";
    let gh = StackForgeProvider::GitHub;
    assert_badge(&badges[0], uid, "approved", "success");
    assert_badge(&badges[1], gid, "changes_requested", "failure");
    assert_badge(&badges[2], "3333cccc", "pending", "pending");

    let specs = vec![
        mk_spec(uid, "1", "local/renamed-1"),
        mk_spec(gid, "2", "local/renamed-2"),
    ];
    let sync = sync_stack_with_forge(gh, &base, "acme/demo", "main", Some("t"), &specs).expect("s");
    assert_eq!(sync.merged_change_uids, vec![uid]);
    assert_eq!(sync.retargeted_prs, vec![(2, "main".to_string())]);
    let g = st.lock().expect("l");
    assert_eq!((g.gql, g.rest), (4, 0));
    assert_eq!(g.retargeted, vec![(2, "main".to_string())]);
}

#[test]
fn http_429_retry_after_and_github_secondary_403_bounded_backoff_recovery() {
    let gh = StackForgeProvider::GitHub;
    for (i, e) in [
        ("https://api.github.com", "https://api.github.com/graphql"),
        ("http://127.0.0.1:8080/", "http://127.0.0.1:8080/graphql"),
        ("https://gh.local/api/v3", "https://gh.local/api/graphql"),
    ] {
        assert_eq!(http::github_graphql_endpoint(i), e);
    }
    let empty: &[(String, String)] = &[];
    let ra0 = [("Retry-After".into(), "0".into())];
    let ra12 = [("Retry-After".into(), "12".into())];
    let r_fut = [("X-RateLimit-Reset".into(), "1003".into())];
    let r_past = [("X-RateLimit-Reset".into(), "999".into())];
    let rem0 = [("X-RateLimit-Remaining".into(), "0".into())];
    for (h, a, cap, exp) in [
        (ra0.as_slice(), 0, 5_000, 0),
        (ra12.as_slice(), 0, 20, 20),
        (r_fut.as_slice(), 0, 5_000, 3_000),
        (r_past.as_slice(), 0, 500, 0),
        (empty, 0, 5_000, 50),
        (empty, 1, 5_000, 100),
        (empty, 2, 5_000, 200),
        (empty, 2, 20, 20),
    ] {
        assert_eq!(http::compute_retry_delay_ms(h, a, 1_000, cap), exp);
    }
    for (allow, st, h, exp) in [
        (false, 429, empty, true),
        (false, 403, rem0.as_slice(), true),
        (false, 403, empty, false),
        (false, 503, empty, false),
        (true, 503, empty, true),
    ] {
        assert_eq!(
            http::should_retry_http_response(gh, "POST", allow, st, h),
            exp
        );
    }

    let counts = Arc::new((
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    ));
    let c_s = Arc::clone(&counts);
    let base = start_mock(move |req, s| {
        let rl = [("X-RateLimit-Remaining", "0"), ("X-RateLimit-Reset", "0")];
        if req.method == "POST" && req.path == "/graphql" {
            match c_s.0.fetch_add(1, Ordering::SeqCst) {
                0 => reply(s, 429, &[("Retry-After", "0")], b"{}"),
                1 => reply(s, 403, &rl, b"{}"),
                2 => reply(s, 503, &[("Retry-After", "0")], b"{}"),
                _ => {
                    let hb = ("arks/stack/4242aaaa", "main");
                    let pr = gql_pr(42, "OPEN", hb, "", Some("APPROVED"), Some("SUCCESS"));
                    reply_json(s, 200, &[], &gql_page(false, None, vec![pr]));
                }
            }
        } else if req.method == "POST" && req.path == "/repos/acme/no-retry/pulls" {
            c_s.1.fetch_add(1, Ordering::SeqCst);
            reply(s, 503, &[("Retry-After", "0")], b"{}");
        } else if req.method == "POST" && req.path == "/repos/acme/retry-429/pulls" {
            if c_s.2.fetch_add(1, Ordering::SeqCst) == 0 {
                reply(s, 429, &[("Retry-After", "0")], b"{}");
            } else {
                reply(s, 201, &[], br#"{"number":7,"state":"open"}"#);
            }
        } else {
            reply(s, 404, &[], b"{}");
        }
    });

    let badges = fetch_live_pr_badges(gh, &base, "acme/retry", Some("t")).expect("retry ok");
    assert_eq!(
        (counts.0.load(Ordering::SeqCst), badges[0].pr_number),
        (4, 42)
    );
    assert_badge(&badges[0], "4242aaaa", "approved", "success");

    let post =
        |p| http::forge_http_exchange(gh, &base, "POST", p, Some("t"), Some("{}")).expect("p");
    assert_eq!(
        (
            post("/repos/acme/no-retry/pulls").status,
            counts.1.load(Ordering::SeqCst)
        ),
        (503, 1)
    );
    assert_eq!(
        (
            post("/repos/acme/retry-429/pulls").status,
            counts.2.load(Ordering::SeqCst)
        ),
        (201, 2)
    );
}

#[test]
fn gitlab_mr_notes_upsert_pagination_pipeline_badges_and_429_retry() {
    struct GlState {
        mrs: Vec<serde_json::Value>,
        notes: BTreeMap<u64, Vec<serde_json::Value>>,
        next_id: u64,
        rl_429: usize,
        posts: usize,
        puts: usize,
    }
    let st = Arc::new(Mutex::new(GlState {
        mrs: Vec::new(),
        notes: BTreeMap::new(),
        next_id: 100,
        rl_429: 1,
        posts: 0,
        puts: 0,
    }));
    let st_s = Arc::clone(&st);
    let base = start_mock(move |req, s| {
        let pfx = "/api/v4/projects/acme%2Fstack/merge_requests";
        let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
        let v: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let mut g = st_s.lock().expect("lock");
        if path == pfx && req.method == "GET" {
            reply_json(s, 200, &[], &serde_json::Value::Array(g.mrs.clone()));
        } else if path == pfx && req.method == "POST" {
            let iid = (g.mrs.len() as u64) + 1;
            let mr = serde_json::json!({
                "iid": iid, "state": "opened", "title": v["title"], "description": v["description"],
                "source_branch": v["source_branch"], "target_branch": v["target_branch"],
                "approved_by": [{"user": {"username": "alice"}}], "detailed_merge_status": "mergeable",
                "head_pipeline": {"status": "success"}
            });
            g.mrs.push(mr.clone());
            reply_json(s, 201, &[], &mr);
        } else if let Some(rest) = path.strip_prefix(&format!("{pfx}/")) {
            let segs: Vec<&str> = rest.split('/').collect();
            let iid = segs
                .first()
                .and_then(|x| x.parse::<u64>().ok())
                .unwrap_or(0);
            if segs.len() == 1 && req.method == "PUT" {
                if let Some(mr) = g.mrs.iter_mut().find(|m| m["iid"].as_u64() == Some(iid)) {
                    if let Some(d) = v["description"].as_str() {
                        mr["description"] = serde_json::json!(d);
                    }
                    if let Some(tb) = v["target_branch"].as_str() {
                        mr["target_branch"] = serde_json::json!(tb);
                    }
                    let out = mr.clone();
                    reply_json(s, 200, &[], &out);
                    return;
                }
            } else if segs.len() == 2 && segs[1] == "notes" && req.method == "GET" {
                if g.rl_429 > 0 {
                    g.rl_429 -= 1;
                    reply(s, 429, &[("Retry-After", "0")], b"{}");
                    return;
                }
                let p = query
                    .split('&')
                    .find_map(|k| k.strip_prefix("page="))
                    .and_then(|x| x.parse::<usize>().ok())
                    .unwrap_or(1);
                let all = g.notes.get(&iid).cloned().unwrap_or_default();
                let idx = p.saturating_sub(1);
                let (slice, next) = if idx < all.len() {
                    let nx = if idx + 1 < all.len() {
                        (p + 1).to_string()
                    } else {
                        String::new()
                    };
                    (vec![all[idx].clone()], nx)
                } else {
                    (Vec::new(), String::new())
                };
                let arr = serde_json::Value::Array(slice);
                reply_json(s, 200, &[("X-Next-Page", &next)], &arr);
                return;
            } else if segs.len() == 2 && segs[1] == "notes" && req.method == "POST" {
                g.posts += 1;
                let id = g.next_id;
                g.next_id += 1;
                let note = serde_json::json!({"id": id, "body": v["body"]});
                g.notes.entry(iid).or_default().push(note.clone());
                reply_json(s, 201, &[], &note);
                return;
            } else if segs.len() == 3 && segs[1] == "notes" && req.method == "PUT" {
                g.puts += 1;
                let nid = segs[2].parse::<u64>().unwrap_or(0);
                let list = g.notes.entry(iid).or_default();
                if let Some(n) = list.iter_mut().find(|n| n["id"].as_u64() == Some(nid)) {
                    n["body"] = v["body"].clone();
                    let out = n.clone();
                    reply_json(s, 200, &[], &out);
                    return;
                }
            }
            reply(s, 404, &[], b"{}");
        } else {
            reply(s, 404, &[], b"{}");
        }
    });

    let gl = StackForgeProvider::GitLab;
    let uid = "01arz3ndektsv4rrffq69g5fav";
    let mut specs = vec![mk_spec(uid, "a", "arks/stack/01arz3nd")];
    submit_stack(gl, &base, "acme/stack", "main", Some("gl"), &specs).expect("gl1");
    {
        let g = st.lock().expect("l");
        assert_eq!((g.rl_429, g.posts, g.puts), (0, 1, 0));
    }

    specs[0].commit_oid = "b".repeat(40);
    submit_stack(gl, &base, "acme/stack", "main", Some("gl"), &specs).expect("gl2");
    {
        let mut g = st.lock().expect("l");
        assert_eq!((g.posts, g.puts, g.notes[&1].len()), (1, 1, 1));
        let nb = g.notes[&1][0]["body"].as_str().expect("body");
        assert_eq!(
            extract_pr_arks_meta(nb).expect("m").commit_oid,
            "b".repeat(40)
        );
        assert_eq!(
            extract_pr_trailers(nb).effective_change_id.as_deref(),
            Some(uid)
        );
        assert!(extract_stack_id_from_pr_text(nb).is_some());

        g.mrs[0]["description"] = serde_json::json!("");
        g.mrs[0]["source_branch"] = serde_json::json!("feat/renamed-mr1");
        g.mrs.push(serde_json::json!({
            "iid": 2, "state": "opened", "source_branch": "arks/stack/2222bbbb",
            "target_branch": "main", "description": "", "detailed_merge_status": "not_approved",
            "head_pipeline": {"status": "failed"}
        }));
        g.mrs.push(serde_json::json!({
            "iid": 3, "state": "opened", "source_branch": "arks/stack/3333cccc",
            "target_branch": "main", "description": "", "approved_by": [{"user": {"username": "bob"}}],
            "detailed_merge_status": "requested_changes", "head_pipeline": {"status": "pending"}
        }));
        g.notes
            .entry(1)
            .or_default()
            .insert(0, serde_json::json!({"id": 50, "body": "LGTM"}));
        g.rl_429 = 1;
    }

    let badges = fetch_live_pr_badges(gl, &base, "acme/stack", Some("gl")).expect("gl badges");
    assert_eq!((st.lock().expect("l").rl_429, badges.len()), (0, 3));
    assert_badge(&badges[0], uid, "approved", "success");
    assert_badge(&badges[1], "2222bbbb", "review_required", "failure");
    assert_badge(&badges[2], "3333cccc", "changes_requested", "pending");
}

#[test]
fn clone_free_trailer_extraction_ignores_fenced_code_blocks_and_prefers_arks_meta() {
    let uid_of = extract_change_uid_from_pr_text;
    let sid_of = extract_stack_id_from_pr_text;
    let masked = "```md\nArks-Change-Id: arks-chg-fenced_bt\nArks-Stack: stack-f\n```\n\
        ~~~\nChange-Id: I0123456789abcdef\n~~~\n> Arks-Change-Id: arks-chg-q\n    \
        Arks-Change-Id: arks-chg-ind\n<!-- Arks-Change-Id: arks-chg-html -->";
    assert_eq!((uid_of(masked), sid_of(masked)), (None, None));

    let real = format!(
        "{masked}\n\nChange-Id: I0123456789abcdef\nArks-Change-Id: arks-chg-real_01\nArks-Stack: stack-feat/auth\n"
    );
    assert_eq!(uid_of(&real).as_deref(), Some("arks-chg-real_01"));
    assert_eq!(sid_of(&real).as_deref(), Some("stack-feat/auth"));
    let gerrit = uid_of("S\n\nChange-Id: I0123456789abcdef\n");
    assert_eq!(gerrit.as_deref(), Some("I0123456789abcdef"));

    let uid = "01arz3ndektsv4rrffq69g5fav";
    let with_meta = inject_pr_arks_meta(&real, uid, &[uid.into()], &"c".repeat(40));
    assert_eq!(uid_of(&with_meta).as_deref(), Some(uid));
    assert_eq!(sid_of(&with_meta).as_deref(), Some("stack-feat/auth"));

    let note = render_gitlab_meta_note(uid, &[uid.into()], &"d".repeat(40));
    assert_eq!(extract_pr_arks_meta(&note).expect("meta").change_uid, uid);
    let tr = extract_pr_trailers(&note);
    assert_eq!(tr.arks_change_id.as_deref(), Some(uid));
    assert_eq!(tr.arks_stack.as_deref(), Some("stack-01arz3ndektsv4rr"));
}

#[test]
fn rejects_untrusted_head_sha_slug_and_remote_authority_confusion() {
    let base = "http://127.0.0.1:9";
    let long = "a".repeat(65);
    for sha in ["../x", "dead/../../x", "abc", "", &long, "dead\r\n"] {
        assert_eq!(
            providers::fetch_github_check_runs_status(base, "acme/demo", sha, None),
            None
        );
    }
    for s in "a/../b|a/b?q|a/b#f|a/b\\x|a/b c|a/b\r\n|a/b\0".split('|') {
        assert!(providers::validate_github_slug(s).is_err());
        assert!(providers::validate_gitlab_slug(s).is_err());
    }
    assert!(fetch_live_pr_badges(StackForgeProvider::GitHub, base, "a/../b", None).is_err());
    assert!(fetch_live_pr_badges(StackForgeProvider::GitLab, base, "a/b?q=1", None).is_err());
    for raw in [
        "https://evil.invalid?@api.github.com",
        "https://evil.invalid#@api.github.com",
        "https://evil.invalid\\@api.github.com",
    ] {
        assert_eq!(parse_remote_url_parts(raw).expect("p").host, "evil.invalid");
    }
}
