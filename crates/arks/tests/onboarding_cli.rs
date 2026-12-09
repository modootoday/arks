//! Integration tests for Wave 1 onboarding & IDE compatibility (A1/A2):
//! `git` personality `--version`, clean `--help`, `arks completion`, `arks shim`, `arks doctor`.

use std::process::Command;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

#[test]
fn git_personality_version_reports_ide_compatible_semver_and_clean_help() {
    let git_ver = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "git")
        .arg("--version")
        .output()
        .expect("spawn arks");
    assert!(git_ver.status.success());
    let s = String::from_utf8_lossy(&git_ver.stdout);
    assert!(
        s.starts_with("git version 2.39.5.arks."),
        "expected IDE-compatible git version, got: {s}"
    );

    let arks_ver = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .arg("--version")
        .output()
        .expect("spawn arks");
    assert!(arks_ver.status.success());
    assert!(String::from_utf8_lossy(&arks_ver.stdout).starts_with("arks version "));

    let help = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .arg("--help")
        .output()
        .expect("spawn arks");
    assert!(help.status.success());
    let h = String::from_utf8_lossy(&help.stdout);
    assert!(h.contains("completion"));
    assert!(h.contains("doctor"));
    assert!(!h.contains("Wave L+H+Pa"));
    assert!(!h.contains("[[sot:"));
}

#[test]
fn completion_shim_and_doctor_work_end_to_end() {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = Command::new(arks_bin())
            .env("ARKS_PERSONALITY", "arks")
            .args(["completion", shell])
            .output()
            .expect("completion");
        assert!(out.status.success(), "completion {shell} failed");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("arks"), "completion {shell} empty: {text}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let shim_dir = tmp.path().join("bin");
    let inst = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["shim", "install", "--dir", shim_dir.to_str().unwrap()])
        .output()
        .expect("shim install");
    assert!(
        inst.status.success(),
        "shim install failed: {}",
        String::from_utf8_lossy(&inst.stderr)
    );

    let status = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["shim", "status", "--dir", shim_dir.to_str().unwrap()])
        .output()
        .expect("shim status");
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("installed"));

    let uninst = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["shim", "uninstall", "--dir", shim_dir.to_str().unwrap()])
        .output()
        .expect("shim uninstall");
    assert!(uninst.status.success());

    let doc = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["doctor", "--json"])
        .output()
        .expect("doctor");
    assert!(doc.status.success());
    let j = String::from_utf8_lossy(&doc.stdout);
    assert!(j.contains("\"git_compat_version\": \"2.39.5.arks."));
}

#[test]
fn fuzzy_typo_and_migrate_cli() {
    // 1. Typo suggestion on unknown command
    let typo = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["comit"])
        .output()
        .expect("typo");
    assert!(!typo.status.success());
    let stderr = String::from_utf8_lossy(&typo.stderr);
    assert!(
        stderr.contains("commit"),
        "expected fuzzy suggestion for `comit` -> `commit`, got: {stderr}"
    );

    // 2. `arks migrate --from <json> --to <repo>`
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("migrated");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let init = Command::new(arks_bin())
        .current_dir(&repo_dir)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    assert!(init.status.success());

    let export_path = tmp.path().join("export.json");
    std::fs::write(
        &export_path,
        r#"{"issues":[{"title":"Migrated Bug","body":"From GitHub","labels":["bug"]}],"releases":[{"tag":"v1.0.0","title":"Initial","notes":"Migrated release"}],"wiki_pages":[{"slug":"home","title":"Home","body":"Welcome"}]}"#,
    )
    .unwrap();
    let mig = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "migrate",
            "--from",
            export_path.to_str().unwrap(),
            "--to",
            repo_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        mig.status.success(),
        "migrate failed: {}",
        String::from_utf8_lossy(&mig.stderr)
    );
    let out = String::from_utf8_lossy(&mig.stdout);
    assert!(out.contains("issues=1, releases=1, wiki_pages=1"));
    let store_raw = std::fs::read_to_string(
        repo_dir
            .join(".git")
            .join("arks")
            .join("forge")
            .join("store.json"),
    )
    .unwrap();
    assert!(store_raw.contains("Migrated Bug"));
}

#[test]
fn diff_respects_arks_color_and_no_color() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let init = Command::new(arks_bin())
        .current_dir(repo)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    assert!(init.status.success());
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    assert!(
        Command::new(arks_bin())
            .current_dir(repo)
            .args(["add", "a.txt"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(arks_bin())
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(["commit", "-m", "init"])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(repo.join("a.txt"), "hello\nworld\n").unwrap();

    let colored = Command::new(arks_bin())
        .current_dir(repo)
        .env("ARKS_COLOR", "always")
        .env_remove("NO_COLOR")
        .args(["diff"])
        .output()
        .unwrap();
    assert!(colored.status.success());
    let colored_out = String::from_utf8_lossy(&colored.stdout);
    assert!(
        colored_out.contains("\x1b["),
        "ARKS_COLOR=always must emit ANSI escape codes: {colored_out:?}"
    );

    let no_color = Command::new(arks_bin())
        .current_dir(repo)
        .env("ARKS_COLOR", "always")
        .env("NO_COLOR", "1")
        .args(["diff"])
        .output()
        .unwrap();
    assert!(no_color.status.success());
    let plain_out = String::from_utf8_lossy(&no_color.stdout);
    assert!(
        !plain_out.contains("\x1b["),
        "NO_COLOR=1 must suppress ANSI escape codes: {plain_out:?}"
    );

    let st_colored = Command::new(arks_bin())
        .current_dir(repo)
        .env("ARKS_COLOR", "always")
        .env_remove("NO_COLOR")
        .args(["status"])
        .output()
        .unwrap();
    assert!(st_colored.status.success());
    assert!(
        String::from_utf8_lossy(&st_colored.stdout).contains("\x1b[31m"),
        "ARKS_COLOR=always must colorize arks status"
    );

    let log_colored = Command::new(arks_bin())
        .current_dir(repo)
        .env("ARKS_COLOR", "always")
        .env_remove("NO_COLOR")
        .args(["log", "-n", "1"])
        .output()
        .unwrap();
    assert!(log_colored.status.success());
    assert!(
        String::from_utf8_lossy(&log_colored.stdout).contains("\x1b[33mcommit "),
        "ARKS_COLOR=always must colorize arks log commit header"
    );
    let log_plain = Command::new(arks_bin())
        .current_dir(repo)
        .env("ARKS_COLOR", "always")
        .env("NO_COLOR", "1")
        .args(["log", "-n", "1"])
        .output()
        .unwrap();
    assert!(log_plain.status.success());
    assert!(
        !String::from_utf8_lossy(&log_plain.stdout).contains("\x1b["),
        "NO_COLOR=1 must suppress ANSI in arks log"
    );
}

#[test]
fn completion_install_is_idempotent_and_doctor_fix_and_migrate_from_url_work() {
    use std::io::{Read, Write};
    let dir = tempfile::tempdir().unwrap();

    // 1. completion --install --dest
    let rc_file = dir.path().join("test.bashrc");
    let c1 = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "completion",
            "bash",
            "--install",
            "--dest",
            rc_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(c1.status.success());
    let rc_content = std::fs::read_to_string(&rc_file).unwrap();
    assert!(rc_content.contains("# >>> arks completion >>>"));
    let c2 = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "completion",
            "bash",
            "--install",
            "--dest",
            rc_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(c2.status.success());
    assert!(String::from_utf8_lossy(&c2.stdout).contains("already installed"));

    // 2. doctor --fix --self-host + migrate --from-url against live loopback HTTP fixture
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = std::thread::spawn(move || {
        for _ in 0..2 {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = conn.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let body = if req.starts_with("GET /healthz") {
                r#"{"status":"ok"}"#
            } else {
                r#"[{"title":"Remote URL Issue","body":"migrated via http","state":"open"}]"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = conn.write_all(resp.as_bytes());
        }
    });

    let shim_dir = dir.path().join("shims");
    let doc = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .env("ARKS_SHIM_DIR", &shim_dir)
        .args(["doctor", "--fix", "--self-host", &format!("http://{addr}")])
        .output()
        .unwrap();
    assert!(doc.status.success());
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains("self-host:       reachable"),
        "out={doc_out}"
    );
    assert!(
        doc_out.contains("auto-fix:        shims refreshed"),
        "out={doc_out}"
    );

    let repo_dir = dir.path().join("url-mig");
    std::fs::create_dir_all(&repo_dir).unwrap();
    assert!(
        Command::new(arks_bin())
            .current_dir(&repo_dir)
            .args(["init", "-b", "main"])
            .status()
            .unwrap()
            .success()
    );
    let mig = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "migrate",
            "--from-url",
            &format!("http://{addr}/repos/acme/app/issues"),
            "--to",
            repo_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        mig.status.success(),
        "migrate --from-url failed: {}",
        String::from_utf8_lossy(&mig.stderr)
    );
    let store_raw = std::fs::read_to_string(
        repo_dir
            .join(".git")
            .join("arks")
            .join("forge")
            .join("store.json"),
    )
    .unwrap();
    assert!(store_raw.contains("Remote URL Issue"));
    let _ = srv.join();
}

#[test]
fn migrate_preserves_legacy_v1_arks_forge_store_without_shadowing() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("legacy-v1");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let init = Command::new(arks_bin())
        .current_dir(&repo_dir)
        .args(["init", "-b", "main"])
        .output()
        .unwrap();
    assert!(init.status.success());

    // Seed GA v1.x `arks-forge/store.json` AND an empty canonical `arks/forge/` dir
    // (simulating audit/artifact dir creation without `store.json`).
    let legacy_dir = repo_dir.join(".git").join("arks-forge");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_store = legacy_dir.join("store.json");
    std::fs::write(
        &legacy_store,
        r#"{"next_id":2,"issues":[{"id":1,"title":"Legacy V1 Issue","body":"keep me","state":"open","author":"v1","created_at":1700000000,"labels":[],"assignee":null,"comments":[]}],"custom_marker":"preserve-me"}"#,
    )
    .unwrap();
    let canonical_dir = repo_dir.join(".git").join("arks").join("forge");
    std::fs::create_dir_all(&canonical_dir).unwrap();

    let export_path = tmp.path().join("export.json");
    std::fs::write(
        &export_path,
        r#"{"issues":[{"title":"Migrated V2 Issue","body":"imported","labels":["v2"]}]}"#,
    )
    .unwrap();

    let mig = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "migrate",
            "--from",
            export_path.to_str().unwrap(),
            "--to",
            repo_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        mig.status.success(),
        "migrate on legacy v1 repo failed: {}",
        String::from_utf8_lossy(&mig.stderr)
    );

    assert!(
        !canonical_dir.join("store.json").exists(),
        "arks migrate MUST NOT shadow GA v1.x arks-forge/store.json with a new arks/forge/store.json"
    );
    let updated_raw = std::fs::read_to_string(&legacy_store).unwrap();
    let updated: serde_json::Value = serde_json::from_str(&updated_raw).unwrap();
    assert_eq!(updated["custom_marker"], "preserve-me");
    let issues = updated["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0]["title"], "Legacy V1 Issue");
    assert_eq!(issues[1]["title"], "Migrated V2 Issue");
}

#[test]
fn shim_only_doctor_readiness_and_concise_lease_list() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("dogfood-repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    assert!(
        Command::new(arks_bin())
            .current_dir(&repo_dir)
            .args(["init", "-b", "v1.0"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new(arks_bin())
            .current_dir(&repo_dir)
            .args([
                "remote",
                "add",
                "origin",
                "https://user:topsecret@github.com/modootoday/arks.git",
            ])
            .status()
            .unwrap()
            .success()
    );

    // 1. Selective shim install `--only git` installs only git, not gh.
    let shim_dir = tmp.path().join("only-git-shims");
    let inst = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args([
            "shim",
            "install",
            "--only",
            "git",
            "--dir",
            shim_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "shim install --only git failed: {}",
        String::from_utf8_lossy(&inst.stderr)
    );
    let git_name = if cfg!(windows) { "git.exe" } else { "git" };
    let gh_name = if cfg!(windows) { "gh.exe" } else { "gh" };
    assert!(shim_dir.join(git_name).exists());
    assert!(!shim_dir.join(gh_name).exists());

    // Invalid --only value fails closed with usage exit code.
    let bad = Command::new(arks_bin())
        .env("ARKS_PERSONALITY", "arks")
        .args(["shim", "install", "--only", "invalid"])
        .output()
        .unwrap();
    assert!(!bad.status.success());

    // 2. `doctor --json` reports shims/PATH precedence and redacted remote readiness.
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let mut joined_paths = vec![shim_dir.clone()];
    joined_paths.extend(std::env::split_paths(&orig_path));
    let new_path = std::env::join_paths(joined_paths).unwrap();
    let doc = Command::new(arks_bin())
        .current_dir(&repo_dir)
        .env("ARKS_PERSONALITY", "arks")
        .env("ARKS_SHIM_DIR", &shim_dir)
        .env("PATH", &new_path)
        .env("GH_TOKEN", "dummy-nonempty-token-for-bool-check")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert!(doc.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&doc.stdout).unwrap();
    assert_eq!(parsed["shims"]["git_installed"], true);
    assert_eq!(parsed["shims"]["gh_installed"], false);
    assert_eq!(parsed["shims"]["dir_in_path"], true);
    assert_eq!(parsed["shims"]["git_precedes_system"], true);
    assert_eq!(parsed["shims"]["gh_precedes_system"], false);
    assert_eq!(
        parsed["remote"]["origin_url"],
        "https://***@github.com/modootoday/arks.git"
    );
    assert_eq!(parsed["remote"]["hub_token_configured"], true);
    let raw_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        !raw_out.contains("topsecret"),
        "credential leaked in doctor"
    );
    assert!(
        !raw_out.contains("dummy-nonempty-token"),
        "token leaked in doctor"
    );

    // 3. `lease list` and targeted `lease inspect <id>` stay concise without G18 catalog noise.
    assert!(
        Command::new(arks_bin())
            .current_dir(&repo_dir)
            .args([
                "lease",
                "grant",
                "lane:v1.0:L-cli",
                "--holder",
                "sess-1",
                "--ttl-secs",
                "60",
            ])
            .status()
            .unwrap()
            .success()
    );
    let list_out = Command::new(arks_bin())
        .current_dir(&repo_dir)
        .args(["lease", "list"])
        .output()
        .unwrap();
    assert!(list_out.status.success());
    let list_txt = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_txt.contains("lane:v1.0:L-cli"));
    assert!(
        !list_txt.contains("AGENT-004"),
        "list leaked G18 catalog: {list_txt}"
    );

    let insp_one = Command::new(arks_bin())
        .current_dir(&repo_dir)
        .args(["lease", "inspect", "lane:v1.0:L-cli"])
        .output()
        .unwrap();
    assert!(insp_one.status.success());
    let insp_txt = String::from_utf8_lossy(&insp_one.stdout);
    assert!(insp_txt.contains("lane:v1.0:L-cli"));
    assert!(
        !insp_txt.contains("AGENT-004"),
        "targeted inspect leaked G18 catalog: {insp_txt}"
    );
}
