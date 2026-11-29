//! P1 CLI edge-case parity integration tests:
//! - `arks bisect skip`, `bisect reset <commit>`, `bisect start <bad> <g1> <g2> -- <pathspec>`,
//!   and `bisect run` exit 125 (skip)
//! - `arks cherry-pick -m 1 <merge-commit>` on branch and detached `HEAD`
//! - `arks lease inspect|list|expire --json`

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn ok_stdout(dir: &Path, args: &[&str]) -> String {
    let out = run_arks(dir, args);
    assert!(
        out.status.success(),
        "arks {:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
        args,
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn commit_file(dir: &Path, name: &str, content: &str, msg: &str) -> String {
    fs::write(dir.join(name), content).unwrap();
    ok_stdout(dir, &["add", name]);
    ok_stdout(dir, &["commit", "-m", msg]);
    ok_stdout(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

#[test]
fn p1_bisect_skip_reset_commit_multi_good_and_pathspec() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let c1 = commit_file(dir, "a.txt", "1\n", "c1");
    let c2 = commit_file(dir, "a.txt", "2\n", "c2");
    let _c3 = commit_file(dir, "other.txt", "x\n", "c3-other");
    let _c4 = commit_file(dir, "a.txt", "4\n", "c4");
    let c5 = commit_file(dir, "a.txt", "5\n", "c5");

    // Multi-good start + pathspec filtering
    let start_out = ok_stdout(dir, &["bisect", "start", &c5, &c1, &c2, "--", "a.txt"]);
    assert!(
        start_out.contains("Bisecting:") || start_out.contains("is the first bad commit"),
        "unexpected bisect start output: {start_out}"
    );

    // Explicit bisect skip advances cleanly
    let skip_out = ok_stdout(dir, &["bisect", "skip"]);
    assert!(
        skip_out.contains("Bisecting:")
            || skip_out.contains("is the first bad commit")
            || skip_out.contains("skip'ped"),
        "unexpected bisect skip output: {skip_out}"
    );

    // Explicit bisect reset <commit> checks out c2 and cleans up bisect state
    ok_stdout(dir, &["bisect", "reset", &c2]);
    let head_after = ok_stdout(dir, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(head_after, c2);
    assert!(!dir.join(".git/arks-bisect").exists());
}

#[cfg(unix)]
#[test]
fn p1_bisect_run_exit_125_skips_and_finishes() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let c1 = commit_file(dir, "val.txt", "good\n", "c1");
    let _c2 = commit_file(dir, "val.txt", "skip\n", "c2");
    let c3 = commit_file(dir, "val.txt", "bad\n", "c3");
    let c4 = commit_file(dir, "val.txt", "bad2\n", "c4");

    let script_path = tmp.path().join("check.sh");
    fs::write(
        &script_path,
        "#!/bin/sh\nv=$(cat val.txt)\nif [ \"$v\" = \"good\" ]; then exit 0; fi\nif [ \"$v\" = \"skip\" ]; then exit 125; fi\nexit 1\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script_path, perms).unwrap();

    ok_stdout(dir, &["bisect", "start", &c4, &c1]);
    let run_out = ok_stdout(dir, &["bisect", "run", script_path.to_str().unwrap()]);
    assert!(
        run_out.contains(&c3),
        "bisect run with exit 125 skip should identify c3 ({c3}), got:\n{run_out}"
    );
    ok_stdout(dir, &["bisect", "reset", "main"]);
}

#[test]
fn p1_cherry_pick_merge_mainline_and_detached_head() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let base = commit_file(dir, "base.txt", "base\n", "base");
    ok_stdout(dir, &["checkout", "-b", "feat"]);
    let _feat = commit_file(dir, "feat.txt", "feature\n", "feat-commit");
    ok_stdout(dir, &["checkout", "main"]);
    let _main2 = commit_file(dir, "main.txt", "main2\n", "main2");
    ok_stdout(dir, &["merge", "--no-ff", "-m", "merge feat", "feat"]);
    let merge_oid = ok_stdout(dir, &["rev-parse", "HEAD"]).trim().to_string();

    // Cherry-pick merge commit with -m 1 onto a clean branch
    ok_stdout(dir, &["checkout", "-b", "target", &base]);
    ok_stdout(dir, &["cherry-pick", "-m", "1", &merge_oid]);
    assert_eq!(
        fs::read_to_string(dir.join("feat.txt")).unwrap(),
        "feature\n"
    );

    // Cherry-pick merge commit with -m 1 onto detached HEAD
    ok_stdout(dir, &["checkout", "--detach", &base]);
    ok_stdout(dir, &["cherry-pick", "-m", "1", &merge_oid]);
    assert_eq!(
        fs::read_to_string(dir.join("feat.txt")).unwrap(),
        "feature\n"
    );
}

#[test]
fn p1_lease_inspect_list_expire_json() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);

    ok_stdout(
        dir,
        &[
            "lease",
            "grant",
            "refns:refs/heads/main",
            "--holder",
            "agent-1",
            "--ttl-secs",
            "120",
        ],
    );

    let list_json = ok_stdout(dir, &["lease", "list", "--json"]);
    let list_val: serde_json::Value = serde_json::from_str(&list_json).unwrap();
    let arr = list_val.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["resource_id"], "refns:refs/heads/main");
    assert_eq!(arr[0]["holder"], "agent-1");

    let insp_json = ok_stdout(
        dir,
        &["lease", "inspect", "refns:refs/heads/main", "--json"],
    );
    let insp_val: serde_json::Value = serde_json::from_str(&insp_json).unwrap();
    assert_eq!(insp_val["holder"], "agent-1");

    let exp_json = ok_stdout(dir, &["lease", "expire", "--json"]);
    let exp_val: serde_json::Value = serde_json::from_str(&exp_json).unwrap();
    assert_eq!(exp_val["expired_count"], 0);
}
