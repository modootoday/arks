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
    let store_raw =
        std::fs::read_to_string(repo_dir.join(".git").join("arks-forge").join("store.json"))
            .unwrap();
    assert!(store_raw.contains("Migrated Bug"));
}
