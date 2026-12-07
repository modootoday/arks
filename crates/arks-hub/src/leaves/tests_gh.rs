//! gh-symmetric core leaves (pr, issue, repo, release, label, search, ruleset)
//! against an in-process `arks serve` forge with Git content (host-run; not a
//! Docker receipt). Branch content is written straight into the forge's Git
//! directory with the arks Git crates, as a push would leave it.

use super::tests::{Forge, is_api, is_usage, json_of};
use super::{Fail, issue, label, pr, release, repo, ruleset, search};
use crate::forge::git::GitRepo;
use serde_json::json;

/// Create `local/<name>` with a README and a `feature` branch adding `a.txt`.
fn repo_with_feature(f: &Forge, name: &str) -> GitRepo {
    f.ok(
        repo::run,
        &["create", name, "--public", "--add-readme", "-d", "demo"],
    );
    let dir = f.dir.join("data/git/local").join(format!("{name}.git"));
    let mut g = GitRepo::open(&dir).expect("forge git dir");
    let main = g.resolve("main").expect("main tip");
    g.set_branch("feature", &main).unwrap();
    g.commit_files(
        "feature",
        &[("a.txt".into(), b"alpha\n".to_vec())],
        "Add a\n\nmore",
        "dev",
        1_800_000_000,
    )
    .unwrap();
    g
}

#[test]
fn pr_checks_rulesets_and_merge() {
    let f = Forge::start();
    let g = repo_with_feature(&f, "gx");
    let r = ["-R", "local/gx"];
    let url = f.ok(
        pr::run,
        &[
            "create", "-H", "feature", "-B", "main", "-t", "Add a", "-b", "body", "-l", "enh",
            r[0], r[1],
        ],
    );
    assert!(url.trim().ends_with("/local/gx/pull/1"), "{url}");
    assert!(
        f.ok(pr::run, &["diff", "1", "--name-only", r[0], r[1]])
            .contains("a.txt")
    );
    let diff = f.ok(pr::run, &["diff", "1", r[0], r[1]]);
    assert!(
        diff.contains("+++ b/a.txt") && diff.contains("+alpha"),
        "{diff}"
    );
    let list = f.ok(pr::run, &["list", r[0], r[1]]);
    assert!(list.starts_with("1\tAdd a\tfeature\tOPEN\t"), "{list}");
    assert!(
        is_api(f.run(pr::run, &["checks", "1", r[0], r[1]])),
        "no checks yet"
    );

    let head = g.resolve("feature").unwrap().to_hex();
    f.api(
        "POST",
        &format!("/repos/local/gx/statuses/{head}"),
        Some(json!({"state": "pending", "context": "ci"})),
    );
    assert!(matches!(
        f.run(pr::run, &["checks", "1", r[0], r[1]]),
        Err(Fail::Exit(8))
    ));
    f.api(
        "POST",
        &format!("/repos/local/gx/statuses/{head}"),
        Some(json!({"state": "success", "context": "ci"})),
    );
    let checks = f.ok(pr::run, &["checks", "1", r[0], r[1]]);
    assert!(checks.starts_with("ci\tpass\t"), "{checks}");
    let cj = json_of(&f.ok(
        pr::run,
        &["checks", "1", "--json", "name,bucket", r[0], r[1]],
    ));
    assert_eq!(cj, json!([{"bucket": "pass", "name": "ci"}]));

    f.api("POST", "/repos/local/gx/rulesets", Some(json!({
        "name": "main-guard",
        "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
        "rules": [{"type": "pull_request", "parameters": {"required_approving_review_count": 1}}],
    })));
    assert!(
        f.ok(ruleset::run, &["list", r[0], r[1]])
            .contains("main-guard")
    );
    assert!(
        f.ok(ruleset::run, &["check", "main", r[0], r[1]])
            .contains("1 rules apply to branch main")
    );
    match f.run(pr::run, &["merge", "1", "--merge", r[0], r[1]]) {
        Err(Fail::Api(m)) => assert!(m.contains("approving review"), "{m}"),
        other => panic!("merge should be blocked: {other:?}"),
    }
    assert!(
        is_usage(f.run(pr::run, &["merge", "1", r[0], r[1]])),
        "method required"
    );
    f.ok(pr::run, &["review", "1", "--approve", r[0], r[1]]);
    f.ok(pr::run, &["merge", "1", "--merge", r[0], r[1]]);
    let tip = g.resolve("main").unwrap();
    assert_eq!(g.commit(&tip).unwrap().parents.len(), 2, "merge commit");
    assert!(g.lookup(&tip, "a.txt").unwrap().is_some());
    let v = json_of(&f.ok(
        pr::run,
        &[
            "view",
            "1",
            "--json",
            "state,labels,mergeCommit",
            r[0],
            r[1],
        ],
    ));
    assert_eq!(v["state"], json!("MERGED"));
    assert_eq!(v["labels"][0]["name"], json!("enh"));
    assert_eq!(v["mergeCommit"]["oid"], json!(tip.to_hex()));
    let reverted = f.ok(pr::run, &["revert", "1", r[0], r[1]]);
    assert!(reverted.trim().ends_with("/pull/2"), "{reverted}");
    let rev_tip = g.resolve("revert-1-feature").unwrap();
    assert!(
        g.lookup(&rev_tip, "a.txt").unwrap().is_none(),
        "revert drops a.txt"
    );
    // gh refuses unknown flags; jq needs --json.
    assert!(is_usage(f.run(pr::run, &["list", "--nope"])));
    assert!(is_usage(
        f.run(pr::run, &["list", "--jq", ".x", r[0], r[1]])
    ));
}

#[test]
fn update_branch_squash_and_conflicts() {
    let f = Forge::start();
    let mut g = repo_with_feature(&f, "gu");
    let r = ["-R", "local/gu"];
    g.commit_files(
        "main",
        &[("b.txt".into(), b"beta\n".to_vec())],
        "Add b",
        "dev",
        1_800_000_100,
    )
    .unwrap();
    f.ok(
        pr::run,
        &[
            "create", "-H", "feature", "-t", "Add a", "-b", "", r[0], r[1],
        ],
    );
    f.ok(pr::run, &["update-branch", "1", r[0], r[1]]);
    let head = g.resolve("feature").unwrap();
    assert!(
        g.lookup(&head, "b.txt").unwrap().is_some(),
        "base merged into head"
    );
    f.ok(
        pr::run,
        &["merge", "1", "--squash", "-t", "Squashed", r[0], r[1]],
    );
    let tip = g.resolve("main").unwrap();
    let c = g.commit(&tip).unwrap();
    assert_eq!(c.parents.len(), 1);
    assert!(c.message.starts_with("Squashed"), "{}", c.message);
    // A path changed differently on both sides is a conflict → not mergeable.
    let main = g.resolve("main").unwrap();
    g.set_branch("x", &main).unwrap();
    g.commit_files(
        "x",
        &[("a.txt".into(), b"x\n".to_vec())],
        "x",
        "dev",
        1_800_000_200,
    )
    .unwrap();
    g.commit_files(
        "main",
        &[("a.txt".into(), b"y\n".to_vec())],
        "y",
        "dev",
        1_800_000_300,
    )
    .unwrap();
    f.ok(
        pr::run,
        &["create", "-H", "x", "-t", "X", "-b", "", r[0], r[1]],
    );
    match f.run(pr::run, &["merge", "2", "--rebase", r[0], r[1]]) {
        Err(Fail::Api(m)) => assert!(m.contains("not mergeable"), "{m}"),
        other => panic!("conflict expected: {other:?}"),
    }
}

#[test]
fn issue_develop_artifacts_and_search() {
    let f = Forge::start();
    let g = repo_with_feature(&f, "gi");
    let r = ["-R", "local/gi"];
    let url = f.ok(
        issue::run,
        &[
            "create",
            "-t",
            "Login fails",
            "-b",
            "trace",
            "-l",
            "bug",
            "-a",
            "@me",
            r[0],
            r[1],
        ],
    );
    assert!(url.trim().ends_with("/local/gi/issues/1"), "{url}");
    assert!(
        f.ok(issue::run, &["list", r[0], r[1]])
            .starts_with("1\tOPEN\tLogin fails\tbug\t")
    );
    f.ok(issue::run, &["develop", "1", "-n", "fix-login", r[0], r[1]]);
    assert!(
        g.resolve("refs/heads/fix-login").is_some(),
        "branch created on the forge"
    );
    assert!(
        f.ok(issue::run, &["develop", "1", "--list", r[0], r[1]])
            .contains("fix-login")
    );
    let plan = f.file("plan.md", "# plan\n");
    f.ok(
        issue::run,
        &[
            "artifact",
            "create",
            "1",
            &format!("{plan}#My plan"),
            "https://ex.invalid/run",
            r[0],
            r[1],
        ],
    );
    let arts = json_of(&f.ok(
        issue::run,
        &[
            "artifact",
            "list",
            "1",
            "--json",
            "number,name,type",
            r[0],
            r[1],
        ],
    ));
    assert_eq!(
        arts,
        json!([{"name": "My plan", "number": 1, "type": "generic"}, {"name": "ex.invalid", "number": 2, "type": "link"}])
    );
    f.ok(
        issue::run,
        &["artifact", "edit", "1", "1", "--body", "v2", r[0], r[1]],
    );
    assert!(
        f.ok(
            issue::run,
            &["artifact", "view", "1", "1", "--version", "1", r[0], r[1]]
        )
        .contains("# plan")
    );
    assert!(is_api(f.run(
        issue::run,
        &[
            "artifact",
            "edit",
            "1",
            "2",
            "--body",
            "not a url",
            r[0],
            r[1]
        ]
    )));
    assert!(
        is_usage(f.run(issue::run, &["artifact", "delete", "1", "2", r[0], r[1]])),
        "needs --yes"
    );
    f.ok(
        issue::run,
        &["artifact", "delete", "1", "2", "--yes", r[0], r[1]],
    );
    f.ok(
        issue::run,
        &[
            "close",
            "1",
            "-r",
            "not planned",
            "-c",
            "wontfix",
            r[0],
            r[1],
        ],
    );
    let v = json_of(&f.ok(
        issue::run,
        &[
            "view",
            "1",
            "--json",
            "state,stateReason,comments",
            r[0],
            r[1],
        ],
    ));
    assert_eq!(v["state"], json!("CLOSED"));
    assert_eq!(v["stateReason"], json!("NOT_PLANNED"));
    assert_eq!(v["comments"].as_array().map(Vec::len), Some(1));

    // Feature content is not on the default branch; no result is an error, like gh.
    assert!(is_api(
        f.run(search::run, &["code", "alpha", "--repo", "local/gi"])
    ));
    let code = f.ok(search::run, &["code", "demo", "--repo", "local/gi"]);
    assert!(code.contains("local/gi:README.md:demo"), "{code}");
    let commits = f.ok(search::run, &["commits", "Add", "--repo", "local/gi"]);
    assert!(commits.contains("\tAdd a\tdev\t"), "{commits}");
    let issues = f.ok(
        search::run,
        &[
            "issues",
            "--state",
            "closed",
            "--label",
            "bug",
            "--json",
            "number",
            "--jq",
            ".[].number",
        ],
    );
    assert_eq!(issues.trim(), "1");
    assert!(is_api(f.run(search::run, &["repos", "nomatch-anywhere"])));
}

#[test]
fn releases_labels_and_templates() {
    let f = Forge::start();
    let g = repo_with_feature(&f, "gr");
    let r = ["-R", "local/gr"];
    let bin = f.file("tool.bin", "bytes\n");
    f.ok(
        release::run,
        &[
            "create",
            "v1.0.0",
            &format!("{bin}#The tool"),
            "--generate-notes",
            r[0],
            r[1],
        ],
    );
    assert!(
        g.resolve("refs/tags/v1.0.0").is_some(),
        "tag created at the target"
    );
    let v = json_of(&f.ok(
        release::run,
        &[
            "view",
            "v1.0.0",
            "--json",
            "tagName,isDraft,assets,body",
            r[0],
            r[1],
        ],
    ));
    assert_eq!(v["isDraft"], json!(false));
    assert_eq!(v["assets"][0]["label"], json!("The tool"));
    assert!(v["body"].as_str().unwrap().contains("What's Changed"));
    let list = f.ok(release::run, &["list", r[0], r[1]]);
    assert!(list.starts_with("v1.0.0\tLatest\tv1.0.0\t"), "{list}");
    let out_dir = f.dir.join("dl");
    f.ok(
        release::run,
        &[
            "download",
            "v1.0.0",
            "-p",
            "tool*",
            "-D",
            out_dir.to_str().unwrap(),
            r[0],
            r[1],
        ],
    );
    assert_eq!(
        std::fs::read_to_string(out_dir.join("tool.bin")).unwrap(),
        "bytes\n"
    );
    assert!(
        is_api(f.run(
            release::run,
            &[
                "download",
                "v1.0.0",
                "-p",
                "tool*",
                "-D",
                out_dir.to_str().unwrap(),
                r[0],
                r[1]
            ]
        )),
        "exists without --clobber"
    );
    f.ok(
        release::run,
        &["upload", "v1.0.0", &bin, "--clobber", r[0], r[1]],
    );
    f.ok(
        release::run,
        &["delete-asset", "v1.0.0", "tool.bin", "-y", r[0], r[1]],
    );
    f.ok(
        release::run,
        &["delete", "v1.0.0", "--cleanup-tag", "-y", r[0], r[1]],
    );
    assert!(
        g.resolve("refs/tags/v1.0.0").is_none(),
        "--cleanup-tag removes the tag"
    );

    f.ok(
        label::run,
        &["create", "bug", "-c", "#FF0000", "-d", "broken", r[0], r[1]],
    );
    assert!(is_api(f.run(label::run, &["create", "bug", r[0], r[1]])));
    f.ok(
        label::run,
        &["create", "bug", "-c", "00ff00", "--force", r[0], r[1]],
    );
    assert!(
        f.ok(label::run, &["list", r[0], r[1]])
            .contains("bug\tbroken\t#00FF00")
    );

    assert!(
        f.ok(repo::run, &["gitignore", "list"])
            .lines()
            .any(|l| l == "Rust")
    );
    assert!(
        f.ok(repo::run, &["gitignore", "view", "rust"])
            .contains("/target/")
    );
    assert!(
        f.ok(repo::run, &["license", "view", "apache-2.0"])
            .contains("SPDX-License-Identifier: Apache-2.0")
    );
    assert!(is_api(f.run(repo::run, &["license", "view", "nope"])));
    let listing = f.ok(repo::run, &["read-dir", r[0], r[1]]);
    assert_eq!(listing.trim(), "README.md");
    assert_eq!(
        f.ok(
            repo::run,
            &["read-file", "a.txt", "--ref", "feature", r[0], r[1]]
        ),
        "alpha\n"
    );
    let clone = f.ok(repo::run, &["clone", "local/gr", "work"]);
    assert!(
        clone.contains("recipe=arks clone ") && clone.trim_end().ends_with(" work"),
        "{clone}"
    );
}

/// Concurrent `issue edit` / `pr edit` label and assignee changes are deltas: no
/// editor drops another's change (concurrency contract of the multi-agent SoT).
#[test]
fn concurrent_list_edits_are_deltas() {
    let f = Forge::start();
    let _g = repo_with_feature(&f, "storm");
    let r = ["-R", "local/storm"];
    f.ok(
        issue::run,
        &["create", "-t", "storm", "-b", "x", r[0], r[1]],
    );
    f.ok(
        pr::run,
        &[
            "create", "-H", "feature", "-B", "main", "-t", "t", "-b", "b", r[0], r[1],
        ],
    );
    let names: Vec<String> = (0..8).map(|k| format!("l{k}")).collect();
    std::thread::scope(|s| {
        for name in &names {
            let f = &f;
            s.spawn(move || {
                f.ok(issue::run, &["edit", "1", "--add-label", name, r[0], r[1]]);
                f.ok(
                    pr::run,
                    &[
                        "edit",
                        "1",
                        "--add-label",
                        name,
                        "--add-assignee",
                        name,
                        r[0],
                        r[1],
                    ],
                );
            });
        }
    });
    let list = |leaf: super::tests::Leaf, field: &str| -> Vec<String> {
        let v = json_of(&f.ok(leaf, &["view", "1", "--json", field, r[0], r[1]]));
        let mut out: Vec<String> = v[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| {
                x["login"]
                    .as_str()
                    .or(x["name"].as_str())
                    .unwrap()
                    .to_string()
            })
            .collect();
        out.sort();
        out
    };
    assert_eq!(list(issue::run, "labels"), names);
    assert_eq!(list(pr::run, "labels"), names);
    assert_eq!(list(pr::run, "assignees"), names);
    std::thread::scope(|s| {
        for name in names.iter().step_by(2) {
            let f = &f;
            s.spawn(move || {
                f.ok(
                    issue::run,
                    &[
                        "edit",
                        "1",
                        "--remove-label",
                        name,
                        "--remove-label",
                        "absent",
                        r[0],
                        r[1],
                    ],
                );
                f.ok(pr::run, &["edit", "1", "--remove-label", name, r[0], r[1]]);
            });
        }
    });
    let odd: Vec<String> = names.iter().skip(1).step_by(2).cloned().collect();
    assert_eq!(list(issue::run, "labels"), odd);
    assert_eq!(list(pr::run, "labels"), odd);
    assert!(is_usage(f.run(issue::run, &["edit", "1", r[0], r[1]])));
}

/// `pr view --json files,commits,comments` carries the pull's files, commits and
/// comment ids like gh.
#[test]
fn pr_view_json_files_commits_comments() {
    let f = Forge::start();
    let _g = repo_with_feature(&f, "pv");
    let r = ["-R", "local/pv"];
    f.ok(
        pr::run,
        &[
            "create", "-H", "feature", "-B", "main", "-t", "t", "-b", "b", r[0], r[1],
        ],
    );
    f.ok(pr::run, &["comment", "1", "-b", "hello", r[0], r[1]]);
    let v = json_of(&f.ok(
        pr::run,
        &["view", "1", "--json", "files,commits,comments", r[0], r[1]],
    ));
    assert_eq!(
        v["files"],
        json!([{"path": "a.txt", "additions": 1, "deletions": 0}])
    );
    assert_eq!(v["commits"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["commits"][0]["messageHeadline"], "Add a");
    assert_eq!(v["commits"][0]["messageBody"], "more");
    assert_eq!(v["comments"][0]["body"], "hello");
    assert!(
        v["comments"][0]["id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{v}"
    );
}

struct MockGitHub {
    ctx: super::Ctx,
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, String, serde_json::Value)>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockGitHub {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_mock_github<F>(handler: F) -> MockGitHub
where
    F: Fn(&str, &str, &serde_json::Value) -> (u16, &'static str, serde_json::Value)
        + Send
        + 'static,
{
    use crate::http_min::{read_http_request, write_http_response};
    use std::net::TcpListener;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handle = std::thread::spawn(move || {
        while !stop2.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    if let Ok(req) = read_http_request(&mut stream) {
                        let body_json = if req.body.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null)
                        };
                        seen2.lock().unwrap().push((
                            req.method.clone(),
                            req.path.clone(),
                            body_json.clone(),
                        ));
                        let (code, reason, resp) = handler(&req.method, &req.path, &body_json);
                        let bytes = resp.to_string().into_bytes();
                        let _ = write_http_response(
                            &mut stream,
                            code,
                            reason,
                            "application/json",
                            &bytes,
                        );
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    let ctx = super::Ctx {
        base: format!("http://127.0.0.1:{port}"),
        token: Some("tok_test".into()),
        default_repo: Some("modootoday/arks".into()),
    };
    MockGitHub {
        ctx,
        seen,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn pr_create_uses_html_url_and_attaches_labels_via_issues_endpoint() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fail_labels = std::sync::Arc::new(AtomicBool::new(false));
    let fail_labels2 = fail_labels.clone();
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("POST", "/repos/modootoday/arks/pulls") => (
            201,
            "Created",
            json!({
                "number": 591,
                "html_url": "https://github.com/modootoday/arks/pull/591",
                "labels": []
            }),
        ),
        ("POST", "/repos/modootoday/arks/issues/591/labels") => {
            if fail_labels2.load(Ordering::SeqCst) {
                (
                    422,
                    "Unprocessable Entity",
                    json!({"message": "label missing"}),
                )
            } else {
                (200, "OK", json!([{"name": "port/none"}, {"name": "bug"}]))
            }
        }
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    let mut out = Vec::new();
    let args: Vec<String> = [
        "create",
        "-B",
        "main",
        "-H",
        "agy/fix/test",
        "-t",
        "fix(hub): test",
        "-b",
        "body",
        "-l",
        "port/none",
        "--label",
        "bug",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    pr::run(&mock.ctx, &args, &mut out).expect("pr create succeeds");
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        "https://github.com/modootoday/arks/pull/591"
    );

    {
        let log = mock.seen.lock().unwrap();
        assert_eq!(log.len(), 2, "{log:?}");
        assert_eq!(log[0].0, "POST");
        assert_eq!(log[0].1, "/repos/modootoday/arks/pulls");
        assert_eq!(log[1].0, "POST");
        assert_eq!(log[1].1, "/repos/modootoday/arks/issues/591/labels");
        assert_eq!(log[1].2, json!({"labels": ["port/none", "bug"]}));
    }

    // Label failure still prints the created html_url and returns an explicit error.
    fail_labels.store(true, Ordering::SeqCst);
    let mut err_out = Vec::new();
    let err = pr::run(&mock.ctx, &args, &mut err_out).unwrap_err();
    assert_eq!(
        String::from_utf8(err_out).unwrap().trim(),
        "https://github.com/modootoday/arks/pull/591"
    );
    match err {
        Fail::Api(msg) => {
            assert!(msg.contains("modootoday/arks#591"), "{msg}");
            assert!(msg.contains("port/none, bug"), "{msg}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn pr_merge_auto_and_disable_auto_fallback_to_graphql_on_rest_404() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let gql_error = std::sync::Arc::new(AtomicBool::new(false));
    let gql_error2 = gql_error.clone();
    let mock = spawn_mock_github(move |method, path, body| match (method, path) {
        ("GET", "/repos/modootoday/arks/pulls/591") => (
            200,
            "OK",
            json!({
                "number": 591,
                "node_id": "PR_kwDO_test_591",
                "title": "test pr",
                "state": "open",
                "head": {"ref": "feat", "sha": "deadbeef"}
            }),
        ),
        ("PUT", "/repos/modootoday/arks/pulls/591/auto-merge")
        | ("DELETE", "/repos/modootoday/arks/pulls/591/auto-merge") => {
            (404, "Not Found", json!({"message": "Not Found"}))
        }
        ("POST", "/graphql") => {
            if gql_error2.load(Ordering::SeqCst) {
                (
                    200,
                    "OK",
                    json!({"errors": [{"message": "Pull request is in clean status"}]}),
                )
            } else if body["query"]
                .as_str()
                .is_some_and(|q| q.contains("enablePullRequestAutoMerge"))
            {
                (
                    200,
                    "OK",
                    json!({"data": {"enablePullRequestAutoMerge": {"pullRequest": {"number": 591}}}}),
                )
            } else {
                (
                    200,
                    "OK",
                    json!({"data": {"disablePullRequestAutoMerge": {"pullRequest": {"number": 591}}}}),
                )
            }
        }
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    let mut out = Vec::new();
    let merge_args: Vec<String> = ["merge", "591", "--auto", "--merge"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &merge_args, &mut out).expect("auto-merge fallback succeeds");

    let squash_args: Vec<String> = ["merge", "591", "--auto", "--squash"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &squash_args, &mut out).expect("auto-merge squash fallback succeeds");

    let disable_args: Vec<String> = ["merge", "591", "--disable-auto"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &disable_args, &mut out).expect("disable-auto fallback succeeds");

    {
        let log = mock.seen.lock().unwrap();
        let gql_calls: Vec<&serde_json::Value> = log
            .iter()
            .filter(|(m, p, _)| m == "POST" && p == "/graphql")
            .map(|(_, _, b)| b)
            .collect();
        assert_eq!(gql_calls.len(), 3, "{gql_calls:?}");
        assert_eq!(
            gql_calls[0]["variables"]["input"]["pullRequestId"],
            "PR_kwDO_test_591"
        );
        assert_eq!(gql_calls[0]["variables"]["input"]["mergeMethod"], "MERGE");
        assert_eq!(gql_calls[1]["variables"]["input"]["mergeMethod"], "SQUASH");
        assert!(
            gql_calls[2]["query"]
                .as_str()
                .unwrap()
                .contains("disablePullRequestAutoMerge")
        );
        assert_eq!(
            gql_calls[2]["variables"]["input"]["pullRequestId"],
            "PR_kwDO_test_591"
        );
    }

    gql_error.store(true, Ordering::SeqCst);
    let err = pr::run(&mock.ctx, &merge_args, &mut out).unwrap_err();
    match err {
        Fail::Api(msg) => assert!(msg.contains("Pull request is in clean status"), "{msg}"),
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn pr_checks_merges_commit_statuses_and_check_runs_with_dedup() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks/pulls/618") => (
            200,
            "OK",
            json!({
                "number": 618,
                "state": "open",
                "title": "feat(gitk): wire gitk",
                "user": {"login": "myso-kr"},
                "head": {"ref": "agy/feat/gitk-dispatch", "sha": "abc1234", "repo": {"full_name": "modootoday/arks", "name": "arks", "owner": {"login": "modootoday"}}},
                "base": {"ref": "main", "sha": "def5678", "repo": {"full_name": "modootoday/arks"}},
                "labels": [],
                "assignees": [],
                "requested_reviewers": []
            }),
        ),
        ("GET", "/repos/modootoday/arks/commits/abc1234/status") => (
            200,
            "OK",
            json!({
                "state": "success",
                "statuses": [
                    {
                        "context": "arks / policy-gate",
                        "state": "success",
                        "description": "passed",
                        "target_url": "https://app.arks.build/",
                        "created_at": "2026-12-03T05:40:00Z",
                        "updated_at": "2026-12-03T05:40:05Z"
                    }
                ]
            }),
        ),
        ("GET", "/repos/modootoday/arks/commits/abc1234/check-runs?per_page=100") => (
            200,
            "OK",
            json!({
                "total_count": 4,
                "check_runs": [
                    {
                        "id": 100,
                        "name": "Port policy",
                        "status": "completed",
                        "conclusion": "cancelled",
                        "started_at": "2026-12-03T05:40:00Z",
                        "completed_at": "2026-12-03T05:40:02Z",
                        "html_url": "https://github.com/modootoday/arks/runs/100",
                        "output": {"title": "superseded"}
                    },
                    {
                        "id": 200,
                        "name": "Port policy",
                        "status": "completed",
                        "conclusion": "success",
                        "started_at": "2026-12-03T05:40:10Z",
                        "completed_at": "2026-12-03T05:40:20Z",
                        "html_url": "https://github.com/modootoday/arks/runs/200",
                        "output": {"title": "ok"}
                    },
                    {
                        "id": 201,
                        "name": "lint",
                        "status": "completed",
                        "conclusion": "skipped",
                        "started_at": "2026-12-03T05:40:10Z",
                        "completed_at": "2026-12-03T05:40:11Z",
                        "html_url": "https://github.com/modootoday/arks/runs/201",
                        "output": {"title": "skipped"}
                    },
                    {
                        "id": 202,
                        "name": "test (windows)",
                        "status": "in_progress",
                        "conclusion": null,
                        "started_at": "2026-12-03T05:40:10Z",
                        "html_url": "https://github.com/modootoday/arks/runs/202",
                        "output": {"title": ""}
                    }
                ]
            }),
        ),
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    let mut out = Vec::new();
    let args: Vec<String> = ["checks", "618"].iter().map(|s| s.to_string()).collect();
    // Pending check run should yield Exit(8) and print all deduplicated rows.
    let err = pr::run(&mock.ctx, &args, &mut out).unwrap_err();
    assert!(matches!(err, Fail::Exit(8)), "{err:?}");
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("arks / policy-gate\tpass\t5s\t"), "{text}");
    assert!(text.contains("Port policy\tpass\t10s\t"), "{text}");
    assert!(text.contains("lint\tskipping\t1s\t"), "{text}");
    assert!(text.contains("test (windows)\tpending\t0\t"), "{text}");
    assert!(!text.contains("superseded"), "{text}");

    let mut json_out = Vec::new();
    let jargs: Vec<String> = ["view", "618", "--json", "number,statusCheckRollup"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &jargs, &mut json_out).expect("pr view statusCheckRollup");
    let v: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    assert_eq!(v["number"], 618);
    let rollup = v["statusCheckRollup"].as_array().unwrap();
    assert_eq!(rollup.len(), 4, "{rollup:?}");
    assert_eq!(rollup[0]["__typename"], "StatusContext");
    assert_eq!(rollup[1]["__typename"], "CheckRun");
    assert_eq!(rollup[1]["name"], "Port policy");
    assert_eq!(rollup[1]["conclusion"], "SUCCESS");
}

#[test]
fn pr_checks_tolerates_404_check_runs_on_local_forge() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks/pulls/77") => (
            200,
            "OK",
            json!({
                "number": 77,
                "state": "open",
                "head": {"ref": "feat", "sha": "deadbeef"},
                "base": {"ref": "main"}
            }),
        ),
        ("GET", "/repos/modootoday/arks/commits/deadbeef/status") => (
            200,
            "OK",
            json!({
                "statuses": [{
                    "context": "local-ci",
                    "state": "success",
                    "description": "ok",
                    "target_url": "http://127.0.0.1/job/1",
                    "created_at": "2026-12-03T00:00:00Z",
                    "updated_at": "2026-12-03T00:00:04Z"
                }]
            }),
        ),
        ("GET", "/repos/modootoday/arks/commits/deadbeef/check-runs?per_page=100") => {
            (404, "Not Found", json!({"message": "not implemented"}))
        }
        _ => (404, "Not Found", json!({"message": "unexpected"})),
    });

    let mut out = Vec::new();
    let args: Vec<String> = ["checks", "77"].iter().map(|s| s.to_string()).collect();
    pr::run(&mock.ctx, &args, &mut out).expect("checks succeeds when check-runs 404s");
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("local-ci\tpass\t4s\t"), "{text}");
}

#[test]
fn pr_edit_routes_labels_and_assignees_to_issues_on_404_fallback() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks/pulls/591") => (
            200,
            "OK",
            json!({
                "number": 591,
                "state": "open",
                "head": {"ref": "feat"},
                "base": {"ref": "main"}
            }),
        ),
        ("DELETE", "/repos/modootoday/arks/pulls/591/labels/old")
        | ("POST", "/repos/modootoday/arks/pulls/591/labels")
        | ("POST", "/repos/modootoday/arks/pulls/591/assignees") => {
            (404, "Not Found", json!({"message": "Not Found"}))
        }
        ("DELETE", "/repos/modootoday/arks/issues/591/labels/old")
        | ("POST", "/repos/modootoday/arks/issues/591/labels")
        | ("POST", "/repos/modootoday/arks/issues/591/assignees")
        | ("POST", "/repos/modootoday/arks/pulls/591/requested_reviewers") => {
            (200, "OK", json!({"ok": true}))
        }
        _ => (404, "Not Found", json!({"message": "unexpected"})),
    });

    let mut out = Vec::new();
    let args: Vec<String> = [
        "edit",
        "591",
        "--add-label",
        "port/none",
        "--remove-label",
        "old",
        "--add-assignee",
        "myso-kr",
        "--add-reviewer",
        "octocat",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    pr::run(&mock.ctx, &args, &mut out).expect("pr edit issue fallback succeeds");
    let log = mock.seen.lock().unwrap();
    assert!(
        log.iter()
            .any(|(m, p, _)| m == "POST" && p == "/repos/modootoday/arks/issues/591/labels")
    );
    assert!(
        log.iter()
            .any(|(m, p, _)| m == "DELETE" && p == "/repos/modootoday/arks/issues/591/labels/old")
    );
    assert!(
        log.iter()
            .any(|(m, p, _)| m == "POST" && p == "/repos/modootoday/arks/issues/591/assignees")
    );
    assert!(log.iter().any(
        |(m, p, _)| m == "POST" && p == "/repos/modootoday/arks/pulls/591/requested_reviewers"
    ));
}

#[test]
fn pr_comment_and_close_comment_fall_back_to_issues_endpoint() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/user") => (200, "OK", json!({"login": "myso-kr"})),
        ("GET", "/repos/modootoday/arks/pulls/591") => (
            200,
            "OK",
            json!({
                "number": 591,
                "state": "open",
                "title": "t",
                "head": {"ref": "feat"},
                "base": {"ref": "main"}
            }),
        ),
        ("POST", "/repos/modootoday/arks/pulls/591/comments") => (
            422,
            "Unprocessable Entity",
            json!({"message": "Invalid commit_id or path"}),
        ),
        ("POST", "/repos/modootoday/arks/issues/591/comments") => (
            201,
            "Created",
            json!({"html_url": "https://github.com/modootoday/arks/pull/591#issuecomment-1"}),
        ),
        ("PATCH", "/repos/modootoday/arks/pulls/591") => (200, "OK", json!({"state": "closed"})),
        _ => (404, "Not Found", json!({"message": "unexpected"})),
    });

    let mut out1 = Vec::new();
    let comment_args: Vec<String> = ["comment", "591", "-b", "hello pr"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &comment_args, &mut out1).expect("pr comment falls back to issues");
    assert!(
        String::from_utf8_lossy(&out1).contains("issuecomment-1"),
        "{out1:?}"
    );

    let mut out2 = Vec::new();
    let close_args: Vec<String> = ["close", "591", "-c", "closing note"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &close_args, &mut out2).expect("pr close -c falls back to issues");
}

#[test]
fn pr_create_applies_comma_labels_assignees_and_reviewers_when_omitted_by_pulls() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("POST", "/repos/modootoday/arks/pulls") => (
            201,
            "Created",
            json!({
                "number": 630,
                "html_url": "https://github.com/modootoday/arks/pull/630",
                "labels": [],
                "assignees": [],
                "requested_reviewers": []
            }),
        ),
        ("POST", "/repos/modootoday/arks/issues/630/labels") => (
            200,
            "OK",
            json!([{"name": "port/all-active"}, {"name": "bug"}]),
        ),
        ("POST", "/repos/modootoday/arks/issues/630/assignees") => {
            (201, "Created", json!({"assignees": [{"login": "myso-kr"}]}))
        }
        ("POST", "/repos/modootoday/arks/pulls/630/requested_reviewers") => (
            201,
            "Created",
            json!({"requested_reviewers": [{"login": "octocat"}]}),
        ),
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    let mut out = Vec::new();
    let args: Vec<String> = [
        "create",
        "-B",
        "v2.0",
        "-H",
        "agy/fix/labels",
        "-t",
        "fix(hub): comma labels and follow-ups",
        "-b",
        "body",
        "--label",
        "port/all-active, bug, PORT/ALL-ACTIVE",
        "--assignee",
        "myso-kr",
        "--reviewer",
        "octocat",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    pr::run(&mock.ctx, &args, &mut out).expect("pr create succeeds");
    assert_eq!(
        String::from_utf8(out).unwrap().trim(),
        "https://github.com/modootoday/arks/pull/630"
    );

    let log = mock.seen.lock().unwrap();
    assert_eq!(log.len(), 4, "{log:?}");
    assert_eq!(log[0].1, "/repos/modootoday/arks/pulls");
    assert_eq!(log[1].1, "/repos/modootoday/arks/issues/630/labels");
    assert_eq!(log[1].2, json!({"labels": ["port/all-active", "bug"]}));
    assert_eq!(log[2].1, "/repos/modootoday/arks/issues/630/assignees");
    assert_eq!(log[2].2, json!({"assignees": ["myso-kr"]}));
    assert_eq!(
        log[3].1,
        "/repos/modootoday/arks/pulls/630/requested_reviewers"
    );
    assert_eq!(log[3].2, json!({"reviewers": ["octocat"]}));
}

#[test]
fn pr_checks_paginates_past_100_runs_and_encodes_branch_refs() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks/pulls/700") => (
            200,
            "OK",
            json!({
                "number": 700,
                "state": "open",
                "title": "paginated checks",
                "html_url": "https://github.com/modootoday/arks/pull/700",
                "base": { "ref": "release/v1.0" },
                "head": {
                    "ref": "feat/issue#42%test",
                    "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "repo": { "full_name": "modootoday/arks" }
                }
            }),
        ),
        (
            "GET",
            "/repos/modootoday/arks/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/status",
        ) => (200, "OK", json!({ "statuses": [] })),
        (
            "GET",
            "/repos/modootoday/arks/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/check-runs?per_page=100",
        ) => {
            let mut runs = Vec::with_capacity(100);
            runs.push(json!({
                "id": 10,
                "name": "lint",
                "status": "completed",
                "conclusion": "failure",
                "started_at": "2026-12-03T00:00:00Z",
                "completed_at": "2026-12-03T00:00:10Z",
                "details_url": "https://github.com/modootoday/arks/runs/10"
            }));
            for i in 1..100 {
                runs.push(json!({
                    "id": 10 + i,
                    "name": format!("job-{i}"),
                    "status": "completed",
                    "conclusion": "success",
                    "started_at": "2026-12-03T00:00:00Z",
                    "completed_at": "2026-12-03T00:00:05Z",
                    "details_url": format!("https://github.com/modootoday/arks/runs/{}", 10 + i)
                }));
            }
            (200, "OK", json!({ "total_count": 101, "check_runs": runs }))
        }
        (
            "GET",
            "/repos/modootoday/arks/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/check-runs?per_page=100&page=2",
        ) => (
            200,
            "OK",
            json!({
                "total_count": 101,
                "check_runs": [{
                    "id": 200,
                    "name": "lint",
                    "status": "completed",
                    "conclusion": "success",
                    "started_at": "2026-12-03T00:01:00Z",
                    "completed_at": "2026-12-03T00:01:12Z",
                    "details_url": "https://github.com/modootoday/arks/runs/200"
                }]
            }),
        ),
        ("GET", "/repos/modootoday/arks/rules/branches/release%2Fv1.0") => (
            200,
            "OK",
            json!([{
                "type": "required_status_checks",
                "parameters": {
                    "required_status_checks": [{ "context": "lint" }]
                }
            }]),
        ),
        ("PATCH", "/repos/modootoday/arks/pulls/700") => (200, "OK", json!({ "state": "closed" })),
        ("DELETE", "/repos/modootoday/arks/git/refs/heads/feat/issue%2342%25test") => {
            (204, "No Content", json!(null))
        }
        _ => (
            404,
            "Not Found",
            json!({ "message": format!("unexpected {method} {path}") }),
        ),
    });

    // Page 2 passing re-run of `lint` (id 200) must override page 1 failure (id 10),
    // and `--required` must percent-encode `release/v1.0`.
    let mut out = Vec::new();
    let args: Vec<String> = ["checks", "700", "--required"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &args, &mut out).expect("paginated required checks should pass");
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("lint\tpass\t12s"), "{text}");

    // Closing with `--delete-branch` must percent-encode `#` and `%` in branch segments.
    let mut close_out = Vec::new();
    let close_args: Vec<String> = ["close", "700", "--delete-branch"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    pr::run(&mock.ctx, &close_args, &mut close_out).expect("close --delete-branch succeeds");
    let log = mock.seen.lock().unwrap();
    assert!(
        log.iter().any(|(m, p, _)| {
            m == "DELETE" && p == "/repos/modootoday/arks/git/refs/heads/feat/issue%2342%25test"
        }),
        "expected encoded branch delete in {log:?}"
    );
}

#[test]
fn repo_and_release_view_help_bare_json_and_host_override() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks") => (
            200,
            "OK",
            json!({
                "name": "arks",
                "full_name": "modootoday/arks",
                "private": false,
                "visibility": "public",
                "archived": false,
                "fork": false,
                "default_branch": "main",
                "description": "Git-compatible CLI"
            }),
        ),
        ("GET", "/repos/modootoday/arks/releases/tags/v1.3.12") => (
            200,
            "OK",
            json!({
                "id": 12,
                "node_id": "RE_12",
                "tag_name": "v1.3.12",
                "name": "arks v1.3.12",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-12-03T11:18:17Z",
                "created_at": "2026-12-03T10:57:41Z",
                "target_commitish": "main",
                "author": {"login": "github-actions[bot]"},
                "assets": []
            }),
        ),
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    // 1. Subcommand --help advertises --json, --jq, --template, and JSON fields.
    let mut repo_help = Vec::new();
    repo::run(&mock.ctx, &["view".into(), "--help".into()], &mut repo_help)
        .expect("repo view --help");
    let repo_help = String::from_utf8(repo_help).unwrap();
    assert!(
        repo_help.contains("--json") && repo_help.contains("isPrivate"),
        "{repo_help}"
    );

    let mut rel_help = Vec::new();
    release::run(&mock.ctx, &["view".into(), "--help".into()], &mut rel_help)
        .expect("release view --help");
    let rel_help = String::from_utf8(rel_help).unwrap();
    assert!(
        rel_help.contains("--json") && rel_help.contains("isDraft"),
        "{rel_help}"
    );

    // 2. Bare `--json` lists available fields (gh parity) instead of failing in Args::parse.
    let mut sink = Vec::new();
    let err = repo::run(
        &mock.ctx,
        &["view".into(), "modootoday/arks".into(), "--json".into()],
        &mut sink,
    )
    .unwrap_err();
    match err {
        Fail::Usage(m) => {
            assert!(
                m.contains("Specify one or more comma-separated fields")
                    && m.contains("isPrivate")
                    && m.contains("visibility"),
                "{m}"
            );
        }
        other => panic!("expected Usage with field list, got {other:?}"),
    }

    let err2 = release::run(
        &mock.ctx,
        &["view".into(), "v1.3.12".into(), "--json".into()],
        &mut sink,
    )
    .unwrap_err();
    match err2 {
        Fail::Usage(m) => {
            assert!(
                m.contains("Specify one or more comma-separated fields")
                    && m.contains("isDraft")
                    && m.contains("isPrerelease"),
                "{m}"
            );
        }
        other => panic!("expected Usage with field list, got {other:?}"),
    }

    // 3. Explicit HOST/OWNER/REPO overrides an unreachable default ctx.base.
    let bad_default_ctx = super::Ctx {
        base: "http://127.0.0.1:1".into(),
        token: mock.ctx.token.clone(),
        default_repo: None,
    };
    let explicit_repo_url = format!("{}/modootoday/arks", mock.ctx.base);
    let mut repo_out = Vec::new();
    repo::run(
        &bad_default_ctx,
        &[
            "view".into(),
            explicit_repo_url.clone(),
            "--json".into(),
            "isPrivate,visibility,nameWithOwner".into(),
        ],
        &mut repo_out,
    )
    .expect("repo view with explicit host URL overrides default base");
    let rv: serde_json::Value = serde_json::from_slice(&repo_out).unwrap();
    assert_eq!(rv["isPrivate"], false);
    assert_eq!(rv["visibility"], "PUBLIC");
    assert_eq!(rv["nameWithOwner"], "modootoday/arks");

    let mut rel_out = Vec::new();
    release::run(
        &bad_default_ctx,
        &[
            "view".into(),
            "v1.3.12".into(),
            "-R".into(),
            explicit_repo_url,
            "--json".into(),
            "tagName,isDraft,isPrerelease".into(),
        ],
        &mut rel_out,
    )
    .expect("release view with -R host URL overrides default base");
    let lv: serde_json::Value = serde_json::from_slice(&rel_out).unwrap();
    assert_eq!(lv["tagName"], "v1.3.12");
    assert_eq!(lv["isDraft"], false);
    assert_eq!(lv["isPrerelease"], false);
}

#[test]
fn issue_list_excludes_prs_url_fallback_and_release_list_is_latest() {
    let mock = spawn_mock_github(move |method, path, _body| match (method, path) {
        ("GET", "/repos/modootoday/arks/issues?state=closed") => (
            200,
            "OK",
            json!([
                {
                    "number": 669,
                    "state": "closed",
                    "title": "PR masquerading in /issues",
                    "html_url": "https://github.com/modootoday/arks/pull/669",
                    "pull_request": {"url": "https://api.github.com/repos/modootoday/arks/pulls/669"},
                    "user": {"login": "myso-kr"}
                },
                {
                    "number": 650,
                    "state": "closed",
                    "title": "Real issue",
                    "repository_url": "https://api.github.com/repos/modootoday/arks",
                    "user": {"login": "myso-kr"}
                }
            ]),
        ),
        ("GET", "/repos/modootoday/arks/issues/650") => (
            200,
            "OK",
            json!({
                "number": 650,
                "state": "closed",
                "title": "Real issue",
                "html_url": "https://github.com/modootoday/arks/issues/650",
                "user": {"login": "myso-kr"}
            }),
        ),
        ("GET", "/repos/modootoday/arks/releases") => (
            200,
            "OK",
            json!([
                {"id": 1, "tag_name": "v1.3.13-draft", "name": "draft", "draft": true, "prerelease": false},
                {"id": 2, "tag_name": "v1.3.12", "name": "v1.3.12", "draft": false, "prerelease": false},
                {"id": 3, "tag_name": "v1.3.11", "name": "v1.3.11", "draft": false, "prerelease": false}
            ]),
        ),
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });

    // 1. issue list excludes PR entries and falls back to repository_url for URL.
    let mut list_out = Vec::new();
    issue::run(
        &mock.ctx,
        &[
            "list".into(),
            "--state".into(),
            "closed".into(),
            "--json".into(),
            "number,url".into(),
        ],
        &mut list_out,
    )
    .expect("issue list");
    let items: serde_json::Value = serde_json::from_slice(&list_out).unwrap();
    let arr = items.as_array().unwrap();
    assert_eq!(arr.len(), 1, "PR must be filtered out: {items}");
    assert_eq!(arr[0]["number"], 650);
    assert!(
        arr[0]["url"]
            .as_str()
            .unwrap()
            .ends_with("/modootoday/arks/issues/650"),
        "{items}"
    );

    // 2. issue view prefers html_url instead of producing `///issues/650`.
    let mut view_out = Vec::new();
    issue::run(
        &mock.ctx,
        &[
            "view".into(),
            "650".into(),
            "--json".into(),
            "number,url".into(),
        ],
        &mut view_out,
    )
    .expect("issue view");
    let iv: serde_json::Value = serde_json::from_slice(&view_out).unwrap();
    assert_eq!(iv["url"], "https://github.com/modootoday/arks/issues/650");

    // 3. release list computes boolean isLatest (first non-draft, non-prerelease).
    let mut rel_out = Vec::new();
    release::run(
        &mock.ctx,
        &[
            "list".into(),
            "--json".into(),
            "tagName,isDraft,isLatest".into(),
        ],
        &mut rel_out,
    )
    .expect("release list");
    let rels: serde_json::Value = serde_json::from_slice(&rel_out).unwrap();
    let rarr = rels.as_array().unwrap();
    assert_eq!(rarr[0]["tagName"], "v1.3.13-draft");
    assert_eq!(rarr[0]["isLatest"], false);
    assert_eq!(rarr[1]["tagName"], "v1.3.12");
    assert_eq!(rarr[1]["isLatest"], true);
    assert_eq!(rarr[2]["tagName"], "v1.3.11");
    assert_eq!(rarr[2]["isLatest"], false);
}

#[test]
fn leaf_help_pr_merge_and_repo_create_edit_advertise_flags_and_preserve_homepage_h() {
    let mock =
        spawn_mock_github(|_, _, _| (404, "Not Found", json!({"message": "unexpected route"})));

    let mut pr_merge_help = Vec::new();
    pr::run(
        &mock.ctx,
        &["merge".into(), "--help".into()],
        &mut pr_merge_help,
    )
    .expect("pr merge --help");
    let pr_merge_help = String::from_utf8(pr_merge_help).unwrap();
    for flag in [
        "--auto",
        "--merge",
        "--squash",
        "--rebase",
        "--delete-branch",
    ] {
        assert!(
            pr_merge_help.contains(flag),
            "missing {flag}: {pr_merge_help}"
        );
    }

    let mut pr_merge_short_help = Vec::new();
    pr::run(
        &mock.ctx,
        &["merge".into(), "-h".into()],
        &mut pr_merge_short_help,
    )
    .expect("pr merge -h");
    assert_eq!(
        String::from_utf8(pr_merge_short_help).unwrap(),
        pr_merge_help
    );

    let mut create_help = Vec::new();
    repo::run(
        &mock.ctx,
        &["create".into(), "--help".into()],
        &mut create_help,
    )
    .expect("repo create --help");
    let create_help = String::from_utf8(create_help).unwrap();
    for flag in [
        "--private",
        "--public",
        "--internal",
        "--description",
        "--homepage",
    ] {
        assert!(create_help.contains(flag), "missing {flag}: {create_help}");
    }

    let mut edit_help = Vec::new();
    repo::run(&mock.ctx, &["edit".into(), "--help".into()], &mut edit_help)
        .expect("repo edit --help");
    let edit_help = String::from_utf8(edit_help).unwrap();
    for flag in [
        "--enable-auto-merge",
        "--visibility",
        "--delete-branch-on-merge",
        "--homepage",
    ] {
        assert!(edit_help.contains(flag), "missing {flag}: {edit_help}");
    }

    // `-h` on `repo create` / `repo edit` means `--homepage`, not `--help`.
    let mut sink = Vec::new();
    let create_err = repo::run(
        &mock.ctx,
        &[
            "create".into(),
            "demo".into(),
            "-h".into(),
            "https://example.com".into(),
        ],
        &mut sink,
    )
    .unwrap_err();
    match create_err {
        Fail::Usage(msg) => assert!(
            msg.contains("--private"),
            "expected visibility usage instead of help: {msg}"
        ),
        other => panic!("expected Usage from missing visibility, got {other:?}"),
    }

    let edit_mock = spawn_mock_github(|method, path, _body| match (method, path) {
        ("PATCH", "/repos/modootoday/arks") => (200, "OK", json!({"full_name": "modootoday/arks"})),
        _ => (404, "Not Found", json!({"message": "unexpected route"})),
    });
    let mut edit_out = Vec::new();
    repo::run(
        &edit_mock.ctx,
        &["edit".into(), "-h".into(), "https://example.com".into()],
        &mut edit_out,
    )
    .expect("repo edit -h sets homepage");
    let edit_out = String::from_utf8(edit_out).unwrap();
    assert!(
        edit_out.trim_end().ends_with("/modootoday/arks"),
        "{edit_out}"
    );
    let log = edit_mock.seen.lock().unwrap();
    assert!(
        log.iter().any(|(m, p, b)| {
            m == "PATCH" && p == "/repos/modootoday/arks" && b["homepage"] == "https://example.com"
        }),
        "expected PATCH with homepage in {log:?}"
    );
}
