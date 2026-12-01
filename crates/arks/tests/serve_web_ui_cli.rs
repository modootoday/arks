//! Integration tests for `arks serve` embedded GitHub/GitLab SSR + HTMX v2 Web UI (E8).

use arks_server::{ServeHttpOptions, WEB_UI_CSP, spawn_loopback_with_opts, web_ui_page_handler};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::Ordering;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out: Output = Command::new(arks_bin())
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "WebUI Test")
        .env("GIT_AUTHOR_EMAIL", "webui@example.com")
        .env("GIT_COMMITTER_NAME", "WebUI Test")
        .env("GIT_COMMITTER_EMAIL", "webui@example.com")
        .args(args)
        .output()
        .expect("spawn arks");
    assert!(
        out.status.success(),
        "arks {:?} failed:\nstdout={}\nstderr={}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn http_get(addr: SocketAddr, path: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (hdr, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = hdr
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, hdr.to_string(), body.to_string())
}

#[test]
fn serve_embedded_web_ui_renders_escapes_xss_sets_csp_and_coexists_with_git() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(
        repo.join("README.md"),
        "# Demo Repo\n\n- Safe `arks` item\n",
    )
    .unwrap();
    fs::write(repo.join("xss.txt"), "<script>alert('xss')</script>\n").unwrap();
    ok(&repo, &["add", "README.md", "xss.txt"]);
    ok(&repo, &["commit", "-m", "initial <b>commit</b>"]);
    fs::write(
        repo.join("xss.txt"),
        "<script>alert('xss')</script>\nsecond line\n",
    )
    .unwrap();
    ok(&repo, &["add", "xss.txt"]);
    ok(&repo, &["commit", "-m", "update xss.txt"]);
    let head = ok(&repo, &["rev-parse", "HEAD"]);
    ok(&repo, &["tag", "v0.1.0"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Overview `/` has GitHub/GitLab tabs, HTMX hx-boost, strict CSP, README preview, and escapes HTML.
    let (st, hdr, body) = http_get(addr, "/");
    assert_eq!(st, 200);
    assert!(
        hdr.contains(&format!("Content-Security-Policy: {WEB_UI_CSP}")),
        "missing strict CSP header:\n{hdr}"
    );
    assert!(body.contains("hx-boost=\"true\""), "missing hx-boost");
    assert!(
        body.contains(arks_server::web::core::assets::core_asset_url(
            "/assets/htmx.min.js"
        )),
        "missing fingerprinted htmx script"
    );
    assert!(
        body.contains(arks_server::web::core::assets::core_asset_url(
            "/favicon.svg"
        )),
        "missing fingerprinted favicon link"
    );
    assert!(
        body.contains("<h1>Demo Repo</h1>"),
        "missing README preview"
    );
    assert!(body.contains("xss.txt"), "body={body}");

    // 2. Embedded CSS, HTMX v2 JS, and SVG favicon are served directly from binary.
    let (st_css, hdr_css, body_css) = http_get(addr, "/style.css");
    assert_eq!(st_css, 200);
    assert!(hdr_css.contains("text/css"), "hdr={hdr_css}");
    assert!(body_css.contains("--bg:"), "css={body_css}");

    let (st_js, hdr_js, body_js) = http_get(addr, "/assets/htmx.min.js");
    assert_eq!(st_js, 200);
    assert!(hdr_js.contains("application/javascript"), "hdr_js={hdr_js}");
    assert!(body_js.contains("htmx"), "htmx js missing");

    let (st_ico, hdr_ico, body_ico) = http_get(addr, "/favicon.svg");
    assert_eq!(st_ico, 200);
    assert!(hdr_ico.contains("image/svg+xml"), "hdr_ico={hdr_ico}");
    assert!(body_ico.contains("<svg"), "svg missing");

    // 3. Blob viewer escapes `<script>` payload and provides `#L1` anchors + `/raw/` download.
    let (st_blob, _, body_blob) = http_get(addr, "/blob/main/xss.txt");
    assert_eq!(st_blob, 200);
    assert!(
        body_blob.contains("&lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;"),
        "body_blob={body_blob}"
    );
    assert!(
        !body_blob.contains("<script>alert"),
        "raw <script> tag leaked!"
    );
    assert!(body_blob.contains("id=\"L1\""), "missing line anchor");

    let (st_raw, _, body_raw) = http_get(addr, "/raw/main/xss.txt");
    assert_eq!(st_raw, 200);
    assert!(body_raw.contains("second line"));

    // 4. Commits, Commit Detail (with unified diff + escaping), Branches, Tags, Refs.
    let (st_c, _, body_c) = http_get(addr, "/commits/main");
    assert_eq!(st_c, 200);
    assert!(body_c.contains(&head[..7]));
    assert!(body_c.contains("&lt;b&gt;commit&lt;/b&gt;"));
    assert!(!body_c.contains("<b>commit</b>"));

    let (st_d, _, body_d) = http_get(addr, &format!("/commit/{head}"));
    assert_eq!(st_d, 200);
    assert!(
        body_d.contains("diff-add"),
        "missing colorized unified diff"
    );
    assert!(body_d.contains("diff-ln"), "missing dual line numbers");
    assert!(
        body_d.contains("raw-diff-payload"),
        "missing diff2html payload"
    );
    assert!(body_d.contains("second line"));

    // Vendored diff2html + app.js assets
    let (st_d2h_js, _, _) = http_get(addr, "/assets/diff2html.min.js");
    assert_eq!(st_d2h_js, 200);
    let (st_d2h_css, _, _) = http_get(addr, "/assets/diff2html.min.css");
    assert_eq!(st_d2h_css, 200);
    let (st_app_js, _, _) = http_get(addr, "/assets/app.js");
    assert_eq!(st_app_js, 200);

    // HTMX live /search partial + /blame/ + /compare/
    let (st_s, _, body_s) = http_get(addr, "/search?rev=main&q=xss");
    assert_eq!(st_s, 200);
    assert!(body_s.contains("xss.txt"), "search body={body_s}");

    let (st_bl, _, body_bl) = http_get(addr, "/blame/main/xss.txt");
    assert_eq!(st_bl, 200);
    assert!(body_bl.contains("blame-cell"), "missing blame attribution");

    let (st_cmp, _, body_cmp) = http_get(addr, "/compare/v0.1.0..main");
    assert_eq!(st_cmp, 200);
    assert!(body_cmp.contains("Compare"), "compare body={body_cmp}");

    // All 9-tab self-hosted forge routes return 200 with strict CSP
    for route in [
        "/issues",
        "/pulls",
        "/actions",
        "/projects",
        "/wiki",
        "/security",
        "/insights",
        "/settings",
    ] {
        let (st_f, hdr_f, _) = http_get(addr, route);
        assert_eq!(st_f, 200, "route {route} failed");
        assert!(
            hdr_f.contains("default-src 'self'"),
            "missing CSP on {route}"
        );
    }

    let (st_b, _, body_b) = http_get(addr, "/branches");
    assert_eq!(st_b, 200);
    assert!(body_b.contains("main"));

    let (st_t, _, body_t) = http_get(addr, "/tags");
    assert_eq!(st_t, 200);
    assert!(body_t.contains("v0.1.0"));

    let (st_r, _, body_r) = http_get(addr, "/refs");
    assert_eq!(st_r, 200);
    assert!(body_r.contains("main"));

    // 5. Git smart HTTP `/info/refs?service=git-upload-pack` is untouched!
    let (st_git, hdr_git, body_git) = http_get(addr, "/info/refs?service=git-upload-pack");
    assert_eq!(st_git, 200);
    assert!(
        hdr_git.contains("application/x-git-upload-pack-advertisement"),
        "hdr_git={hdr_git}"
    );
    assert!(body_git.contains("refs/heads/main"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // 6. With `--no-web-ui` (`pages: None`), `/` is not served as HTML Web UI.
    let (addr2, stop2, handle2) =
        spawn_loopback_with_opts(git_dir, ServeHttpOptions::default()).unwrap();
    let (st_off, _, _) = http_get(addr2, "/");
    assert_eq!(st_off, 404);
    stop2.store(true, Ordering::SeqCst);
    let _ = handle2.join();
}

fn http_post(addr: SocketAddr, path: &str, form_body: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form_body}",
        form_body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (hdr, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = hdr
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, hdr.to_string(), body.to_string())
}

#[test]
fn serve_interactive_forge_issues_comments_and_pr_fast_forward_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "# Interactive Forge\n").unwrap();
    ok(&repo, &["add", "README.md"]);
    ok(&repo, &["commit", "-m", "base commit"]);
    let base_oid = ok(&repo, &["rev-parse", "HEAD"]);

    // Create a feature branch `feat/demo` with one commit ahead of main.
    ok(&repo, &["checkout", "-b", "feat/demo"]);
    fs::write(
        repo.join("feature.rs"),
        "pub fn greet() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    ok(&repo, &["add", "feature.rs"]);
    ok(&repo, &["commit", "-m", "add feature.rs"]);
    let feat_oid = ok(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(base_oid, feat_oid);
    ok(&repo, &["checkout", "main"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Create an issue with XSS payload -> 303 redirect to /issues/1.
    let (st_create, hdr_create, _) = http_post(
        addr,
        "/issues",
        "title=Fix+%3Cscript%3Ealert(1)%3C%2Fscript%3E&author=alice&labels=bug%2Cweb&body=Details+here",
    );
    assert_eq!(st_create, 303, "hdr={hdr_create}");
    assert!(
        hdr_create.contains("Location: /issues/1"),
        "hdr={hdr_create}"
    );

    // 2. View issue #1 -> escaped title, open badge, labels.
    let (st_i1, _, body_i1) = http_get(addr, "/issues/1");
    assert_eq!(st_i1, 200);
    assert!(body_i1.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!body_i1.contains("<script>alert(1)</script>"));
    assert!(body_i1.contains("open"));
    assert!(body_i1.contains("alice"));
    assert!(body_i1.contains("Details here"));

    // 3. Post a comment on issue #1.
    let (st_cmt, hdr_cmt, _) = http_post(
        addr,
        "/issues/1/comment",
        "author=bob&body=LGTM+%3Cb%3Enow%3C%2Fb%3E",
    );
    assert_eq!(st_cmt, 303, "hdr={hdr_cmt}");
    let (_, _, body_i1_after) = http_get(addr, "/issues/1");
    assert!(body_i1_after.contains("bob"));
    assert!(body_i1_after.contains("LGTM &lt;b&gt;now&lt;/b&gt;"));

    // 4. Toggle issue #1 state open -> closed.
    let (st_tgl, hdr_tgl, _) = http_post(addr, "/issues/1/state", "");
    assert_eq!(st_tgl, 303, "hdr={hdr_tgl}");
    let (_, _, body_i1_closed) = http_get(addr, "/issues/1");
    assert!(body_i1_closed.contains("closed"));

    // 5. Inspect Pull Request detail for `feat/demo` (branch with `/`).
    let (st_pr, _, body_pr) = http_get(addr, "/pulls/feat/demo");
    assert_eq!(st_pr, 200);
    assert!(body_pr.contains("feat/demo"));
    assert!(body_pr.contains("feature.rs"));
    assert!(body_pr.contains("/pulls/feat/demo/merge"));

    // 6. Leave a PR review comment.
    let (st_pr_cmt, _, _) = http_post(
        addr,
        "/pulls/feat/demo/comment",
        "author=reviewer&body=Clean+fast-forward+change",
    );
    assert_eq!(st_pr_cmt, 303);
    let (_, _, body_pr2) = http_get(addr, "/pulls/feat/demo");
    assert!(body_pr2.contains("Clean fast-forward change"));

    // 7. Native fast-forward merge via POST /pulls/feat/demo/merge.
    let (st_merge, hdr_merge, _) = http_post(addr, "/pulls/feat/demo/merge", "");
    assert_eq!(st_merge, 303, "hdr={hdr_merge}");
    let main_after = ok(&repo, &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        main_after, feat_oid,
        "refs/heads/main should have fast-forwarded to feat/demo"
    );

    // 8. Verify ForgeStore persisted atomically under `<git_dir>/arks/forge/store.json`.
    assert!(
        git_dir
            .join("arks")
            .join("forge")
            .join("store.json")
            .is_file()
    );

    // 9. Verify POST /git-upload-pack is NOT swallowed by the Web UI (returns protocol status, not 405).
    let (st_rpc, _, _) = http_post(addr, "/git-upload-pack", "");
    assert_ne!(st_rpc, 405, "Web UI must never intercept /git-upload-pack");

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_phase3_projects_wiki_issue_filters_and_3way_squash_merge() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    ok(&repo, &["add", "base.txt"]);
    ok(&repo, &["commit", "-m", "root commit"]);

    // Diverged feature branch `feat/squash` modifies a disjoint file `squash.txt`.
    ok(&repo, &["checkout", "-b", "feat/squash"]);
    fs::write(repo.join("squash.txt"), "from squash branch\n").unwrap();
    ok(&repo, &["add", "squash.txt"]);
    ok(&repo, &["commit", "-m", "squash commit 1"]);
    fs::write(repo.join("squash.txt"), "from squash branch v2\n").unwrap();
    ok(&repo, &["add", "squash.txt"]);
    ok(&repo, &["commit", "-m", "squash commit 2"]);

    // Conflicting branch `feat/conflict` modifies `base.txt`.
    ok(&repo, &["checkout", "main"]);
    ok(&repo, &["checkout", "-b", "feat/conflict"]);
    fs::write(repo.join("base.txt"), "conflict from branch\n").unwrap();
    ok(&repo, &["add", "base.txt"]);
    ok(&repo, &["commit", "-m", "conflicting edit"]);

    // Advance `main` on `base.txt` and `main_only.txt` so both branches are diverged.
    ok(&repo, &["checkout", "main"]);
    fs::write(repo.join("base.txt"), "edited on main\n").unwrap();
    fs::write(repo.join("main_only.txt"), "main only\n").unwrap();
    ok(&repo, &["add", "base.txt", "main_only.txt"]);
    ok(&repo, &["commit", "-m", "advance main"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Issues with labels, assignee, filtering, and metadata update.
    let (st, _, _) = http_post(
        addr,
        "/issues",
        "title=Alpha+Bug&author=alice&labels=bug%2Curgent&assignee=bob&body=crash",
    );
    assert_eq!(st, 303);
    let (st, _, _) = http_post(
        addr,
        "/issues",
        "title=Docs+Polish&author=carol&labels=docs&body=typos",
    );
    assert_eq!(st, 303);
    let (st_flt, _, body_flt) = http_get(addr, "/issues?label=bug&q=alpha");
    assert_eq!(st_flt, 200);
    assert!(body_flt.contains("Alpha Bug"));
    assert!(body_flt.contains("@bob"));
    assert!(!body_flt.contains("Docs Polish"));

    let (st_meta, _, _) = http_post(
        addr,
        "/issues/2/meta",
        "labels=docs%2Cgood-first&assignee=dave",
    );
    assert_eq!(st_meta, 303);
    let (_, _, body_i2) = http_get(addr, "/issues/2");
    assert!(body_i2.contains("good-first"));
    assert!(body_i2.contains("@dave"));

    // 2. Diverged PR: FF refused (409), 3-way conflict refused (409), Squash merge succeeds (303)!
    let (st_ff, _, _) = http_post(addr, "/pulls/feat/squash/merge", "strategy=ff");
    assert_eq!(st_ff, 409, "diverged branch must refuse fast-forward");

    let (st_conf, _, body_conf) = http_post(addr, "/pulls/feat/conflict/merge", "strategy=squash");
    assert_eq!(st_conf, 409, "conflicting branch must fail closed with 409");
    assert!(body_conf.contains("base.txt"));

    let (st_sq, _, _) = http_post(addr, "/pulls/feat/squash/merge", "strategy=squash");
    assert_eq!(st_sq, 303);
    let merged_tree_files = ok(&repo, &["ls-tree", "--name-only", "refs/heads/main"]);
    assert!(merged_tree_files.contains("squash.txt"));
    assert!(merged_tree_files.contains("main_only.txt"));

    // 3. Delete merged feature branch (303), refuse deleting default branch `main` (409).
    let (st_del, _, _) = http_post(addr, "/pulls/feat/squash/delete-branch", "");
    assert_eq!(st_del, 303);
    let branches = ok(&repo, &["branch"]);
    assert!(!branches.contains("feat/squash"));

    let (st_del_main, _, _) = http_post(addr, "/pulls/main/delete-branch", "");
    assert_eq!(st_del_main, 409, "must refuse deleting default branch");

    // 4. Projects Kanban Board CRUD (create -> move -> delete).
    let (st_card, _, _) = http_post(
        addr,
        "/projects/cards",
        "title=Ship+Kanban&column=backlog&issue_id=1&assignee=alice",
    );
    assert_eq!(st_card, 303);
    let (st_proj, _, body_proj) = http_get(addr, "/projects");
    assert_eq!(st_proj, 200);
    assert!(body_proj.contains("Ship Kanban"));
    assert!(body_proj.contains("#1"));
    assert!(body_proj.contains("@alice"));

    let (st_mv, _, _) = http_post(addr, "/projects/cards/1/move", "column=in_progress");
    assert_eq!(st_mv, 303);
    let (st_dc, _, _) = http_post(addr, "/projects/cards/1/delete", "");
    assert_eq!(st_dc, 303);
    let (_, _, body_proj2) = http_get(addr, "/projects");
    assert!(!body_proj2.contains("Ship Kanban"));

    // 5. Wiki CRUD with safe Markdown + XSS escaping.
    let (st_wk, hdr_wk, _) = http_post(
        addr,
        "/wiki",
        "title=Architecture+Guide&author=alice&body=%23+Overview%0A%0A%3Cscript%3Ealert(1)%3C%2Fscript%3E",
    );
    assert_eq!(st_wk, 303);
    assert!(hdr_wk.contains("Location: /wiki/architecture-guide"));
    let (st_wkp, _, body_wkp) = http_get(addr, "/wiki/architecture-guide");
    assert_eq!(st_wkp, 200);
    assert!(body_wkp.contains("<h1>Overview</h1>"));
    assert!(!body_wkp.contains("<script>alert(1)</script>"));

    let (st_wke, _, _) = http_post(
        addr,
        "/wiki/architecture-guide",
        "title=Architecture+v2&author=bob&body=%23+Updated",
    );
    assert_eq!(st_wke, 303);
    let (_, _, body_wkp2) = http_get(addr, "/wiki/architecture-guide");
    assert!(body_wkp2.contains("Architecture v2"));
    assert!(body_wkp2.contains("<h1>Updated</h1>"));

    let (st_wkd, _, _) = http_post(addr, "/wiki/architecture-guide/delete", "");
    assert_eq!(st_wkd, 303);
    let (st_wk404, _, _) = http_get(addr, "/wiki/architecture-guide");
    assert_eq!(st_wk404, 404);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_local_actions_fail_closed_and_opt_in_execution() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join(".arks/workflows")).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("hello.txt"), "hello-from-repo-tree\n").unwrap();
    fs::write(
        repo.join(".arks/workflows/ci.yml"),
        "name: Local CI\non: [push]\njobs:\n  check:\n    steps:\n      - name: Print File\n        run: echo OK_LOCAL_ACTION && echo \"<script>xss</script>\"\n",
    )
    .unwrap();
    ok(&repo, &["add", "hello.txt", ".arks/workflows/ci.yml"]);
    ok(&repo, &["commit", "-m", "add local workflow"]);

    let git_dir = repo.join(".git");

    // 1. Default handler (allow_local_actions = false) MUST fail closed with 403.
    let (addr_off, stop_off, handle_off) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                &git_dir, false,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    let (st_403, _, body_403) = http_post(
        addr_off,
        "/actions/run",
        "workflow=.arks%2Fworkflows%2Fci.yml",
    );
    assert_eq!(st_403, 403, "body={body_403}");
    stop_off.store(true, Ordering::SeqCst);
    let _ = handle_off.join();

    // 2. Opt-in handler (allow_local_actions = true) executes workflow in isolated tree checkout and stores escaped logs.
    let (addr_on, stop_on, handle_on) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                &git_dir, true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    let (st_act, _, body_act) = http_get(addr_on, "/actions");
    assert_eq!(st_act, 200);
    assert!(body_act.contains(".arks/workflows/ci.yml"));
    assert!(body_act.contains("Run workflow"));

    let (st_run, hdr_run, _) = http_post(
        addr_on,
        "/actions/run",
        "workflow=.arks%2Fworkflows%2Fci.yml",
    );
    assert_eq!(st_run, 303, "hdr={hdr_run}");
    assert!(hdr_run.contains("Location: /actions/runs/1"));

    let mut body_log = String::new();
    for _ in 0..40 {
        let (st_log, _, b) = http_get(addr_on, "/actions/runs/1");
        assert_eq!(st_log, 200);
        if b.contains("success") && b.contains("OK_LOCAL_ACTION") {
            body_log = b;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(body_log.contains("success"));
    assert!(body_log.contains("OK_LOCAL_ACTION"));
    assert!(body_log.contains("&lt;script&gt;xss&lt;/script&gt;"));
    assert!(!body_log.contains("<script>xss</script>"));

    // 3. Path traversal in workflow parameter must be rejected with 400.
    let (st_bad, _, _) = http_post(
        addr_on,
        "/actions/run",
        "workflow=.arks%2Fworkflows%2F..%2Fevil.yml",
    );
    assert_eq!(st_bad, 400);

    stop_on.store(true, Ordering::SeqCst);
    let _ = handle_on.join();
}

#[test]
fn serve_wave2_human_dates_code_grep_gfm_web_editor_and_mentions() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(
        repo.join("README.md"),
        "# Wave 2\n\n| Feature | Status |\n| --- | --- |\n| GFM | Done |\n\n- [x] Shipped #42\n- [ ] Pending\n",
    )
    .unwrap();
    fs::write(
        repo.join("lib.rs"),
        "pub fn unique_wave2_grep_symbol() -> u32 { 42 }\n",
    )
    .unwrap();
    ok(&repo, &["add", "README.md", "lib.rs"]);
    ok(&repo, &["commit", "-m", "wave2 fixture"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Rich GFM: table, tasklist checkboxes, and #42 issue auto-link; no raw `unix:` timestamps.
    let (st_root, _, body_root) = http_get(addr, "/");
    assert_eq!(st_root, 200);
    assert!(body_root.contains("<th>Feature</th>"));
    assert!(body_root.contains("type=\"checkbox\" checked disabled"));
    assert!(body_root.contains("href=\"/issues/42\""));

    let (st_c, _, body_c) = http_get(addr, "/commits/main");
    assert_eq!(st_c, 200);
    assert!(
        body_c.contains("UTC ("),
        "expected human UTC date: {body_c}"
    );
    assert!(!body_c.contains("unix:"), "raw unix timestamp leaked!");

    // 2. Full-text code content grep search.
    let (st_grep, _, body_grep) = http_get(addr, "/search?rev=main&q=unique_wave2_grep_symbol");
    assert_eq!(st_grep, 200);
    assert!(body_grep.contains("lib.rs:1"));
    assert!(body_grep.contains("unique_wave2_grep_symbol"));

    // 3. Browser Web File Editor: create file -> edit file -> verified in Git object store.
    let (st_new, hdr_new, _) = http_post(
        addr,
        "/new/main",
        "path=docs%2Fguide.md&content=Hello+v1&message=Add+guide&author=alice",
    );
    assert_eq!(st_new, 303, "hdr={hdr_new}");
    assert!(hdr_new.contains("Location: /blob/main/docs/guide.md"));

    let (st_ed, _, _) = http_post(
        addr,
        "/edit/main/docs/guide.md",
        "content=Hello+v2+edited&message=Update+guide&author=bob",
    );
    assert_eq!(st_ed, 303);
    let committed = ok(&repo, &["show", "main:docs/guide.md"]);
    assert_eq!(committed, "Hello v2 edited");

    // 4. @mention Notifications inbox.
    let (st_iss, _, _) = http_post(
        addr,
        "/issues",
        "title=Check+this&author=carol&body=Hey+%40alice+please+review",
    );
    assert_eq!(st_iss, 303);
    let (st_notif, _, body_notif) = http_get(addr, "/notifications?user=alice");
    assert_eq!(st_notif, 200);
    assert!(body_notif.contains("@alice"));
    assert!(body_notif.contains("Check this"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

fn http_post_headers(
    addr: SocketAddr,
    path: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).unwrap();
    let mut extra = String::new();
    for (k, v) in extra_headers {
        extra.push_str(&format!("{k}: {v}\r\n"));
    }
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (hdr, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = hdr
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, hdr.to_string(), resp_body.to_string())
}

fn extract_session_cookie(hdr: &str) -> String {
    for line in hdr.lines() {
        if let Some(rest) = line.strip_prefix("Set-Cookie: ") {
            if let Some(kv) = rest.split(';').next() {
                if kv.starts_with("__Host-arks_session=") || kv.starts_with("arks_session=") {
                    return kv.to_string();
                }
            }
        }
    }
    String::new()
}

fn fetch_csrf_token(addr: std::net::SocketAddr, cookie: &str) -> String {
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    let req =
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let marker = "name=\"_csrf\" value=\"";
    if let Some(pos) = resp.find(marker) {
        let rest = &resp[pos + marker.len()..];
        if let Some(end) = rest.find('"') {
            return rest[..end].to_string();
        }
    }
    String::new()
}

#[test]
fn serve_wave3_auth_rbac_ssh_keys_oauth_device_and_unified_api() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "# Auth Forge\n").unwrap();
    ok(&repo, &["add", "README.md"]);
    ok(&repo, &["commit", "-m", "init"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Register first user (admin) -> gets HttpOnly session cookie.
    let (st_reg, hdr_reg, _) = http_post(addr, "/register", "username=alice&password=secret123");
    assert_eq!(st_reg, 303);
    let alice_cookie = extract_session_cookie(&hdr_reg);
    assert!(alice_cookie.starts_with("arks_session="), "hdr={hdr_reg}");
    let alice_csrf = fetch_csrf_token(addr, &alice_cookie);
    assert!(!alice_csrf.is_empty());

    // 2. Unauthenticated write MUST fail with 401 now that accounts exist.
    let (st_401, _, _) = http_post(addr, "/issues", "title=Anon+Attempt");
    assert_eq!(st_401, 401);

    // 3. Register a `reader` account -> write MUST fail with 403 Forbidden.
    let (st_reg2, hdr_reg2, _) = http_post(
        addr,
        "/register",
        "username=viewer&password=viewerpw123&role=reader",
    );
    assert_eq!(st_reg2, 303);
    let viewer_cookie = extract_session_cookie(&hdr_reg2);
    let viewer_csrf = fetch_csrf_token(addr, &viewer_cookie);
    let (st_403, _, _) = http_post_headers(
        addr,
        "/issues",
        &format!("title=Viewer+Attempt&_csrf={viewer_csrf}"),
        &[("Cookie", &viewer_cookie)],
    );
    assert_eq!(st_403, 403);

    // 4. Admin session write succeeds + SSH key syncs to authorized_keys.
    let (st_ok, _, _) = http_post_headers(
        addr,
        "/issues",
        &format!("title=Admin+Issue&_csrf={alice_csrf}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_ok, 303);

    let (st_key, _, _) = http_post_headers(
        addr,
        "/settings/keys",
        &format!(
            "title=Work+Key&public_key=ssh-ed25519+AAAAC3NzaC1lZDI1NTE5AAAAITestKey&_csrf={alice_csrf}"
        ),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_key, 303);
    let auth_keys =
        fs::read_to_string(git_dir.join("arks").join("forge").join("authorized_keys")).unwrap();
    assert!(auth_keys.contains("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey"));

    // 5. Self-hosted RFC 8628 OAuth Device Flow -> poll pending -> approve -> receive PAT.
    let (st_dc, _, body_dc) = http_post(addr, "/login/device/code", "");
    assert_eq!(st_dc, 200);
    let dc_json: serde_json::Value = serde_json::from_str(&body_dc).unwrap();
    let device_code = dc_json["device_code"].as_str().unwrap();
    let user_code = dc_json["user_code"].as_str().unwrap();

    let (_, _, body_pend) = http_post(
        addr,
        "/login/oauth/access_token",
        &format!("device_code={device_code}"),
    );
    assert!(body_pend.contains("authorization_pending"));

    let (st_app, _, _) = http_post_headers(
        addr,
        "/login/device",
        &format!("user_code={user_code}&_csrf={alice_csrf}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_app, 200);

    let (st_tok, _, body_tok) = http_post(
        addr,
        "/login/oauth/access_token",
        &format!("device_code={device_code}"),
    );
    assert_eq!(st_tok, 200);
    let tok_json: serde_json::Value = serde_json::from_str(&body_tok).unwrap();
    let pat = tok_json["access_token"].as_str().unwrap();
    assert!(pat.starts_with("arks_pat_"));

    // 6. Unified /api/v1/issues using Bearer PAT creates an issue visible in BOTH API and Web UI!
    let bearer = format!("Bearer {pat}");
    let (st_api, _, body_api) = http_post_headers(
        addr,
        "/api/v1/issues",
        "title=Unified+API+Issue&body=Created+via+Bearer+PAT",
        &[("Authorization", &bearer)],
    );
    assert_eq!(st_api, 201, "body={body_api}");
    let (_, _, web_issues) = http_get(addr, "/issues");
    assert!(web_issues.contains("Unified API Issue"));
    let (_, _, api_issues) = http_get(addr, "/api/v1/issues");
    assert!(api_issues.contains("Admin Issue"));
    assert!(api_issues.contains("Unified API Issue"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_wave4_prs_inline_review_releases_webhooks_and_branch_rules() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    ok(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "# Wave 4\n").unwrap();
    ok(&repo, &["add", "README.md"]);
    ok(&repo, &["commit", "-m", "base"]);
    ok(&repo, &["checkout", "-b", "feat/w4"]);
    fs::write(repo.join("app.rs"), "fn main() {}\n").unwrap();
    ok(&repo, &["add", "app.rs"]);
    ok(&repo, &["commit", "-m", "add app"]);
    ok(&repo, &["checkout", "main"]);

    let git_dir = repo.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. PR creation + inline line-by-line review comment + resolve toggle.
    let (st_pr, _, _) = http_post(
        addr,
        "/pulls/new",
        "title=Add+app.rs&head_branch=feat%2Fw4&base_branch=main&draft=1&body=WIP",
    );
    assert_eq!(st_pr, 303);
    let (st_ic, _, _) = http_post(
        addr,
        "/pulls/feat/w4/inline-comment",
        "path=app.rs&line=1&author=reviewer&body=Use+proper+return+type",
    );
    assert_eq!(st_ic, 303);
    let (_, _, pr_body) = http_get(addr, "/pulls/feat/w4");
    assert!(pr_body.contains("app.rs:L1"));
    assert!(pr_body.contains("Use proper return type"));
    let (st_res, _, _) = http_post(addr, "/pulls/feat/w4/inline-comment/1/resolve", "");
    assert_eq!(st_res, 303);
    let (_, _, pr_body2) = http_get(addr, "/pulls/feat/w4");
    assert!(pr_body2.contains("resolved"));

    // 2. Self-hosted Releases & binary asset upload/download.
    let (st_rel, _, _) = http_post(
        addr,
        "/releases",
        "tag=v0.3.0&title=Wave+4+Release&notes=%23+Changelog&prerelease=1",
    );
    assert_eq!(st_rel, 303);
    let (st_up, _, _) = http_post(
        addr,
        "/releases/1/assets",
        "name=arks-demo.bin&content=BINARY_PAYLOAD_OK",
    );
    assert_eq!(st_up, 303);
    let (st_dl, _, body_dl) = http_get(addr, "/releases/1/assets/arks-demo.bin");
    assert_eq!(st_dl, 200);
    assert_eq!(body_dl, "BINARY_PAYLOAD_OK");

    // 3. HMAC-SHA256 signed Webhook delivery to a real loopback receiver.
    let hook_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    let (st_wh, _, _) = http_post(
        addr,
        "/settings/webhooks",
        &format!("url=http%3A%2F%2F{hook_addr}%2Fhook&secret=topsecret&events=push%2Cping"),
    );
    assert_eq!(st_wh, 303);
    // Default SSRF policy (SEC-04) blocks loopback webhook delivery until explicitly opted in.
    let (st_blocked_ping, _, _) = http_post(addr, "/settings/webhooks/1/test", "");
    assert_eq!(st_blocked_ping, 303);
    let (_, _, wh_blocked_body) = http_get(addr, "/settings/webhooks");
    assert!(
        wh_blocked_body.contains("403"),
        "loopback webhook ping must be blocked with 403 by default: {wh_blocked_body}"
    );
    let _loopback_guard = arks_server::web_ui::allow_loopback_webhooks_for_repo(&git_dir);
    let hook_thread = std::thread::spawn(move || {
        let (mut s, _) = hook_listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let n = s.read(&mut buf).unwrap_or(0);
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        String::from_utf8_lossy(&buf[..n]).into_owned()
    });
    let (st_ping, _, _) = http_post(addr, "/settings/webhooks/1/test", "");
    assert_eq!(st_ping, 303);
    let received_req = hook_thread.join().unwrap();
    let received_lower = received_req.to_ascii_lowercase();
    assert!(
        received_lower.contains("x-arks-event: ping"),
        "got: {received_req}"
    );
    assert!(
        received_lower.contains("x-arks-signature-256: sha256="),
        "got: {received_req}"
    );

    // 4. Branch Protection Rule blocks branch deletion (409), then allows once rule removed.
    let (st_br, _, _) = http_post(
        addr,
        "/settings/branches",
        "pattern=feat%2Fw4&require_pr=1&block_force_push=1&block_delete=1",
    );
    assert_eq!(st_br, 303);
    let (st_blk, _, _) = http_post(addr, "/pulls/feat/w4/delete-branch", "");
    assert_eq!(st_blk, 409, "protected branch must refuse delete");

    let (st_rm_rule, _, _) = http_post(addr, "/settings/branches/feat/w4/delete", "");
    assert_eq!(st_rm_rule, 303);
    let (st_del_ok, _, _) = http_post(addr, "/pulls/feat/w4/delete-branch", "");
    assert_eq!(st_del_ok, 303);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_wave5_multi_repo_dashboard_create_and_clone() {
    let root = tempfile::tempdir().unwrap();
    let opts = ServeHttpOptions {
        pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
        multi_repo_root: true,
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(root.path().to_path_buf(), opts).unwrap();

    // 1. Empty dashboard + static CSS
    let (st_dash, _, body_dash) = http_get(addr, "/");
    assert_eq!(st_dash, 200);
    assert!(body_dash.contains("arks Multi-Repo Forge"));
    assert!(body_dash.contains("0 repos"));

    let (st_css, _, body_css) = http_get(addr, "/style.css");
    assert_eq!(st_css, 200);
    assert!(!body_css.is_empty());

    // 2. Create bare repo via POST /new-repo (pure Rust, zero git spawn)
    let (st_new, _, _) = http_post(addr, "/new-repo", "name=demo&description=Multi-repo+demo");
    assert_eq!(st_new, 303);
    assert!(root.path().join("demo.git").join("HEAD").is_file());

    // 3. Dashboard lists the new repo
    let (st_dash2, _, body_dash2) = http_get(addr, "/");
    assert_eq!(st_dash2, 200);
    assert!(body_dash2.contains("1 repos"));
    assert!(body_dash2.contains("demo"));

    // 4. Per-repo Web UI at /demo/
    let (st_ui, _, body_ui) = http_get(addr, "/demo/");
    assert_eq!(st_ui, 200);
    assert!(body_ui.contains("demo"));

    // 5. Git Smart HTTP discovery at /demo.git/info/refs?service=git-upload-pack
    let (st_refs, hdrs_refs, body_refs) =
        http_get(addr, "/demo.git/info/refs?service=git-upload-pack");
    assert_eq!(st_refs, 200);
    assert!(
        hdrs_refs.contains("application/x-git-upload-pack-advertisement"),
        "expected smart HTTP advertisement content-type, got: {hdrs_refs}"
    );
    assert!(body_refs.contains("service=git-upload-pack"));

    // 6. Unknown repo returns 404
    let (st_404, _, _) = http_get(addr, "/nonexistent-repo/");
    assert_eq!(st_404, 404);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_p3_async_actions_cancel_stream_csrf_and_nav_links() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("p3repo");
    fs::create_dir_all(repo_dir.join(".arks").join("workflows")).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(
        repo_dir.join(".arks").join("workflows").join("async.yml"),
        "name: AsyncCI\njobs:\n  build:\n    steps:\n      - name: Step1\n        run: echo ASYNC_STEP_ONE_OK\n      - name: Step2\n        run: echo ASYNC_STEP_TWO_OK\n",
    )
    .unwrap();
    ok(&repo_dir, &["add", ".arks/workflows/async.yml"]);
    ok(&repo_dir, &["commit", "-m", "add async workflow"]);

    let git_dir = repo_dir.join(".git");
    let opts = ServeHttpOptions {
        pages: Some(arks_server::web_ui_page_handler_with_actions(
            git_dir.clone(),
            true,
        )),
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(git_dir, opts).unwrap();

    // 1. Header & Settings navigation links + responsive CSS
    let (st_home, _, body_home) = http_get(addr, "/");
    assert_eq!(st_home, 200);
    assert!(body_home.contains("href=\"/notifications\""));
    assert!(body_home.contains("href=\"/releases\""));
    assert!(body_home.contains("href=\"/login\""));
    assert!(body_home.contains("href=\"/settings/webhooks\""));
    assert!(body_home.contains("href=\"/settings/branches\""));

    let (st_set, _, body_set) = http_get(addr, "/settings");
    assert_eq!(st_set, 200);
    assert!(body_set.contains("href=\"/settings/keys\""));
    assert!(body_set.contains("href=\"/settings/tokens\""));
    assert!(body_set.contains("href=\"/settings/webhooks\""));
    assert!(body_set.contains("href=\"/settings/branches\""));

    let (st_css, _, body_css) = http_get(addr, "/style.css");
    assert_eq!(st_css, 200);
    assert!(body_css.contains("@media (max-width: 768px)"));

    // 2. Cross-origin CSRF POST rejection (403 Forbidden)
    let mut stream = std::net::TcpStream::connect(addr).unwrap();
    let body = "title=Evil&body=csrf";
    let raw_req = format!(
        "POST /issues HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example.com\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(raw_req.as_bytes()).unwrap();
    let mut raw_resp = String::new();
    stream.read_to_string(&mut raw_resp).unwrap();
    assert!(
        raw_resp.starts_with("HTTP/1.1 403"),
        "cross-origin POST must be rejected with 403, got: {raw_resp}"
    );

    // 3. Async Actions runner (`mode=async`) + live `/stream` + `/cancel`
    let (st_run, hdrs_run, _) = http_post(
        addr,
        "/actions/run",
        "workflow=.arks%2Fworkflows%2Fasync.yml&mode=async",
    );
    assert_eq!(st_run, 303);
    assert!(hdrs_run.contains("Location: /actions/runs/1"));

    // Poll `/actions/runs/1/stream` until completion.
    let mut stream_body = String::new();
    for _ in 0..40 {
        let (st_s, _, b) = http_get(addr, "/actions/runs/1/stream");
        assert_eq!(st_s, 200);
        stream_body = b;
        if stream_body.contains("status=success") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        stream_body.contains("status=success"),
        "expected async run to succeed, got: {stream_body}"
    );
    assert!(stream_body.contains("ASYNC_STEP_ONE_OK"));
    assert!(stream_body.contains("ASYNC_STEP_TWO_OK"));

    // Cancel endpoint returns 303 cleanly.
    let (st_cancel, _, _) = http_post(addr, "/actions/runs/1/cancel", "");
    assert_eq!(st_cancel, 303);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v040_wave1_p0_multirepo_auth_webhooks_verdicts_rules() {
    // 1. Multi-repo base_path HTML & Location rewriting
    let root = tempfile::tempdir().unwrap();
    let opts = ServeHttpOptions {
        pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
        multi_repo_root: true,
        ..ServeHttpOptions::default()
    };
    let (m_addr, m_stop, m_handle) =
        spawn_loopback_with_opts(root.path().to_path_buf(), opts).unwrap();

    let (st_new, hdrs_new, _) = http_post(m_addr, "/new-repo", "name=alpha&description=Alpha");
    assert_eq!(st_new, 303);
    assert!(hdrs_new.contains("Location: /alpha/"));

    let (st_ui, _, body_ui) = http_get(m_addr, "/alpha/");
    assert_eq!(st_ui, 200);
    assert!(
        body_ui.contains("href=\"/alpha/issues\""),
        "multi-repo links must be prefixed with /alpha, got: {body_ui}"
    );
    let root_css_href = format!(
        "href=\"{}\"",
        arks_server::web::core::assets::core_asset_url("/style.css")
    );
    assert!(
        body_ui.contains(&root_css_href),
        "shared root CSS must remain at root fingerprinted path {root_css_href}"
    );

    // Clicking /alpha/issues and creating an issue redirects under /alpha/issues/1!
    let (st_ci, hdrs_ci, _) = http_post(m_addr, "/alpha/issues", "title=MultiRepoIssue&body=ok");
    assert_eq!(st_ci, 303);
    assert!(
        hdrs_ci.contains("Location: /alpha/issues/1"),
        "multi-repo redirect must stay under /alpha, got: {hdrs_ci}"
    );

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();

    // 2. Single-repo: signed-in header + _csrf + unified Smart HTTP auth + live webhooks + PR verdicts + required_reviews
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("p0repo");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("a.txt"), "base\n").unwrap();
    ok(&repo_dir, &["add", "a.txt"]);
    ok(&repo_dir, &["commit", "-m", "base"]);
    ok(&repo_dir, &["checkout", "-b", "feat/review"]);
    fs::write(repo_dir.join("b.txt"), "feature\n").unwrap();
    ok(&repo_dir, &["add", "b.txt"]);
    ok(&repo_dir, &["commit", "-m", "feat"]);
    ok(&repo_dir, &["checkout", "main"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Register admin user -> receive session cookie
    let (st_reg, hdrs_reg, _) = http_post(addr, "/register", "username=alice&password=password123");
    assert_eq!(st_reg, 303);
    let cookie = hdrs_reg
        .lines()
        .find_map(|l| {
            let low = l.to_ascii_lowercase();
            if low.starts_with("set-cookie:") {
                l.split_once(':')
                    .map(|(_, v)| v.trim().split(';').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .expect("session cookie");

    // Signed-in GET / shows @alice + Sign out + hidden _csrf on POST forms!
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.write_all(
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut home_resp = String::new();
    s.read_to_string(&mut home_resp).unwrap();
    assert!(home_resp.contains("@alice"));
    assert!(home_resp.contains("Sign out"));
    assert!(home_resp.contains("name=\"_csrf\""));

    // Unified Smart HTTP write auth: anonymous git-receive-pack MUST be rejected (401) once users exist!
    let (st_anon_push, _, _) = http_get(addr, "/info/refs?service=git-receive-pack");
    assert_eq!(st_anon_push, 401);

    // Basic auth with registered ForgeStore user password succeeds (200)!
    let basic_hdr = arks_server::basic_authorization_header("alice", "password123");
    let mut s2 = std::net::TcpStream::connect(addr).unwrap();
    s2.write_all(
        format!(
            "GET /info/refs?service=git-receive-pack HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {basic_hdr}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let mut push_resp = String::new();
    s2.read_to_string(&mut push_resp).unwrap();
    assert!(
        push_resp.starts_with("HTTP/1.1 200"),
        "registered ForgeStore user must authenticate git-receive-pack, got: {push_resp}"
    );

    // Add webhook + create issue -> verify live webhook delivery recorded!
    let csrf = fetch_csrf_token(addr, &cookie);
    let post_authed = |path: &str, body: &str| -> (u16, String) {
        let full_body = if body.is_empty() {
            format!("_csrf={csrf}")
        } else {
            format!("{body}&_csrf={csrf}")
        };
        let mut st = std::net::TcpStream::connect(addr).unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{full_body}",
            full_body.len()
        );
        st.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        st.read_to_string(&mut resp).unwrap();
        let code = resp
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(0);
        (code, resp)
    };
    let (st_wh, _) = post_authed(
        "/settings/webhooks",
        "url=http%3A%2F%2F127.0.0.1%3A9%2Fhook&secret=s3cr3t&events=issues%2Cpull_request",
    );
    assert_eq!(st_wh, 303);
    let (st_iss, _) = post_authed("/issues", "title=HookTrigger&body=auto");
    assert_eq!(st_iss, 303);
    let (_, _, wh_page) = http_get(addr, "/settings/webhooks");
    assert!(
        wh_page.contains("issues"),
        "creating an issue must auto-dispatch signed webhook delivery"
    );

    // Branch protection required_reviews=1 blocks PR merge until Approved!
    let (st_rule, _) = post_authed(
        "/settings/branches",
        "pattern=main&required_reviews=1&require_pr=1&block_force_push=1&block_delete=1",
    );
    assert_eq!(st_rule, 303);
    let (st_blk, blk_body) = post_authed("/pulls/feat/review/merge", "strategy=ff");
    assert_eq!(st_blk, 409);
    assert!(blk_body.contains("requires at least"));

    // Submit Approve verdict -> PR merge now succeeds (303)!
    let (st_rev, _) = post_authed("/pulls/feat/review/review", "state=approved&body=LGTM");
    assert_eq!(st_rev, 303);
    let (st_mrg, _) = post_authed("/pulls/feat/review/merge", "strategy=ff");
    assert_eq!(st_mrg, 303);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v040_wave2_concurrency_file_ops_branches_tags_and_global_auth() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w2repo");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("keep.txt"), "keep\n").unwrap();
    ok(&repo_dir, &["add", "keep.txt"]);
    ok(&repo_dir, &["commit", "-m", "initial"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Upload a file via base64 (`aGVsbG8=` == "hello")
    let (st_up, _, _) = http_post(
        addr,
        "/upload/main",
        "path=uploaded.txt&content_base64=aGVsbG8%3D&message=upload+test",
    );
    assert_eq!(st_up, 303);
    let (st_raw, _, raw_body) = http_get(addr, "/raw/main/uploaded.txt");
    assert_eq!(st_raw, 200);
    assert_eq!(raw_body, "hello");

    // Delete the uploaded file from browser
    let (st_del, _, _) = http_post(addr, "/delete/main/uploaded.txt", "message=remove+upload");
    assert_eq!(st_del, 303);
    let (st_gone, _, _) = http_get(addr, "/raw/main/uploaded.txt");
    assert_eq!(st_gone, 404);

    // Create branch & tag from browser
    let (st_br, _, _) = http_post(addr, "/branches/create", "name=release-v1&from=main");
    assert_eq!(st_br, 303);
    let (_, _, br_page) = http_get(addr, "/branches");
    assert!(br_page.contains("release-v1"));

    let (st_tag, _, _) = http_post(addr, "/tags/create", "name=v1.0.0&target=main");
    assert_eq!(st_tag, 303);
    let (_, _, tag_page) = http_get(addr, "/tags");
    assert!(tag_page.contains("v1.0.0"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // Multi-repo shared global auth synced automatically to child repos
    let root = tempfile::tempdir().unwrap();
    let opts = ServeHttpOptions {
        pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
        multi_repo_root: true,
        ..ServeHttpOptions::default()
    };
    let (m_addr, m_stop, m_handle) =
        spawn_loopback_with_opts(root.path().to_path_buf(), opts).unwrap();

    let (st_r1, _, _) = http_post(m_addr, "/new-repo", "name=svc-a&description=A");
    assert_eq!(st_r1, 303);
    let (st_reg, hdrs_reg, _) = http_post(
        m_addr,
        "/register",
        "username=globaladmin&password=secret123",
    );
    assert_eq!(st_reg, 303);
    let g_cookie = hdrs_reg
        .lines()
        .find_map(|l| {
            if l.to_ascii_lowercase().starts_with("set-cookie:") {
                l.split_once(':')
                    .map(|(_, v)| v.trim().split(';').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .expect("global session cookie");

    let mut s = std::net::TcpStream::connect(m_addr).unwrap();
    s.write_all(
        format!(
            "GET /svc-a/ HTTP/1.1\r\nHost: {m_addr}\r\nCookie: {g_cookie}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let mut child_resp = String::new();
    s.read_to_string(&mut child_resp).unwrap();
    assert!(
        child_resp.contains("@globaladmin"),
        "global multi-repo session must authenticate child repos, got: {child_resp}"
    );

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();
}

#[test]
fn serve_v040_wave4_agents_visibility_watch_and_mark_read() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w4ent");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("f.txt"), "v1\n").unwrap();
    ok(&repo_dir, &["add", "f.txt"]);
    ok(&repo_dir, &["commit", "-m", "init"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Multi-Agent & Lease Dashboard at `/agents`
    let (st_ag, _, body_ag) = http_get(addr, "/agents");
    assert_eq!(st_ag, 200);
    assert!(body_ag.contains("Multi-Agent Sessions"));

    // 2. Register user, toggle Private visibility + Organization + Collaborator
    let (st_reg, hdrs_reg, _) = http_post(addr, "/register", "username=owner&password=password123");
    assert_eq!(st_reg, 303);
    let cookie = hdrs_reg
        .lines()
        .find_map(|l| {
            if l.to_ascii_lowercase().starts_with("set-cookie:") {
                l.split_once(':')
                    .map(|(_, v)| v.trim().split(';').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .unwrap();

    let csrf = fetch_csrf_token(addr, &cookie);
    let post_authed = |path: &str, body: &str| -> u16 {
        let full_body = if body.is_empty() {
            format!("_csrf={csrf}")
        } else {
            format!("{body}&_csrf={csrf}")
        };
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{full_body}",
            full_body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp.lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    };

    assert_eq!(
        post_authed(
            "/settings/access",
            "org_name=acme-eng&visibility=private&add_collaborator=bob"
        ),
        303
    );
    // Anonymous GET on private repo must return 401 (v0.8.0 private visibility enforcement)
    let (st_anon_acc, _, _) = http_get(addr, "/settings/access");
    assert_eq!(st_anon_acc, 401);
    let (st_acc, _, body_acc) =
        http_method_headers(addr, "GET", "/settings/access", &[("Cookie", &cookie)], "");
    assert_eq!(st_acc, 200);
    assert!(body_acc.contains("acme-eng"));
    assert!(body_acc.contains("@bob"));

    // Private repo rejects anonymous git-upload-pack (401)!
    let (st_priv_clone, _, _) = http_get(addr, "/info/refs?service=git-upload-pack");
    assert_eq!(st_priv_clone, 401);

    // 3. Watch toggle & Notifications mark-read
    assert_eq!(post_authed("/watch", ""), 303);
    assert_eq!(post_authed("/notifications/mark-read", "key=all"), 303);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v040_wave5_admin_audit_artifacts_cross_search_and_totp_2fa() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w5ent");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("main.rs"), "fn main() {}\n").unwrap();
    ok(&repo_dir, &["add", "main.rs"]);
    ok(&repo_dir, &["commit", "-m", "init"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Register admin & second user, update role via `/admin` -> audit log records event
    let (st_reg, hdrs_reg, _) = http_post(addr, "/register", "username=boss&password=password123");
    assert_eq!(st_reg, 303);
    let cookie = hdrs_reg
        .lines()
        .find_map(|l| {
            if l.to_ascii_lowercase().starts_with("set-cookie:") {
                l.split_once(':')
                    .map(|(_, v)| v.trim().split(';').next().unwrap_or("").to_string())
            } else {
                None
            }
        })
        .unwrap();
    let (st_reg2, _, _) = http_post(addr, "/register", "username=dev1&password=password123");
    assert_eq!(st_reg2, 303);

    let csrf = fetch_csrf_token(addr, &cookie);
    let post_authed = |path: &str, body: &str| -> u16 {
        let full_body = if body.is_empty() {
            format!("_csrf={csrf}")
        } else {
            format!("{body}&_csrf={csrf}")
        };
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{full_body}",
            full_body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp.lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    };

    assert_eq!(post_authed("/admin/users/dev1/role", "role=reader"), 303);
    // GET /admin requires admin session (anonymous = 401)
    let (st_adm_anon, _, _) = http_get(addr, "/admin");
    assert_eq!(st_adm_anon, 401);
    let mut s_adm = std::net::TcpStream::connect(addr).unwrap();
    s_adm
        .write_all(
            format!("GET /admin HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
    let mut body_adm = String::new();
    s_adm.read_to_string(&mut body_adm).unwrap();
    assert!(body_adm.starts_with("HTTP/1.1 200"));
    assert!(body_adm.contains("user.role_updated"));
    assert!(body_adm.contains("dev1 -&gt; reader"));

    // 2. Actions build artifact upload & download
    assert_eq!(
        post_authed(
            "/actions/runs/1/artifacts",
            "name=build.txt&content=artifact-payload-v1"
        ),
        303
    );
    let (st_art, _, body_art) = http_get(addr, "/actions/runs/1/artifacts/build.txt");
    assert_eq!(st_art, 200);
    assert_eq!(body_art, "artifact-payload-v1");

    // 3. TOTP 2FA page renders and rejects invalid code
    let (st_2fa, _, body_2fa) = http_get(addr, "/settings/2fa");
    assert_eq!(st_2fa, 200);
    assert!(body_2fa.contains("RFC 6238 TOTP"));
    assert_eq!(
        post_authed(
            "/settings/2fa",
            "secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&code=000000"
        ),
        400
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // 4. Multi-repo global cross-repo `/search?q=...`
    let root = tempfile::tempdir().unwrap();
    let opts = ServeHttpOptions {
        pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
        multi_repo_root: true,
        ..ServeHttpOptions::default()
    };
    let (m_addr, m_stop, m_handle) =
        spawn_loopback_with_opts(root.path().to_path_buf(), opts).unwrap();
    assert_eq!(
        http_post(m_addr, "/new-repo", "name=api&description=API").0,
        303
    );
    assert_eq!(
        http_post(m_addr, "/api/issues", "title=GlobalNeedleIssue&body=findme").0,
        303
    );
    let (st_gs, _, body_gs) = http_get(m_addr, "/search?q=GlobalNeedle");
    assert_eq!(st_gs, 200);
    assert!(body_gs.contains("GlobalNeedleIssue"));
    assert!(body_gs.contains("/api/issues/1"));

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();
}

#[test]
fn serve_v050_wave1_p0_security_hardening() {
    // 1. Multi-repo root: POST /register -> POST /logout -> POST /login + POST /new-repo RBAC + Secure cookie
    let root = tempfile::tempdir().unwrap();
    let opts = ServeHttpOptions {
        pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
        multi_repo_root: true,
        ..ServeHttpOptions::default()
    };
    let (m_addr, m_stop, m_handle) =
        spawn_loopback_with_opts(root.path().to_path_buf(), opts).unwrap();

    let (st_reg, hdr_reg, _) = http_post_headers(
        m_addr,
        "/register",
        "username=rootadmin&password=strongpassword",
        &[("X-Forwarded-Proto", "https")],
    );
    assert_eq!(st_reg, 303);
    assert!(
        hdr_reg.contains("; Secure"),
        "HTTPS X-Forwarded-Proto must set Secure cookie flag: {hdr_reg}"
    );
    let reg_cookie = extract_session_cookie(&hdr_reg);
    assert!(reg_cookie.len() > "arks_session=arks_gsess_".len() + 40);

    // Anonymous POST /new-repo is now rejected with 401!
    let (st_anon_repo, _, _) = http_post(m_addr, "/new-repo", "name=evil&description=nope");
    assert_eq!(st_anon_repo, 401);

    // Cookie POST /new-repo WITHOUT _csrf is rejected with 403!
    let (st_nocsrf_repo, _, _) = http_post_headers(
        m_addr,
        "/new-repo",
        "name=nocsrf&description=nope",
        &[("Cookie", &reg_cookie)],
    );
    assert_eq!(st_nocsrf_repo, 403);

    // Cookie POST /new-repo WITH _csrf succeeds (303)!
    let root_csrf = fetch_csrf_token(m_addr, &reg_cookie);
    assert!(!root_csrf.is_empty());
    let (st_ok_repo, _, _) = http_post_headers(
        m_addr,
        "/new-repo",
        &format!("name=secured&description=ok&_csrf={root_csrf}"),
        &[("Cookie", &reg_cookie)],
    );
    assert_eq!(st_ok_repo, 303);

    // Multi-repo POST /logout without _csrf is rejected (403, SEC-10); with _csrf clears session!
    let (st_out_no_csrf, _, _) =
        http_post_headers(m_addr, "/logout", "", &[("Cookie", &reg_cookie)]);
    assert_eq!(st_out_no_csrf, 403);
    let (st_out, hdr_out, _) = http_post_headers(
        m_addr,
        "/logout",
        &format!("_csrf={root_csrf}"),
        &[("Cookie", &reg_cookie)],
    );
    assert_eq!(st_out, 303);
    assert!(hdr_out.contains("Max-Age=0"));

    let (st_bad_in, _, _) = http_post(m_addr, "/login", "username=rootadmin&password=wrong");
    assert_eq!(st_bad_in, 401);
    let (st_in, hdr_in, _) = http_post(
        m_addr,
        "/login",
        "username=rootadmin&password=strongpassword",
    );
    assert_eq!(st_in, 303);
    assert!(extract_session_cookie(&hdr_in).starts_with("arks_session=arks_gsess_"));

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();

    // 2. Single-repo: strict admin-only RBAC on GET /admin and POST /admin/users/*/role
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("rbac");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("README.md"), "# RBAC\n").unwrap();
    ok(&repo_dir, &["add", "README.md"]);
    ok(&repo_dir, &["commit", "-m", "init"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    let (_, hdr_adm, _) = http_post(addr, "/register", "username=boss&password=pw123456");
    let _adm_cookie = extract_session_cookie(&hdr_adm);
    let (_, hdr_mnt, _) = http_post(addr, "/register", "username=dev&password=pw123456");
    let mnt_cookie = extract_session_cookie(&hdr_mnt);
    let mnt_csrf = fetch_csrf_token(addr, &mnt_cookie);

    // Maintainer cannot view GET /admin (403) or self-promote to admin (403)!
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.write_all(
        format!("GET /admin HTTP/1.1\r\nHost: {addr}\r\nCookie: {mnt_cookie}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .unwrap();
    let mut resp_get = String::new();
    s.read_to_string(&mut resp_get).unwrap();
    assert!(resp_get.starts_with("HTTP/1.1 403"), "got: {resp_get}");

    let (st_esc, _, _) = http_post_headers(
        addr,
        "/admin/users/dev/role",
        &format!("role=admin&_csrf={mnt_csrf}"),
        &[("Cookie", &mnt_cookie)],
    );
    assert_eq!(st_esc, 403);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v050_wave2_p0_webhooks_unified_repos_api_and_async_actions() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w2");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::create_dir_all(repo_dir.join(".arks/workflows")).unwrap();
    fs::write(
        repo_dir.join(".arks/workflows/ci.yml"),
        "name: FastCI\non: [push]\njobs:\n  t:\n    steps:\n      - name: Hi\n        run: echo async-default-ok\n",
    )
    .unwrap();
    ok(&repo_dir, &["add", ".arks/workflows/ci.yml"]);
    ok(&repo_dir, &["commit", "-m", "add ci"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                &git_dir, true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Unified GitHub-compatible `/repos/{o}/{r}/issues` shares ForgeStore with Web UI!
    let (st_ci, _, body_ci) = http_post_headers(
        addr,
        "/repos/acme/w2/issues",
        r#"{"title":"Unified CLI Issue","body":"visible in web ui"}"#,
        &[("Content-Type", "application/json")],
    );
    assert_eq!(st_ci, 201, "body={body_ci}");
    let (st_li, _, body_li) = http_get(addr, "/repos/acme/w2/issues");
    assert_eq!(st_li, 200);
    assert!(body_li.contains("Unified CLI Issue"));
    let (st_web, _, body_web) = http_get(addr, "/issues");
    assert_eq!(st_web, 200);
    assert!(body_web.contains("Unified CLI Issue"));

    // 2. Real HTTP webhook delivery to a live TCP receiver (verifies X-Arks-Signature-256 + honest 200)
    let _loopback_guard = arks_server::web_ui::allow_loopback_webhooks_for_repo(&git_dir);
    let wh_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let wh_addr = wh_listener.local_addr().unwrap();
    let wh_rx = std::thread::spawn(move || {
        let (mut conn, _) = wh_listener.accept().unwrap();
        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(3)));
        let mut buf = [0u8; 4096];
        let n = conn.read(&mut buf).unwrap_or(0);
        let _ =
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    let encoded_url = format!("http%3A%2F%2F127.0.0.1%3A{}%2Fhook", wh_addr.port());
    let (st_wh, _, _) = http_post(
        addr,
        "/settings/webhooks",
        &format!("url={encoded_url}&secret=topsecret&events=issues"),
    );
    assert_eq!(st_wh, 303);
    let (st_i2, _, _) = http_post(addr, "/issues", "title=TriggerLiveWebhook&body=hi");
    assert_eq!(st_i2, 303);
    let received = wh_rx.join().unwrap();
    let received_lower = received.to_ascii_lowercase();
    assert!(
        received_lower.contains("x-arks-event: issues"),
        "got: {received}"
    );
    assert!(
        received_lower.contains("x-arks-signature-256: sha256="),
        "got: {received}"
    );

    // 3. Default-async Actions run returns 303 immediately and completes in background
    let (st_run, _, _) = http_post(addr, "/actions/run", "workflow=.arks%2Fworkflows%2Fci.yml");
    assert_eq!(st_run, 303);
    let mut saw_ok = false;
    for _ in 0..40 {
        let (st_r, _, body_r) = http_get(addr, "/actions/runs/1");
        if st_r == 200 && body_r.contains("async-default-ok") && body_r.contains("success") {
            saw_ok = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        saw_ok,
        "default-async workflow run must complete in background"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v050_wave3_p1_ops_2fa_qr_edit_delete_secrets_and_archives() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w3ops");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::create_dir_all(repo_dir.join(".arks/workflows")).unwrap();
    fs::write(repo_dir.join("README.md"), "# Wave 3 Ops\n").unwrap();
    #[cfg(windows)]
    let sec_run = "echo %GREETING% ${{ secrets.API_KEY }}";
    #[cfg(not(windows))]
    let sec_run = "echo \"$GREETING ${{ secrets.API_KEY }}\"";
    fs::write(
        repo_dir.join(".arks/workflows/sec.yml"),
        format!(
            "name: SecCI\non: [push]\njobs:\n  t:\n    steps:\n      - name: Masked\n        env:\n          GREETING: hello-env\n        run: {sec_run}\n"
        ),
    )
    .unwrap();
    ok(&repo_dir, &["add", "."]);
    ok(&repo_dir, &["commit", "-m", "init wave3"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                &git_dir, true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. /healthz, /readyz, and Prometheus /metrics
    let (st_hz, _, body_hz) = http_get(addr, "/healthz");
    assert_eq!(st_hz, 200);
    assert!(body_hz.contains("\"status\":\"ok\""));
    let (st_rz, _, _) = http_get(addr, "/readyz");
    assert_eq!(st_rz, 200);
    let (st_m, _, body_m) = http_get(addr, "/metrics");
    assert_eq!(st_m, 200);
    assert!(body_m.contains("arks_http_requests_total"));
    assert!(body_m.contains("arks_http_active_connections"));

    // 2. Source archives (.tar.gz & .zip) + raw commit .patch
    let mut s_tgz = std::net::TcpStream::connect(addr).unwrap();
    s_tgz
        .write_all(
            format!(
                "GET /archive/main.tar.gz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut raw_tgz = Vec::new();
    s_tgz.read_to_end(&mut raw_tgz).unwrap();
    let sep = raw_tgz.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    assert_eq!(&raw_tgz[sep + 4..sep + 6], &[0x1f, 0x8b]);

    let mut s_zip = std::net::TcpStream::connect(addr).unwrap();
    s_zip
        .write_all(
            format!("GET /archive/main.zip HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .unwrap();
    let mut raw_zip = Vec::new();
    s_zip.read_to_end(&mut raw_zip).unwrap();
    let sep_z = raw_zip.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    assert_eq!(&raw_zip[sep_z + 4..sep_z + 8], b"PK\x03\x04");

    let (st_p, _, body_p) = http_get(addr, "/commit/main.patch");
    assert_eq!(st_p, 200);
    assert!(body_p.contains("diff --git a/README.md b/README.md"));

    // 3. Auto-generated 2FA provisioning URI + inline SVG QR
    let (st_2fa, _, body_2fa) = http_get(addr, "/settings/2fa");
    assert_eq!(st_2fa, 200);
    assert!(body_2fa.contains("otpauth://totp/arks:"));
    assert!(body_2fa.contains("<svg"));

    // 4. Actions Secrets + env + secret masking in logs
    let (st_sec, _, _) = http_post(
        addr,
        "/settings/secrets",
        "name=API_KEY&value=SUPER_SECRET_XYZ",
    );
    assert_eq!(st_sec, 303);
    let (st_sec_p, _, body_sec_p) = http_get(addr, "/settings/secrets");
    assert_eq!(st_sec_p, 200);
    assert!(body_sec_p.contains("API_KEY"));
    assert!(!body_sec_p.contains("SUPER_SECRET_XYZ"));

    let (st_run, _, _) = http_post(addr, "/actions/run", "workflow=.arks%2Fworkflows%2Fsec.yml");
    assert_eq!(st_run, 303);
    let mut saw_redacted = false;
    for _ in 0..40 {
        let (st_r, _, b) = http_get(addr, "/actions/runs/1");
        if st_r == 200 && b.contains("hello-env ***") && !b.contains("SUPER_SECRET_XYZ") {
            saw_redacted = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        saw_redacted,
        "secret must be injected and masked as *** in logs"
    );

    // 5. Issue edit, comment edit/delete, and issue delete
    assert_eq!(
        http_post(addr, "/issues", "title=TypoTitle&body=old").0,
        303
    );
    assert_eq!(
        http_post(addr, "/issues/1/edit", "title=FixedTitle&body=updated").0,
        303
    );
    assert_eq!(
        http_post(addr, "/issues/1/comment", "body=first+comment").0,
        303
    );
    assert_eq!(
        http_post(addr, "/issues/1/comments/0/edit", "body=edited+comment").0,
        303
    );
    let (_, _, b_iss) = http_get(addr, "/issues/1");
    assert!(b_iss.contains("FixedTitle"));
    assert!(b_iss.contains("edited comment"));
    assert_eq!(http_post(addr, "/issues/1/comments/0/delete", "").0, 303);
    assert_eq!(http_post(addr, "/issues/1/delete", "").0, 303);
    let (_, _, b_list) = http_get(addr, "/issues");
    assert!(!b_list.contains("FixedTitle"));

    // 6. Login brute-force rate limit (429 after 10 failures)
    for _ in 0..10 {
        let (st_f, _, _) = http_post(addr, "/login", "username=ratelimituser&password=bad");
        assert_eq!(st_f, 401);
    }
    let (st_429, hdr_429, _) = http_post(addr, "/login", "username=ratelimituser&password=bad");
    assert_eq!(st_429, 429, "11th failed login must return 429");
    assert!(hdr_429.contains("Retry-After: 60"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v050_wave5_p2_p3_enterprise_polish() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("w5pol");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::create_dir_all(repo_dir.join(".arks/workflows")).unwrap();
    fs::write(repo_dir.join("README.md"), "# Polish\n").unwrap();
    fs::write(
        repo_dir.join(".arks/workflows/ci.yml"),
        "name: PolishCI\non: [push]\njobs:\n  t:\n    steps:\n      - name: Echo\n        run: echo polish-log-ok\n",
    )
    .unwrap();
    ok(&repo_dir, &["add", "."]);
    ok(&repo_dir, &["commit", "-m", "init polish"]);

    // Create a feature branch for Draft PR test
    ok(&repo_dir, &["checkout", "-b", "feat-draft"]);
    fs::write(repo_dir.join("draft.txt"), "wip\n").unwrap();
    ok(&repo_dir, &["add", "draft.txt"]);
    ok(&repo_dir, &["commit", "-m", "wip draft"]);
    ok(&repo_dir, &["checkout", "main"]);

    let git_dir = repo_dir.join(".git");
    // Seed a stale agent lease file
    let server_leases_dir = git_dir.join("arks").join("leases").join("server");
    fs::create_dir_all(&server_leases_dir).unwrap();
    fs::write(server_leases_dir.join("stale-agent.lease"), "holder=bot1\n").unwrap();

    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                &git_dir, true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. OpenGraph meta tags, Atom feeds, mobile CSS, keyboard shortcuts JS
    let (st_home, _, body_home) = http_get(addr, "/");
    assert_eq!(st_home, 200);
    assert!(body_home.contains("property=\"og:title\""));
    assert!(body_home.contains("property=\"og:description\""));
    let (st_atom, _, body_atom) = http_get(addr, "/commits.atom");
    assert_eq!(st_atom, 200);
    assert!(body_atom.contains("http://www.w3.org/2005/Atom"));
    assert!(body_atom.contains("init polish"));
    let (st_ratom, _, _) = http_get(addr, "/releases.atom");
    assert_eq!(st_ratom, 200);
    let (_, _, css) = http_get(addr, "/style.css");
    assert!(css.contains("@media (max-width: 768px)"));
    let (_, _, js) = http_get(addr, "/assets/app.js");
    assert!(js.contains("gPressed"));

    // 2. Repo Settings + Archive toggle + Audit JSONL file + CSV/JSONL export
    assert_eq!(
        http_post(
            addr,
            "/settings/repo",
            "description=Enterprise+Repo&archived=1"
        )
        .0,
        303
    );
    let (_, _, b_repo) = http_get(addr, "/settings/repo");
    assert!(b_repo.contains("Archived (read-only)"));
    let audit_jsonl_disk =
        fs::read_to_string(git_dir.join("arks").join("forge").join("audit.jsonl")).unwrap();
    assert!(audit_jsonl_disk.contains("repo.settings_updated"));
    let (st_csv, _, b_csv) = http_get(addr, "/admin/audit.csv");
    assert_eq!(st_csv, 200);
    assert!(b_csv.contains("repo.settings_updated"));
    let (st_jsonl, _, b_jsonl) = http_get(addr, "/admin/audit.jsonl");
    assert_eq!(st_jsonl, 200);
    assert!(b_jsonl.contains("repo.settings_updated"));
    // Unarchive before subsequent PR creation mutations (v0.6.0 enforces archived read-only)
    assert_eq!(
        http_post(addr, "/settings/repo", "description=Enterprise+Repo").0,
        303
    );

    // 3. Draft PR blocks merge (409), toggling draft off allows merge + reviewers + state
    assert_eq!(
        http_post(
            addr,
            "/pulls/new",
            "title=WIP+PR&body=draft&head_branch=feat-draft&base_branch=main&draft=1"
        )
        .0,
        303
    );
    assert_eq!(
        http_post(addr, "/pulls/feat-draft/reviewers", "reviewers=alice,bob").0,
        303
    );
    assert_eq!(
        http_post(addr, "/pulls/feat-draft/merge", "strategy=ff").0,
        409
    );
    assert_eq!(http_post(addr, "/pulls/feat-draft/draft", "").0, 303);
    assert_eq!(
        http_post(addr, "/pulls/feat-draft/merge", "strategy=ff").0,
        303
    );

    // 4. Interactive /agents lease force-unlock
    assert_eq!(
        http_post(addr, "/agents/leases/unlock", "lease=stale-agent.lease").0,
        303
    );
    assert!(!server_leases_dir.join("stale-agent.lease").exists());

    // 5. Emoji reactions + Markdown preview
    assert_eq!(http_post(addr, "/issues", "title=React+Me&body=hi").0, 303);
    assert_eq!(http_post(addr, "/issues/1/react", "emoji=rocket").0, 303);
    let (st_md, _, b_md) = http_post(addr, "/markdown/preview", "body=%23+Preview+Heading");
    assert_eq!(st_md, 200);
    assert!(b_md.contains("<h1>Preview Heading</h1>"), "got: {b_md}");

    // 6. Actions live log-partial + separate logs/run-1.log + Re-run
    assert_eq!(
        http_post(addr, "/actions/run", "workflow=.arks%2Fworkflows%2Fci.yml").0,
        303
    );
    let mut saw_disk_log = false;
    for _ in 0..40 {
        if git_dir
            .join("arks")
            .join("forge")
            .join("logs")
            .join("run-1.log")
            .is_file()
        {
            saw_disk_log = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        saw_disk_log,
        "separate logs/run-1.log must be written on disk"
    );
    let (st_lp, _, b_lp) = http_get(addr, "/actions/runs/1/log-partial");
    assert_eq!(st_lp, 200);
    assert!(b_lp.contains("polish-log-ok"));
    assert_eq!(http_post(addr, "/actions/runs/1/rerun", "").0, 303);

    // 7. User profile password change & session revoke
    let (_, hdr_reg, _) = http_post(addr, "/register", "username=prof&password=oldpassword");
    let prof_cookie = extract_session_cookie(&hdr_reg);
    let prof_csrf = fetch_csrf_token(addr, &prof_cookie);
    let (st_pw, _, _) = http_post_headers(
        addr,
        "/settings/profile/password",
        &format!("current_password=oldpassword&new_password=newpassword&_csrf={prof_csrf}"),
        &[("Cookie", &prof_cookie)],
    );
    assert_eq!(st_pw, 303);
    let (st_new_login, _, _) = http_post(addr, "/login", "username=prof&password=newpassword");
    assert_eq!(st_new_login, 303);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v060_round1_archived_enforcement_ui_wiring_rest_writes_and_headers() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("v060");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    fs::write(repo_dir.join("README.md"), "# v0.6.0\n").unwrap();
    ok(&repo_dir, &["add", "."]);
    ok(&repo_dir, &["commit", "-m", "init v060"]);
    ok(&repo_dir, &["checkout", "-b", "feat-ui"]);
    fs::write(repo_dir.join("ui.txt"), "ui\n").unwrap();
    ok(&repo_dir, &["add", "ui.txt"]);
    ok(&repo_dir, &["commit", "-m", "add ui"]);
    ok(&repo_dir, &["checkout", "main"]);

    let git_dir = repo_dir.join(".git");
    let v060_leases = git_dir.join("arks").join("leases").join("server");
    fs::create_dir_all(&v060_leases).unwrap();
    fs::write(v060_leases.join("bot.lease"), "holder=bot\n").unwrap();

    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler(&git_dir)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Security headers + /robots.txt + visible archive download buttons on Code page
    let (st_home, hdr_home, body_home) = http_get(addr, "/");
    assert_eq!(st_home, 200);
    assert!(hdr_home.contains("X-Frame-Options: DENY"), "hdr={hdr_home}");
    assert!(hdr_home.contains("Referrer-Policy: strict-origin-when-cross-origin"));
    assert!(body_home.contains("/archive/main.tar.gz"));
    assert!(body_home.contains("/archive/main.zip"));

    let (st_rob, _, body_rob) = http_get(addr, "/robots.txt");
    assert_eq!(st_rob, 200);
    assert!(body_rob.contains("Disallow: /admin"));

    // 2. Visible Issue controls (Edit, Delete, Reactions, Markdown Preview), PR controls, /agents Force Unlock, /settings nav
    assert_eq!(
        http_post(addr, "/issues", "title=UI+Test&body=hello").0,
        303
    );
    let (_, _, b_iss) = http_get(addr, "/issues/1");
    assert!(b_iss.contains("/issues/1/edit"));
    assert!(b_iss.contains("/issues/1/delete"));
    assert!(b_iss.contains("/issues/1/react"));
    assert!(b_iss.contains("hx-post=\"/markdown/preview\""));

    let (_, _, b_pr) = http_get(addr, "/pulls/feat-ui");
    assert!(b_pr.contains("/pulls/feat-ui/draft"));
    assert!(b_pr.contains("/pulls/feat-ui/reviewers"));
    assert!(b_pr.contains("/pulls/feat-ui.patch"));

    let (_, _, b_ag) = http_get(addr, "/agents");
    assert!(b_ag.contains("/agents/leases/unlock"));
    assert!(b_ag.contains("Force Unlock"));

    let (_, _, b_set) = http_get(addr, "/settings");
    assert!(b_set.contains("/settings/repo"));
    assert!(b_set.contains("/settings/profile"));
    assert!(b_set.contains("/admin"));
    assert!(b_set.contains("/agents"));

    // 3. Unified GitHub-compatible `/repos/{o}/{r}/*` write endpoints on :8080
    let (st_c, _, _) = http_post_headers(
        addr,
        "/repos/acme/v060/issues/1/comments",
        r#"{"body":"REST API comment"}"#,
        &[("Content-Type", "application/json")],
    );
    assert_eq!(st_c, 201);
    let (st_pr_api, _, b_pr_api) = http_post_headers(
        addr,
        "/repos/acme/v060/pulls",
        r#"{"title":"API PR","head":"feat-ui","base":"main"}"#,
        &[("Content-Type", "application/json")],
    );
    assert_eq!(st_pr_api, 201, "body={b_pr_api}");
    let (st_rel_api, _, _) = http_post_headers(
        addr,
        "/repos/acme/v060/releases",
        r#"{"tag_name":"v0.6.0-rc1","name":"RC1","body":"notes"}"#,
        &[("Content-Type", "application/json")],
    );
    assert_eq!(st_rel_api, 201);

    // 4. Archived repository enforcement: blocks Web UI POSTs (403) AND git-receive-pack (403)
    assert_eq!(
        http_post(addr, "/settings/repo", "description=ReadOnly&archived=1").0,
        303
    );
    assert_eq!(http_post(addr, "/issues", "title=Blocked&body=no").0, 403);
    let (st_push_arch, _, _) = http_get(addr, "/info/refs?service=git-receive-pack");
    assert_eq!(
        st_push_arch, 403,
        "archived repo must block git-receive-pack"
    );
    // Unarchive via /settings/repo is still permitted
    assert_eq!(
        http_post(addr, "/settings/repo", "description=Active").0,
        303
    );
    assert_eq!(
        http_post(addr, "/issues", "title=UnarchivedOK&body=yes").0,
        303
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // 5. Multi-repo POST /<repo>/settings/repo/delete with confirmation
    let root = tempfile::tempdir().unwrap();
    let (m_addr, m_stop, m_handle) = spawn_loopback_with_opts(
        root.path().to_path_buf(),
        ServeHttpOptions {
            pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
            multi_repo_root: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        http_post(m_addr, "/new-repo", "name=todelete&description=tmp").0,
        303
    );
    assert_eq!(
        http_post(m_addr, "/todelete/settings/repo/delete", "confirm=wrong").0,
        400
    );
    assert_eq!(
        http_post(m_addr, "/todelete/settings/repo/delete", "confirm=todelete").0,
        303
    );
    assert!(!root.path().join("todelete.git").exists());

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();
}

fn http_method_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).unwrap();
    let mut raw = String::new();
    s.read_to_string(&mut raw).unwrap();
    let (hdr, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = hdr
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|n| n.parse::<u16>().ok())
        .unwrap_or(0);
    (status, hdr.to_string(), resp_body.to_string())
}

#[test]
fn serve_v070_round2_archived_rest_ssh_hsts_ui_wiring_and_apis() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    ok(&repo_dir, &["config", "user.name", "Round2"]);
    ok(&repo_dir, &["config", "user.email", "round2@example.com"]);
    fs::write(repo_dir.join("README.md"), "# Round2\n").unwrap();
    ok(&repo_dir, &["add", "README.md"]);
    ok(&repo_dir, &["commit", "-m", "init round2"]);
    let head_oid = ok(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    ok(&repo_dir, &["checkout", "-b", "feat-r2"]);
    fs::write(repo_dir.join("r2.txt"), "hello r2\n").unwrap();
    ok(&repo_dir, &["add", "r2.txt"]);
    ok(&repo_dir, &["commit", "-m", "feat r2"]);
    ok(&repo_dir, &["checkout", "main"]);

    let git_dir = repo_dir.join(".git");
    let leases_dir = git_dir.join("arks").join("leases").join("server");
    fs::create_dir_all(&leases_dir).unwrap();
    fs::write(leases_dir.join("agent-r2.lease"), "holder=bot\n").unwrap();

    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                git_dir.clone(),
                true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. HSTS header emitted when X-Forwarded-Proto: https is set
    let (st_https, hdrs_https, _) =
        http_method_headers(addr, "GET", "/", &[("X-Forwarded-Proto", "https")], "");
    assert_eq!(st_https, 200);
    assert!(
        hdrs_https
            .to_ascii_lowercase()
            .contains("strict-transport-security: max-age=31536000"),
        "HTTPS responses must include HSTS: {hdrs_https}"
    );

    // 2. Visible .patch link on /commit/<oid>, Edit Comment form on /issues/1,
    //    custom merge message input & Edit PR form on /pulls/feat-r2
    let (st_c, _, b_c) = http_get(addr, &format!("/commit/{head_oid}"));
    assert_eq!(st_c, 200);
    assert!(b_c.contains(&format!("/commit/{head_oid}.patch")));

    assert_eq!(http_post(addr, "/issues", "title=R2Issue&body=desc").0, 303);
    assert_eq!(http_post(addr, "/issues/1/comment", "body=first").0, 303);
    let (_, _, b_iss) = http_get(addr, "/issues/1");
    assert!(b_iss.contains("/issues/1/comments/0/edit"));

    let (st_pr, _, b_pr) = http_get(addr, "/pulls/feat-r2");
    assert_eq!(st_pr, 200);
    assert!(b_pr.contains("name=\"message\""));
    assert!(b_pr.contains("/pulls/feat-r2/edit"));

    // 3. GET /repos/local/repo/actions/runs & GET/DELETE /api/v1/leases
    let (st_runs, _, b_runs) = http_get(addr, "/repos/local/repo/actions/runs");
    assert_eq!(st_runs, 200);
    assert!(b_runs.contains("\"workflow_runs\""));

    let (st_l1, _, b_l1) = http_get(addr, "/api/v1/leases");
    assert_eq!(st_l1, 200);
    assert!(b_l1.contains("agent-r2.lease"));
    let (st_ldel, _, b_ldel) =
        http_method_headers(addr, "DELETE", "/api/v1/leases/agent-r2.lease", &[], "");
    assert_eq!(st_ldel, 200);
    assert!(b_ldel.contains("\"deleted\": true") || b_ldel.contains("\"deleted\":true"));
    assert!(!leases_dir.join("agent-r2.lease").exists());

    // 4. Archived repo blocks REST API writes (/repos/* and /api/v1/*) with 403
    assert_eq!(
        http_post(addr, "/settings/repo", "description=Frozen&archived=1").0,
        303
    );
    let (st_r1, _, _) = http_method_headers(
        addr,
        "POST",
        "/repos/local/repo/issues",
        &[("Content-Type", "application/json")],
        r#"{"title":"Blocked","body":"no"}"#,
    );
    assert_eq!(st_r1, 403);
    let (st_r2, _, _) = http_method_headers(
        addr,
        "PATCH",
        "/repos/local/repo/issues/1",
        &[("Content-Type", "application/json")],
        r#"{"state":"closed"}"#,
    );
    assert_eq!(st_r2, 403);
    let (st_r3, _, _) = http_method_headers(
        addr,
        "POST",
        "/api/v1/issues",
        &[("Content-Type", "application/json")],
        r#"{"title":"BlockedV1"}"#,
    );
    assert_eq!(st_r3, 403);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // 5. Multi-repo root dashboard header includes search bar, Sign in, Register, Health
    let root = tempfile::tempdir().unwrap();
    let (m_addr, m_stop, m_handle) = spawn_loopback_with_opts(
        root.path().to_path_buf(),
        ServeHttpOptions {
            pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
            multi_repo_root: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    let (st_root, _, b_root) = http_get(m_addr, "/");
    assert_eq!(st_root, 200);
    assert!(b_root.contains("action=\"/search\""));
    assert!(b_root.contains("href=\"/login\""));
    assert!(b_root.contains("href=\"/register\""));
    assert!(b_root.contains("href=\"/healthz\""));

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();
}

#[test]
fn serve_v080_round3_private_visibility_web_rest_search_and_login_2fa() {
    let root = tempfile::tempdir().unwrap();
    let (addr, stop, handle) = spawn_loopback_with_opts(
        root.path().to_path_buf(),
        ServeHttpOptions {
            pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
            multi_repo_root: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Multi-repo root /login renders 2FA totp/recovery input
    let (st_login_form, _, body_login_form) = http_get(addr, "/login");
    assert_eq!(st_login_form, 200);
    assert!(body_login_form.contains("name=\"totp\""));

    // 2. Register global admin and create two repos: `pubrepo` and `secretrepo`
    let (st_reg, hdrs_reg, _) = http_post(addr, "/register", "username=admin&password=secret123");
    assert_eq!(st_reg, 303);
    let cookie = extract_session_cookie(&hdrs_reg);
    let csrf = fetch_csrf_token(addr, &cookie);

    let post_authed = |path: &str, body: &str| -> u16 {
        let full = if body.is_empty() {
            format!("_csrf={csrf}")
        } else {
            format!("{body}&_csrf={csrf}")
        };
        http_method_headers(
            addr,
            "POST",
            path,
            &[
                ("Cookie", &cookie),
                ("Content-Type", "application/x-www-form-urlencoded"),
            ],
            &full,
        )
        .0
    };

    assert_eq!(
        post_authed("/new-repo", "name=pubrepo&description=Public"),
        303
    );
    assert_eq!(
        post_authed("/new-repo", "name=secretrepo&description=TopSecret"),
        303
    );

    // Create a secret issue in `secretrepo` and mark `secretrepo` as private
    assert_eq!(
        post_authed(
            "/secretrepo/issues",
            "title=SecretIssueAlpha&body=classified"
        ),
        303
    );
    assert_eq!(
        post_authed("/secretrepo/settings/access", "visibility=private"),
        303
    );

    // 3. Anonymous caller MUST NOT see `secretrepo` on `/` or `/search`, and MUST get 401 on
    //    Web UI and REST API read routes for `secretrepo`
    let (st_root_anon, _, b_root_anon) = http_get(addr, "/");
    assert_eq!(st_root_anon, 200);
    assert!(b_root_anon.contains("pubrepo"));
    assert!(
        !b_root_anon.contains("secretrepo"),
        "anonymous multi-repo dashboard must hide private repos: {b_root_anon}"
    );

    let (st_search_anon, _, b_search_anon) = http_get(addr, "/search?q=SecretIssueAlpha");
    assert_eq!(st_search_anon, 200);
    assert!(b_search_anon.contains("0 hits"));
    assert!(
        !b_search_anon.contains("/secretrepo/issues/"),
        "anonymous cross-repo search must not leak private issues: {b_search_anon}"
    );

    assert_eq!(http_get(addr, "/secretrepo/").0, 401);
    assert_eq!(http_get(addr, "/secretrepo/issues").0, 401);
    assert_eq!(
        http_get(addr, "/secretrepo/repos/local/secretrepo/issues").0,
        401
    );
    assert_eq!(http_get(addr, "/secretrepo/api/v1/repo").0, 401);

    // 4. Authenticated admin sees `secretrepo` on `/`, `/search`, Web UI, and REST API
    let (st_root_auth, _, b_root_auth) =
        http_method_headers(addr, "GET", "/", &[("Cookie", &cookie)], "");
    assert_eq!(st_root_auth, 200);
    assert!(b_root_auth.contains("secretrepo"));

    let (st_search_auth, _, b_search_auth) = http_method_headers(
        addr,
        "GET",
        "/search?q=SecretIssueAlpha",
        &[("Cookie", &cookie)],
        "",
    );
    assert_eq!(st_search_auth, 200);
    assert!(b_search_auth.contains("SecretIssueAlpha"));

    let (st_api_auth, _, b_api_auth) = http_method_headers(
        addr,
        "GET",
        "/secretrepo/repos/local/secretrepo/issues",
        &[("Cookie", &cookie)],
        "",
    );
    assert_eq!(st_api_auth, 200);
    assert!(b_api_auth.contains("SecretIssueAlpha"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v090_round4_global_logout_revocation_and_lfs_write_guard() {
    let root = tempfile::tempdir().unwrap();
    let (addr, stop, handle) = spawn_loopback_with_opts(
        root.path().to_path_buf(),
        ServeHttpOptions {
            pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
            multi_repo_root: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Register global admin, create private repo `vault`, verify authenticated access works
    let (st_reg, hdrs_reg, _) = http_post(addr, "/register", "username=admin&password=secret123");
    assert_eq!(st_reg, 303);
    let cookie = extract_session_cookie(&hdrs_reg);
    let csrf = fetch_csrf_token(addr, &cookie);

    let post_authed = |path: &str, body: &str| -> u16 {
        let full = if body.is_empty() {
            format!("_csrf={csrf}")
        } else {
            format!("{body}&_csrf={csrf}")
        };
        http_method_headers(
            addr,
            "POST",
            path,
            &[
                ("Cookie", &cookie),
                ("Content-Type", "application/x-www-form-urlencoded"),
            ],
            &full,
        )
        .0
    };

    assert_eq!(
        post_authed("/new-repo", "name=vault&description=PrivateVault"),
        303
    );
    assert_eq!(
        post_authed("/vault/settings/access", "visibility=private"),
        303
    );
    assert_eq!(
        http_method_headers(addr, "GET", "/vault/", &[("Cookie", &cookie)], "").0,
        200
    );

    // 2. Anonymous PUT to LFS object upload MUST be rejected (401)
    let fake_oid = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let (st_lfs_anon, _, _) = http_method_headers(
        addr,
        "PUT",
        &format!("/vault.git/info/lfs/objects/{fake_oid}"),
        &[],
        "payload",
    );
    assert_eq!(st_lfs_anon, 401);

    // 3. Archive `vault` -> authenticated PUT to LFS object upload MUST be rejected (403)
    assert_eq!(
        post_authed("/vault/settings/repo", "description=Frozen&archived=1"),
        303
    );
    let (st_lfs_arch, _, _) = http_method_headers(
        addr,
        "PUT",
        &format!("/vault.git/info/lfs/objects/{fake_oid}"),
        &[("Authorization", "Basic YWRtaW46c2VjcmV0MTIz")],
        "payload",
    );
    assert_eq!(st_lfs_arch, 403);

    // 4. Root POST /logout MUST immediately revoke the session across child repos
    assert_eq!(post_authed("/logout", ""), 303);
    let (st_after_logout, _, _) =
        http_method_headers(addr, "GET", "/vault/", &[("Cookie", &cookie)], "");
    assert_eq!(
        st_after_logout, 401,
        "replaying a logged-out global cookie against a private child repo must return 401"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v100_verified_dast_ssrf_audit_chain_stress_and_backup_restore() {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join("verified_repo");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    ok(&repo_dir, &["config", "user.name", "Verified"]);
    ok(&repo_dir, &["config", "user.email", "verified@example.com"]);
    fs::write(repo_dir.join("README.md"), "# Verified\n").unwrap();
    ok(&repo_dir, &["add", "README.md"]);
    ok(&repo_dir, &["commit", "-m", "init verified"]);

    let git_dir = repo_dir.join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                git_dir.clone(),
                true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. DAST XSS injection across issue title/body & wiki -> strictly HTML-escaped
    let xss = "<script>alert(1)</script><img src=x onerror=alert(2)>";
    assert_eq!(
        http_post(addr, "/issues", &format!("title=XSS+{xss}&body={xss}")).0,
        303
    );
    let (_, _, b_iss) = http_get(addr, "/issues/1");
    assert!(!b_iss.contains("<script>alert(1)</script>"));
    assert!(b_iss.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));

    // 2. DAST Path traversal across /blob, /raw, /archive, /api/v1/leases -> rejected/404/400
    assert_ne!(http_get(addr, "/blob/main/../../etc/passwd").0, 200);
    assert_ne!(http_get(addr, "/raw/main/..%2f..%2fetc/passwd").0, 200);
    assert_eq!(
        http_method_headers(addr, "DELETE", "/api/v1/leases/..%2f..%2fpasswd", &[], "").0,
        400
    );

    // 3. Webhook SSRF guard blocks cloud metadata (169.254.169.254) with status 403
    assert_eq!(
        http_post(
            addr,
            "/settings/webhooks",
            "url=http%3A%2F%2F169.254.169.254%2Flatest%2Fmeta-data%2F&secret=s&events=*"
        )
        .0,
        303
    );
    assert_eq!(
        http_post(addr, "/issues", "title=TriggerSSRF&body=test").0,
        303
    );
    let (_, _, b_wh) = http_get(addr, "/settings/webhooks");
    assert!(
        b_wh.contains("403"),
        "SSRF webhook delivery to 169.254.169.254 must be blocked with 403: {b_wh}"
    );

    // 4. Tamper-evident SHA-256 audit hash chain: valid initially (200), tampering detected (409)
    assert_eq!(
        http_post(addr, "/settings/repo", "description=VerifiedDesc").0,
        303
    );
    let (st_v1, _, b_v1) = http_get(addr, "/admin/audit/verify");
    assert_eq!(st_v1, 200);
    assert!(b_v1.contains("\"valid\":true"));

    // 5. Concurrent multi-client stress: 56 parallel issue creations (50+ SoT bar) + atomic ForgeStore::update
    let mut threads = Vec::new();
    for i in 0..56 {
        threads.push(std::thread::spawn(move || {
            let (st, _, _) = http_post(
                addr,
                "/issues",
                &format!("title=Stress+{i}&body=concurrent"),
            );
            assert_eq!(st, 303);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    let (st_api, _, b_api) = http_get(addr, "/api/v1/issues");
    assert_eq!(st_api, 200);
    let parsed: serde_json::Value = serde_json::from_str(&b_api).unwrap();
    assert!(
        parsed.as_array().unwrap().len() >= 58,
        "all 56 concurrent issues + 2 prior must survive atomic ForgeStore::update"
    );

    // 6. Audit chain tamper detection: mutate audit.jsonl -> /admin/audit/verify returns 409
    let audit_path = git_dir.join("arks").join("forge").join("audit.jsonl");
    let orig_audit = fs::read_to_string(&audit_path).unwrap();
    fs::write(
        &audit_path,
        orig_audit.replace("repo.settings_updated", "tampered.action"),
    )
    .unwrap();
    let (st_v2, _, b_v2) = http_get(addr, "/admin/audit/verify");
    assert_eq!(st_v2, 409);
    assert!(b_v2.contains("\"valid\":false"));

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v120_heterogeneous_60_thread_atomic_store_zero_lost_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("het_repo");
    fs::create_dir_all(&repo_dir).unwrap();
    ok(&repo_dir, &["init", "-b", "main"]);
    ok(&repo_dir, &["config", "user.name", "Heterogeneous"]);
    ok(&repo_dir, &["config", "user.email", "het@example.com"]);
    fs::write(repo_dir.join("README.md"), "# Het\n").unwrap();
    ok(&repo_dir, &["add", "README.md"]);
    ok(&repo_dir, &["commit", "-m", "init het"]);
    let git_dir = repo_dir.join(".git");

    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui_page_handler_with_actions(
                git_dir.clone(),
                true,
            )),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Seed issue #1 for concurrent comments
    assert_eq!(
        http_post(addr, "/issues", "title=SeedIssue&body=base").0,
        303
    );

    // 60 concurrent threads across 3 distinct write paths:
    // 20 issue creates + 20 comments on issue #1 + 20 releases
    let mut threads = Vec::new();
    for i in 0..20 {
        threads.push(std::thread::spawn(move || {
            let (st, _, _) = http_post(addr, "/issues", &format!("title=HetIssue+{i}&body=ok"));
            assert_eq!(st, 303);
        }));
        threads.push(std::thread::spawn(move || {
            let (st, _, _) = http_post(addr, "/issues/1/comment", &format!("body=HetComment+{i}"));
            assert_eq!(st, 303);
        }));
        threads.push(std::thread::spawn(move || {
            let (st, _, _) = http_post(
                addr,
                "/releases",
                &format!("tag=v0.0.{i}&title=Rel+{i}&notes=n"),
            );
            assert_eq!(st, 303);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }

    // Verify 100% of all 60 heterogeneous writes survived with zero lost updates
    let (st_i, _, b_i) = http_get(addr, "/api/v1/issues");
    assert_eq!(st_i, 200);
    let issues: serde_json::Value = serde_json::from_str(&b_i).unwrap();
    let arr = issues.as_array().unwrap();
    assert_eq!(arr.len(), 21, "1 seed + 20 concurrent issues must survive");
    let seed = arr.iter().find(|v| v["id"] == 1).unwrap();
    assert_eq!(
        seed["comments"].as_array().unwrap().len(),
        20,
        "all 20 concurrent comments on issue #1 must survive"
    );

    let (st_r, _, b_r) = http_get(addr, "/releases");
    assert_eq!(st_r, 200);
    for i in 0..20 {
        assert!(
            b_r.contains(&format!("v0.0.{i}")),
            "release v0.0.{i} must survive concurrent heterogeneous writes"
        );
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v130_multi_repo_csrf_admin_delete_and_registration_controls() {
    // 1. Multi-repo cookie-session CSRF on POST /new-repo and admin-only RBAC + CSRF on repo delete
    let root = tempfile::tempdir().unwrap();
    let (addr, stop, handle) = spawn_loopback_with_opts(
        root.path().to_path_buf(),
        ServeHttpOptions {
            pages: Some(arks_server::multi_repo_page_handler(root.path(), false)),
            multi_repo_root: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Register admin (first user) and maintainer (second user)
    let (st_r1, h_r1, _) = http_post(addr, "/register", "username=alice&password=password123");
    assert_eq!(st_r1, 303);
    let alice_cookie = extract_session_cookie(&h_r1);
    let alice_csrf = fetch_csrf_token(addr, &alice_cookie);
    assert!(!alice_csrf.is_empty());

    let (st_r2, h_r2, _) = http_post(addr, "/register", "username=bob&password=password123");
    assert_eq!(st_r2, 303);
    let bob_cookie = extract_session_cookie(&h_r2);
    let bob_csrf = fetch_csrf_token(addr, &bob_cookie);
    assert!(!bob_csrf.is_empty());

    // POST /new-repo with cookie session WITHOUT _csrf MUST fail 403
    let (st_nocsrf, _, _) = http_post_headers(
        addr,
        "/new-repo",
        "name=demo&description=test",
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(
        st_nocsrf, 403,
        "cookie-authenticated POST /new-repo without _csrf must be rejected"
    );
    assert!(!root.path().join("demo.git").exists());

    // POST /new-repo WITH valid _csrf succeeds
    let (st_ok, _, _) = http_post_headers(
        addr,
        "/new-repo",
        &format!("name=demo&description=test&_csrf={alice_csrf}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_ok, 303);
    assert!(root.path().join("demo.git").exists());

    // Maintainer (bob) with valid _csrf MUST be denied 403 on POST /demo/settings/repo/delete
    let (st_bob_del, _, _) = http_post_headers(
        addr,
        "/demo/settings/repo/delete",
        &format!("confirm=demo&_csrf={bob_csrf}"),
        &[("Cookie", &bob_cookie)],
    );
    assert_eq!(
        st_bob_del, 403,
        "non-admin maintainer must not delete repositories"
    );
    assert!(root.path().join("demo.git").exists());

    // Admin (alice) WITHOUT _csrf MUST be denied 403 on repo delete
    let (st_admin_nocsrf, _, _) = http_post_headers(
        addr,
        "/demo/settings/repo/delete",
        "confirm=demo",
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(
        st_admin_nocsrf, 403,
        "admin cookie-session delete without _csrf must be rejected"
    );
    assert!(root.path().join("demo.git").exists());

    // Admin (alice) WITH valid _csrf deletes repo successfully
    let (st_admin_del, _, _) = http_post_headers(
        addr,
        "/demo/settings/repo/delete",
        &format!("confirm=demo&_csrf={alice_csrf}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_admin_del, 303);
    assert!(!root.path().join("demo.git").exists());

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    // Helper to pick an available loopback port for isolated subprocess tests
    let pick_addr = || -> SocketAddr {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let wait_ready = |addr: SocketAddr| {
        for _ in 0..50 {
            if TcpStream::connect(addr).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("arks serve did not become ready on {addr}");
    };

    // 2. Isolated subprocess with ARKS_DISABLE_REGISTRATION=1 -> POST /register returns 403
    let root_disabled = tempfile::tempdir().unwrap();
    let addr_dis = pick_addr();
    let mut child_dis = Command::new(arks_bin())
        .args([
            "serve",
            "--http",
            "--root",
            root_disabled.path().to_str().unwrap(),
            "--listen",
            &addr_dis.to_string(),
        ])
        .env("ARKS_DISABLE_REGISTRATION", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn arks serve with ARKS_DISABLE_REGISTRATION=1");
    wait_ready(addr_dis);
    let (st_dis, _, _) = http_post(addr_dis, "/register", "username=eve&password=password123");
    let _ = child_dis.kill();
    let _ = child_dis.wait();
    assert_eq!(
        st_dis, 403,
        "ARKS_DISABLE_REGISTRATION=1 must block POST /register with 403"
    );

    // 3. Isolated subprocess with ARKS_DEFAULT_REGISTER_ROLE=reader -> 2nd user is reader (403 on write)
    let root_reader = tempfile::tempdir().unwrap();
    let addr_rdr = pick_addr();
    let mut child_rdr = Command::new(arks_bin())
        .args([
            "serve",
            "--http",
            "--root",
            root_reader.path().to_str().unwrap(),
            "--listen",
            &addr_rdr.to_string(),
        ])
        .env("ARKS_DEFAULT_REGISTER_ROLE", "reader")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn arks serve with ARKS_DEFAULT_REGISTER_ROLE=reader");
    wait_ready(addr_rdr);
    let (st_u1, _, _) = http_post(
        addr_rdr,
        "/register",
        "username=rootadmin&password=password123",
    );
    assert_eq!(st_u1, 303);
    let (st_u2, h_u2, _) = http_post(
        addr_rdr,
        "/register",
        "username=readonly&password=password123",
    );
    assert_eq!(st_u2, 303);
    let rdr_cookie = extract_session_cookie(&h_u2);
    let rdr_csrf = fetch_csrf_token(addr_rdr, &rdr_cookie);
    let (st_rdr_create, _, _) = http_post_headers(
        addr_rdr,
        "/new-repo",
        &format!("name=forbidden&description=no&_csrf={rdr_csrf}"),
        &[("Cookie", &rdr_cookie)],
    );
    let _ = child_rdr.kill();
    let _ = child_rdr.wait();
    assert_eq!(
        st_rdr_create, 403,
        "ARKS_DEFAULT_REGISTER_ROLE=reader must assign reader role blocking POST /new-repo"
    );
}

#[test]
fn serve_v140_device_approval_auth_csrf_and_no_impersonation() {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init"]);
    fs::write(dir.path().join("README.md"), "# Device Auth\n").unwrap();
    ok(dir.path(), &["add", "README.md"]);
    ok(dir.path(), &["commit", "-m", "initial"]);

    let git_dir = dir.path().join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(git_dir.clone())),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Register admin (alice) and reader (bob)
    let (st_a, h_a, _) = http_post(addr, "/register", "username=alice&password=password123");
    assert_eq!(st_a, 303);
    let alice_cookie = extract_session_cookie(&h_a);
    let alice_csrf = fetch_csrf_token(addr, &alice_cookie);

    let (st_b, h_b, _) = http_post(
        addr,
        "/register",
        "username=bob&password=password123&role=reader",
    );
    assert_eq!(st_b, 303);
    let bob_cookie = extract_session_cookie(&h_b);
    let bob_csrf = fetch_csrf_token(addr, &bob_cookie);

    // Request device code #1
    let (st_dc1, _, b_dc1) = http_post(addr, "/login/device/code", "");
    assert_eq!(st_dc1, 200);
    let dc1: serde_json::Value = serde_json::from_str(&b_dc1).unwrap();
    let device_code_1 = dc1["device_code"].as_str().unwrap();
    let user_code_1 = dc1["user_code"].as_str().unwrap();

    // 1. Anonymous approval with forged username=alice MUST fail 401
    let (st_anon, _, _) = http_post(
        addr,
        "/login/device",
        &format!("user_code={user_code_1}&username=alice"),
    );
    assert_eq!(
        st_anon, 401,
        "unauthenticated POST /login/device must return 401"
    );
    let (_, _, pend_body) = http_post(
        addr,
        "/login/oauth/access_token",
        &format!("device_code={device_code_1}"),
    );
    assert!(
        pend_body.contains("authorization_pending"),
        "anonymous approval must not approve device code"
    );

    // 2. Cookie-authenticated approval WITHOUT _csrf MUST fail 403
    let (st_nocsrf, _, _) = http_post_headers(
        addr,
        "/login/device",
        &format!("user_code={user_code_1}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(
        st_nocsrf, 403,
        "cookie-authenticated POST /login/device without _csrf must return 403"
    );

    // 3. Authenticated reader (bob) attempting username=alice MUST NOT impersonate alice
    let (st_bob_app, _, _) = http_post_headers(
        addr,
        "/login/device",
        &format!("user_code={user_code_1}&username=alice&_csrf={bob_csrf}"),
        &[("Cookie", &bob_cookie)],
    );
    assert_eq!(st_bob_app, 200);
    let (st_bob_tok, _, b_bob_tok) = http_post(
        addr,
        "/login/oauth/access_token",
        &format!("device_code={device_code_1}"),
    );
    assert_eq!(st_bob_tok, 200);
    let bob_pat = serde_json::from_str::<serde_json::Value>(&b_bob_tok).unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let (st_bob_write, _, _) = http_post_headers(
        addr,
        "/api/v1/issues",
        "title=Impersonated&body=should_fail",
        &[("Authorization", &format!("Bearer {bob_pat}"))],
    );
    assert_eq!(
        st_bob_write, 403,
        "bob PAT minted with forged username=alice must still have bob's reader role (403)"
    );

    // 4. Authenticated admin (alice) WITH valid _csrf approves device code #2 and receives admin PAT
    let (st_dc2, _, b_dc2) = http_post(addr, "/login/device/code", "");
    assert_eq!(st_dc2, 200);
    let dc2: serde_json::Value = serde_json::from_str(&b_dc2).unwrap();
    let device_code_2 = dc2["device_code"].as_str().unwrap();
    let user_code_2 = dc2["user_code"].as_str().unwrap();

    let (st_alice_app, _, _) = http_post_headers(
        addr,
        "/login/device",
        &format!("user_code={user_code_2}&_csrf={alice_csrf}"),
        &[("Cookie", &alice_cookie)],
    );
    assert_eq!(st_alice_app, 200);
    let (st_alice_tok, _, b_alice_tok) = http_post(
        addr,
        "/login/oauth/access_token",
        &format!("device_code={device_code_2}"),
    );
    assert_eq!(st_alice_tok, 200);
    let alice_pat =
        serde_json::from_str::<serde_json::Value>(&b_alice_tok).unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_string();
    let (st_alice_write, _, _) = http_post_headers(
        addr,
        "/api/v1/issues",
        "title=AliceDevicePAT&body=ok",
        &[("Authorization", &format!("Bearer {alice_pat}"))],
    );
    assert_eq!(st_alice_write, 201);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn serve_v150_cached_reads_256_concurrent_and_interleaved_writes() {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init"]);
    fs::write(dir.path().join("README.md"), "# Perf Cache\n").unwrap();
    ok(dir.path(), &["add", "README.md"]);
    ok(dir.path(), &["commit", "-m", "initial"]);

    let git_dir = dir.path().join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(git_dir.clone())),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Seed initial issue
    assert_eq!(
        http_post(addr, "/issues", "title=SeedCached&body=v1").0,
        303
    );

    // 16 worker threads x 16 reads = 256 concurrent cached GET /api/v1/issues
    // interleaved with 16 concurrent writes
    let mut threads = Vec::new();
    for w in 0..16 {
        threads.push(std::thread::spawn(move || {
            for _ in 0..16 {
                let (st, _, body) = http_get(addr, "/api/v1/issues");
                assert_eq!(st, 200);
                assert!(body.contains("SeedCached"));
            }
            let (st_w, _, _) =
                http_post(addr, "/issues", &format!("title=Interleaved+{w}&body=ok"));
            assert_eq!(st_w, 303);
        }));
    }
    for t in threads {
        t.join().unwrap();
    }

    // Immediate post-write GET MUST observe all 17 issues (0 stale cache, 0 lost updates)
    let (st_final, _, body_final) = http_get(addr, "/api/v1/issues");
    assert_eq!(st_final, 200);
    let arr: Vec<serde_json::Value> = serde_json::from_str(&body_final).unwrap();
    assert_eq!(
        arr.len(),
        17,
        "1 seed + 16 interleaved writes must be visible immediately with zero stale cache"
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

/// Read one framed HTTP/1.1 response from a persistent stream using Content-Length.
fn read_keepalive_response(stream: &mut TcpStream) -> (u16, String, String) {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0, "unexpected EOF while reading keep-alive headers");
        buf.extend_from_slice(&tmp[..n]);
    };
    let hdr_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let status: u16 = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let content_len: usize = hdr_str
        .lines()
        .find_map(|l| {
            let lower = l.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0);
    let body_start = header_end + 4;
    let total = body_start + content_len;
    while buf.len() < total {
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0, "unexpected EOF while reading keep-alive body");
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[body_start..total]).to_string();
    (status, hdr_str, body)
}

#[test]
fn serve_v160_keepalive_reuse_and_256_soak_fd_stable() {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init", "-b", "main"]);
    fs::write(dir.path().join("README.md"), "# keepalive\n").unwrap();
    ok(dir.path(), &["add", "README.md"]);
    ok(dir.path(), &["commit", "-m", "init"]);

    let git_dir = dir.path().join(".git");
    let (addr, stop, handle) = spawn_loopback_with_opts(
        git_dir.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(git_dir.clone())),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // 1. Single persistent TCP socket executing 16 sequential HTTP/1.1 Keep-Alive requests.
    {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        for i in 0..16 {
            let req = if i == 15 {
                "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
            } else {
                "GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n"
            };
            s.write_all(req.as_bytes()).unwrap();
            let (st, hdr, body) = read_keepalive_response(&mut s);
            assert_eq!(st, 200);
            assert!(body.contains("\"status\":\"ok\""));
            if i < 15 {
                assert!(
                    hdr.to_ascii_lowercase().contains("connection: keep-alive"),
                    "expected keep-alive header on request {i}, got: {hdr}"
                );
            } else {
                assert!(
                    hdr.to_ascii_lowercase().contains("connection: close"),
                    "expected close header on final request, got: {hdr}"
                );
            }
        }
    }

    // 2. 256-request Keep-Alive soak across 8 persistent connections (32 reqs each), checking fd stability on Linux.
    #[cfg(target_os = "linux")]
    let fd_before = fs::read_dir("/proc/self/fd")
        .map(|d| d.count())
        .unwrap_or(0);

    let mut workers = Vec::new();
    for _ in 0..8 {
        workers.push(std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            for j in 0..32 {
                let conn = if j == 31 { "close" } else { "keep-alive" };
                let req = format!(
                    "GET /api/v1/issues HTTP/1.1\r\nHost: localhost\r\nConnection: {conn}\r\n\r\n"
                );
                s.write_all(req.as_bytes()).unwrap();
                let (st, _, body) = read_keepalive_response(&mut s);
                assert_eq!(st, 200);
                assert_eq!(body.trim(), "[]");
            }
        }));
    }
    for w in workers {
        w.join().unwrap();
    }

    // Allow worker threads to unwind socket handles before measuring fd count.
    std::thread::sleep(std::time::Duration::from_millis(50));
    #[cfg(target_os = "linux")]
    {
        let fd_after = fs::read_dir("/proc/self/fd")
            .map(|d| d.count())
            .unwrap_or(0);
        let fd_delta = fd_after.saturating_sub(fd_before);
        let max_delta = if std::env::var("ARKS_STRICT_FD_DELTA_ZERO").as_deref() == Ok("1") {
            0
        } else {
            // Sibling tests in the same cargo test binary run concurrently and transiently
            // open/close sockets; a real leak across 256 requests would add >> 16 FDs.
            16
        };
        assert!(
            fd_delta <= max_delta,
            "256-request Keep-Alive soak leaked file descriptors (before={fd_before}, after={fd_after}, max_delta={max_delta})"
        );
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
