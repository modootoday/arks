//! Integration tests for `arks gitk`: argv parsing (`--version`, `-h`,
//! `gitk(1)` filters and `-S` pickaxe), non-TTY scripted navigation,
//! forced-TTY 3-pane key-byte driving (`ARKS_GITK_TERMINAL=force`), and
//! `--web` local loopback HTTP/SVG/JSON responses.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn arks(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("ARKS_GITK_TERMINAL")
        .env_remove("ARKS_GITK_WEB_MAX_REQUESTS");
    c
}

fn run(dir: &Path, args: &[&str], stdin: &[u8], envs: &[(&str, &str)]) -> Output {
    let mut c = arks(dir);
    c.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        c.env(k, v);
    }
    let mut child = c.spawn().expect("spawn arks");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let o = run(dir, args, b"", &[]);
    assert!(o.status.success(), "{args:?}: {o:?}");
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn init_history_repo(root: &Path) -> PathBuf {
    let d = root.join("repo");
    std::fs::create_dir_all(&d).unwrap();
    ok(&d, &["init", "-q", "-b", "main"]);
    std::fs::write(d.join("a.txt"), "base one\n").unwrap();
    ok(&d, &["add", "a.txt"]);
    ok(&d, &["commit", "-q", "-m", "initial import"]);

    ok(&d, &["checkout", "-q", "-b", "feat"]);
    std::fs::write(d.join("b.txt"), "feature needle token\n").unwrap();
    ok(&d, &["add", "b.txt"]);
    let mut c = arks(&d);
    c.args(["commit", "-q", "-m", "add feat needle"])
        .env("GIT_AUTHOR_NAME", "Bob Dev")
        .env("GIT_AUTHOR_EMAIL", "bob@example.com")
        .env("GIT_AUTHOR_DATE", "1700000100 +0000")
        .env("GIT_COMMITTER_DATE", "1700000100 +0000");
    assert!(c.status().unwrap().success());

    ok(&d, &["checkout", "-q", "main"]);
    std::fs::write(d.join("a.txt"), "base one\nmainline edit\n").unwrap();
    ok(&d, &["add", "a.txt"]);
    ok(&d, &["commit", "-q", "-m", "main hotfix"]);

    ok(&d, &["merge", "-q", "--no-ff", "-m", "merge feat", "feat"]);
    ok(&d, &["tag", "v1.0", "HEAD~1"]);
    d
}

fn http_get(host_port: &str, path: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(host_port).expect("connect loopback gitk web");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status_line = head.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (code, head.to_string(), body.to_string())
}

#[test]
fn gitk_version_help_and_usage_errors() {
    let t = tempfile::tempdir().unwrap();
    let ver = run(t.path(), &["gitk", "--version"], b"", &[]);
    assert!(ver.status.success(), "{ver:?}");
    assert_eq!(
        String::from_utf8_lossy(&ver.stdout),
        format!("arks gitk version {}\n", env!("CARGO_PKG_VERSION"))
    );

    for help_flag in ["-h", "--help"] {
        let h = run(t.path(), &["gitk", help_flag], b"", &[]);
        assert!(h.status.success(), "{help_flag}: {h:?}");
        let out = String::from_utf8_lossy(&h.stdout);
        assert!(out.contains("usage: gitk"), "{out}");
        assert!(out.contains("--web"), "{out}");
        assert!(out.contains("--select-commit"), "{out}");
    }

    for bad in [
        &["gitk", "--no-such-gitk-flag"][..],
        &["gitk", "--port=bad"],
    ] {
        let o = run(t.path(), bad, b"", &[]);
        assert_eq!(o.status.code(), Some(129), "{bad:?}: {o:?}");
    }
}

#[test]
fn gitk_filters_pickaxe_and_scripted_navigation() {
    let t = tempfile::tempdir().unwrap();
    let d = init_history_repo(t.path());

    // Scripted commands: list, next, files, diff, search, quit.
    let o = run(
        &d,
        &["gitk", "--all"],
        b"list\nnext\nfiles\ndiff b.txt\nsearch hotfix\nquit\n",
        &[],
    );
    assert!(o.status.success(), "{o:?}");
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("merge feat"), "{out}");
    assert!(out.contains("v1.0"), "{out}");
    assert!(out.contains("b.txt"), "{out}");
    assert!(out.contains("+feature needle token"), "{out}");
    assert!(out.contains("match "), "{out}");

    // Filter options: -S pickaxe, --author, --grep, --max-count, --merges, --no-merges, -- path.
    let pick = ok(&d, &["gitk", "--all", "-S", "needle"]);
    assert!(pick.contains("add feat needle"), "{pick}");
    assert!(!pick.contains("initial import"), "{pick}");

    let auth = ok(&d, &["gitk", "--all", "--author=Bob"]);
    assert!(auth.contains("add feat needle"), "{auth}");
    assert!(!auth.contains("main hotfix"), "{auth}");

    let merges = ok(&d, &["gitk", "--all", "--merges"]);
    assert!(merges.contains("merge feat"), "{merges}");
    assert!(!merges.contains("initial import"), "{merges}");

    let no_merges = ok(&d, &["gitk", "--no-merges", "--max-count=1"]);
    assert_eq!(no_merges.lines().count(), 1, "{no_merges}");

    let path_filtered = ok(&d, &["gitk", "--branches", "--tags", "--", "b.txt"]);
    assert!(
        path_filtered.contains("b.txt") || path_filtered.contains("feat"),
        "{path_filtered}"
    );

    // Unborn repository starts cleanly without error.
    let empty = t.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    ok(&empty, &["init", "-q"]);
    let eo = run(&empty, &["gitk"], b"list\nquit\n", &[]);
    assert!(eo.status.success(), "{eo:?}");
}

#[test]
fn gitk_forced_tty_drives_3pane_tui() {
    let t = tempfile::tempdir().unwrap();
    let d = init_history_repo(t.path());
    let force = [("ARKS_GITK_TERMINAL", "force")];

    // Move down (`j`), search (`/hotfix\r`), cycle panes (`\t`), select file (`\r`), quit (`q`).
    let o = run(&d, &["gitk", "--all"], b"j/hotfix\r\t\rq", &force);
    assert!(o.status.success(), "{o:?}");
    let screen = String::from_utf8_lossy(&o.stdout);
    assert!(screen.contains("arks gitk"), "{screen}");
    assert!(screen.contains("main hotfix"), "{screen}");
    assert!(screen.contains("Files ("), "{screen}");
    assert!(
        screen.contains("\x1b[?1049h"),
        "expected alternate screen entry"
    );
    assert!(
        screen.contains("\x1b[?1049l"),
        "expected alternate screen exit"
    );
}

#[test]
fn gitk_web_serves_csp_html_svg_and_json_over_loopback() {
    let t = tempfile::tempdir().unwrap();
    let d = init_history_repo(t.path());
    let head_oid = ok(&d, &["rev-parse", "HEAD~1"]).trim().to_string();

    let mut c = arks(&d);
    c.args(["gitk", "--web", "--port", "0", "--no-browser", "--all"])
        .env("ARKS_GITK_WEB_MAX_REQUESTS", "7")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn arks gitk --web");
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read Listening line");
    assert!(line.starts_with("Listening on http://127.0.0.1:"), "{line}");
    let url = line.trim_start_matches("Listening on ").trim();
    let host_port = url.trim_start_matches("http://").trim_end_matches('/');

    let (code, hdr, body) = http_get(host_port, "/");
    assert_eq!(code, 200, "{hdr}");
    assert!(hdr.contains("Content-Security-Policy:"), "{hdr}");
    assert!(body.contains("<svg"), "{body}");
    assert!(body.contains("/app.js"), "{body}");

    let (code, _, css) = http_get(host_port, "/app.css");
    assert_eq!(code, 200);
    assert!(!css.is_empty());

    let (code, _, js) = http_get(host_port, "/app.js");
    assert_eq!(code, 200);
    assert!(js.contains("/api/commits"), "{js}");

    let (code, hdr, svg) = http_get(host_port, "/graph.svg");
    assert_eq!(code, 200);
    assert!(hdr.to_ascii_lowercase().contains("image/svg+xml"), "{hdr}");
    assert!(svg.contains("<svg"), "{svg}");

    let (code, _, commits_json) = http_get(host_port, "/api/commits?q=needle");
    assert_eq!(code, 200);
    assert!(commits_json.contains("add feat needle"), "{commits_json}");

    let (code, _, detail_json) = http_get(host_port, &format!("/api/commit/{head_oid}"));
    assert_eq!(code, 200);
    assert!(detail_json.contains("main hotfix"), "{detail_json}");
    assert!(detail_json.contains("diff_lines"), "{detail_json}");

    let (code, _, _) = http_get(host_port, "/does-not-exist");
    assert_eq!(code, 404);

    let status = child.wait().expect("wait web child");
    assert!(status.success(), "{status:?}");
}
