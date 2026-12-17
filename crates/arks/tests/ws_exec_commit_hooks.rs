//! End-to-end CLI tests for `arks ws exec <id> --commit` (#989): the commit hooks
//! run as they do for `arks lane commit`, and an empty message is refused.
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.3 item 5.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    let global_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Ws Tester")
        .env("GIT_AUTHOR_EMAIL", "ws@example.com")
        .env("GIT_COMMITTER_NAME", "Ws Tester")
        .env("GIT_COMMITTER_EMAIL", "ws@example.com")
        .env("ARKS_ACTOR", "ws-tester")
        .env("ARKS_PERSONALITY", "arks")
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Repo with one commit and Kinetic enabled. Returns the temp dir guard and the
/// main worktree.
fn repo_with_commit() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    assert_ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "-A"]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
    assert_ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
    (dir, root)
}

/// `repo_with_commit` plus a `--cow` workspace `w1`; also returns its directory.
fn repo_with_cow_workspace() -> (TempDir, PathBuf, PathBuf) {
    let (dir, root) = repo_with_commit();
    let spawned: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["ws", "spawn", "w1", "--cow", "--json"]),
        "ws spawn",
    ))
    .unwrap();
    let wt = PathBuf::from(
        spawned["git_worktree_path"]
            .as_str()
            .expect("worktree path"),
    );
    (dir, root, wt)
}

fn write_hook(root: &Path, name: &str, body: &str) {
    let path = root.join(".git/hooks").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn remove_hook(root: &Path, name: &str) {
    fs::remove_file(root.join(".git/hooks").join(name)).unwrap();
}

/// Head commit of workspace `id`, as `arks ws list --json` reports it.
fn ws_head(root: &Path, id: &str) -> String {
    let listed: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["ws", "list", "--json"]),
        "ws list --json",
    ))
    .unwrap();
    listed
        .as_array()
        .expect("ws list array")
        .iter()
        .find(|e| e["workspace_id"] == id)
        .unwrap_or_else(|| panic!("workspace {id} missing from {listed}"))["current_commit_oid"]
        .as_str()
        .expect("current_commit_oid")
        .to_string()
}

fn write_in_ws(root: &Path, id: &str, content: &str) {
    assert_ok(
        &run_arks(
            root,
            &["ws", "exec", id, "--write", "pkg-a/x", "--content", content],
        ),
        "ws exec --write",
    );
}

fn head_message(wt: &Path) -> String {
    assert_ok(
        &run_arks(wt, &["log", "-1", "--format=%B"]),
        "log -1 in the workspace",
    )
}

#[test]
fn failing_pre_commit_hook_refuses_the_workspace_commit() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    write_hook(
        &root,
        "pre-commit",
        "#!/bin/sh\necho pre-commit-ran >&2\n: > pre-commit-marker\nexit 1\n",
    );
    write_in_ws(&root, "w1", "from exec\n");
    let before = ws_head(&root, "w1");

    let out = run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]);
    assert!(!out.status.success(), "a failing pre-commit refuses");
    let err = stderr_of(&out);
    assert!(
        err.contains("pre-commit-ran"),
        "hook output is shown: {err}"
    );
    assert!(err.contains("hook pre-commit failed"), "{err}");
    assert!(
        wt.join("pre-commit-marker").is_file(),
        "the hook runs in the workspace worktree"
    );
    assert_eq!(ws_head(&root, "w1"), before, "no commit is written");

    // The pending change is kept: once the hook passes, the same commit goes through.
    remove_hook(&root, "pre-commit");
    assert_ok(
        &run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]),
        "commit after the hook is removed",
    );
    assert_ne!(ws_head(&root, "w1"), before);
    assert!(head_message(&wt).starts_with("ws: commit"));
    assert_eq!(
        assert_ok(
            &run_arks(&root, &["ws", "exec", "w1", "--read", "pkg-a/x"]),
            "ws exec --read",
        ),
        "from exec\n"
    );
}

#[test]
fn no_verify_skips_the_hooks() {
    for flag in ["--no-verify", "-n"] {
        let (_dir, root, wt) = repo_with_cow_workspace();
        write_hook(
            &root,
            "pre-commit",
            "#!/bin/sh\n: > pre-commit-marker\nexit 1\n",
        );
        write_hook(&root, "commit-msg", "#!/bin/sh\nexit 1\n");
        write_in_ws(&root, "w1", "from exec\n");
        let before = ws_head(&root, "w1");

        assert_ok(
            &run_arks(
                &root,
                &["ws", "exec", "w1", "--commit", "-m", "ws: commit", flag],
            ),
            "ws exec --commit with hooks bypassed",
        );
        assert_ne!(ws_head(&root, "w1"), before, "{flag}: commit is written");
        assert!(
            !wt.join("pre-commit-marker").exists(),
            "{flag}: the hook did not run"
        );
    }
}

#[test]
fn arks_hooks_off_skips_the_hooks() {
    let (_dir, root, _wt) = repo_with_cow_workspace();
    write_hook(&root, "pre-commit", "#!/bin/sh\nexit 1\n");
    assert_ok(
        &run_arks(&root, &["config", "arks.hooks", "off"]),
        "config arks.hooks off",
    );
    write_in_ws(&root, "w1", "from exec\n");
    let before = ws_head(&root, "w1");

    assert_ok(
        &run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]),
        "ws exec --commit with arks.hooks=off",
    );
    assert_ne!(ws_head(&root, "w1"), before);
}

#[test]
fn failing_commit_msg_hook_refuses_and_sees_the_message() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    write_hook(
        &root,
        "commit-msg",
        "#!/bin/sh\ncp \"$1\" seen-message\nexit 1\n",
    );
    write_in_ws(&root, "w1", "from exec\n");
    let before = ws_head(&root, "w1");

    let out = run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]);
    assert!(!out.status.success(), "a failing commit-msg refuses");
    assert!(
        stderr_of(&out).contains("hook commit-msg failed"),
        "{}",
        stderr_of(&out)
    );
    assert!(
        fs::read_to_string(wt.join("seen-message"))
            .expect("the hook saw the message file")
            .starts_with("ws: commit"),
    );
    assert_eq!(ws_head(&root, "w1"), before, "no commit is written");
}

#[test]
fn commit_msg_hook_edit_is_the_committed_message() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    write_hook(
        &root,
        "commit-msg",
        "#!/bin/sh\necho 'Reviewed-by: hook' >> \"$1\"\n",
    );
    write_in_ws(&root, "w1", "from exec\n");

    assert_ok(
        &run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]),
        "ws exec --commit",
    );
    let msg = head_message(&wt);
    assert!(msg.starts_with("ws: commit"), "{msg}");
    assert!(msg.contains("Reviewed-by: hook"), "{msg}");
}

#[test]
fn pre_commit_hook_sees_the_tree_to_commit_in_the_hook_index() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    // The hook reads the hook `GIT_INDEX_FILE` through arks (#928).
    let arks = env!("CARGO_BIN_EXE_arks").replace('\\', "/");
    write_hook(
        &root,
        "pre-commit",
        &format!(
            "#!/bin/sh\nARKS_PERSONALITY=git \"{arks}\" diff --cached --name-only > staged-paths\n\
             echo \"$ARKS_WORKSPACE\" > hook-workspace\n"
        ),
    );
    write_in_ws(&root, "w1", "from exec\n");

    assert_ok(
        &run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", "ws: commit"]),
        "ws exec --commit",
    );
    assert_eq!(
        fs::read_to_string(wt.join("staged-paths")).unwrap().trim(),
        "pkg-a/x",
        "the hook index holds the tree to be committed"
    );
    assert_eq!(
        fs::read_to_string(wt.join("hook-workspace"))
            .unwrap()
            .trim(),
        "w1"
    );
}

#[test]
fn in_memory_workspace_commit_runs_the_hooks_too() {
    let (_dir, root) = repo_with_commit();
    assert_ok(
        &run_arks(&root, &["ws", "spawn", "mem", "--in-memory"]),
        "ws spawn --in-memory",
    );
    write_hook(
        &root,
        "pre-commit",
        "#!/bin/sh\necho pre-commit-ran >&2\nexit 1\n",
    );
    write_in_ws(&root, "mem", "from exec\n");
    let before = ws_head(&root, "mem");

    let out = run_arks(
        &root,
        &["ws", "exec", "mem", "--commit", "-m", "ws: commit"],
    );
    assert!(!out.status.success());
    assert!(
        stderr_of(&out).contains("hook pre-commit failed"),
        "{}",
        stderr_of(&out)
    );
    assert_eq!(ws_head(&root, "mem"), before);

    assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "exec",
                "mem",
                "--commit",
                "-m",
                "ws: commit",
                "--no-verify",
            ],
        ),
        "in-memory commit with --no-verify",
    );
    assert_ne!(ws_head(&root, "mem"), before);
}

#[test]
fn empty_message_is_refused_unless_allowed() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    write_in_ws(&root, "w1", "from exec\n");
    let before = ws_head(&root, "w1");

    for empty in ["", "  \n"] {
        let out = run_arks(&root, &["ws", "exec", "w1", "--commit", "-m", empty]);
        assert!(!out.status.success(), "empty message {empty:?} is refused");
        assert!(
            stderr_of(&out).contains("Aborting commit due to empty commit message."),
            "{}",
            stderr_of(&out)
        );
        assert_eq!(ws_head(&root, "w1"), before, "no commit is written");
    }

    assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "exec",
                "w1",
                "--commit",
                "-m",
                "",
                "--allow-empty-message",
            ],
        ),
        "empty message with --allow-empty-message",
    );
    assert_ne!(ws_head(&root, "w1"), before);
    assert!(
        !head_message(&wt).starts_with("ws:"),
        "the default message is not substituted"
    );
}

#[test]
fn empty_message_refusal_writes_nothing_when_combined_with_write() {
    let (_dir, root, wt) = repo_with_cow_workspace();

    let out = run_arks(
        &root,
        &[
            "ws",
            "exec",
            "w1",
            "--write",
            "pkg-a/x",
            "--content",
            "combined\n",
            "--commit",
            "-m",
            "",
        ],
    );
    assert!(!out.status.success());
    assert_eq!(
        fs::read_to_string(wt.join("pkg-a/x")).unwrap(),
        "1\n2\n3\n",
        "the refusal comes before the write"
    );
}

#[test]
fn commit_without_message_flag_keeps_the_default_message() {
    let (_dir, root, wt) = repo_with_cow_workspace();
    write_in_ws(&root, "w1", "from exec\n");

    assert_ok(
        &run_arks(&root, &["ws", "exec", "w1", "--commit"]),
        "ws exec --commit without -m",
    );
    assert!(head_message(&wt).starts_with("ws: workspace commit"));
}
