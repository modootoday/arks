//! Batch 2B integration tests:
//! - `amend` and `absorb` fold bookmark advancements into a single K-Journal op (1-step undo)
//! - `arks undo` and `arks undo --preview` fail closed on unconverged multi-head journals until `arks converge`
//! - `lane commit --amend` folds bookmarks in 1 op without lock inversion, and bookmark rename/delete preserve clean HEAD

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed (code {:?}):\nstdout:\n{}\nstderr:{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn op_log_count(root: &Path, global_cfg: &Path) -> usize {
    let raw = assert_ok(
        &run_arks(root, global_cfg, &["op", "log", "-n", "200", "--json"]),
        "op log --json",
    );
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("op log json");
    parsed.as_array().expect("op log array").len()
}

fn rev_parse(root: &Path, global_cfg: &Path, spec: &str) -> String {
    assert_ok(
        &run_arks(root, global_cfg, &["rev-parse", spec]),
        "rev-parse",
    )
    .trim()
    .to_string()
}

fn init_kinetic_repo(root: &Path, global_cfg: &Path) {
    assert_ok(&run_arks(root, global_cfg, &["init", "-b", "main"]), "init");
    fs::write(root.join("a.txt"), "line1\nline2\n").unwrap();
    assert_ok(&run_arks(root, global_cfg, &["add", "a.txt"]), "add a.txt");
    assert_ok(
        &run_arks(root, global_cfg, &["commit", "-m", "init"]),
        "commit init",
    );
    assert_ok(
        &run_arks(root, global_cfg, &["kinetic", "enable"]),
        "kinetic enable",
    );
}

#[test]
fn amend_and_absorb_fold_bookmark_update_into_single_op_and_single_undo() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    init_kinetic_repo(&root, &global_cfg);

    // Work on a mutable draft stack off trunk `main`: c1 (`a.txt`) tracked by `alt`.
    assert_ok(
        &run_arks(&root, &global_cfg, &["checkout", "--detach", "main"]),
        "detach main",
    );
    fs::write(root.join("a.txt"), "line1\nline2-mod\n").unwrap();
    assert_ok(
        &run_arks(&root, &global_cfg, &["add", "a.txt"]),
        "add step2",
    );
    assert_ok(
        &run_arks(&root, &global_cfg, &["commit", "-m", "feat"]),
        "commit feat",
    );
    assert_ok(
        &run_arks(&root, &global_cfg, &["bookmark", "create", "alt"]),
        "bookmark create alt",
    );

    let pre_amend_oid = rev_parse(&root, &global_cfg, "refs/heads/alt");
    let before_amend_ops = op_log_count(&root, &global_cfg);

    assert_ok(
        &run_arks(&root, &global_cfg, &["amend", "-m", "feat-amended"]),
        "arks amend",
    );
    let after_amend_ops = op_log_count(&root, &global_cfg);
    assert_eq!(
        after_amend_ops,
        before_amend_ops + 1,
        "amend must fold bookmark sync into 1 K-Journal op"
    );

    let post_amend_oid = rev_parse(&root, &global_cfg, "HEAD");
    assert_ne!(post_amend_oid, pre_amend_oid);
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/alt"),
        post_amend_oid
    );

    // Single-step `arks undo` reverts both the amended commit and `refs/heads/alt`.
    assert_ok(&run_arks(&root, &global_cfg, &["undo"]), "arks undo amend");
    assert_eq!(rev_parse(&root, &global_cfg, "HEAD"), pre_amend_oid);
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/alt"),
        pre_amend_oid
    );

    // Create a mutable child commit + clean fixup commit `@` above `alt` so `arks absorb`
    // rewrites `alt` and advances its bookmark in 1 K-Journal op (no separate snapshot op).
    fs::write(root.join("b.txt"), "child v1\n").unwrap();
    assert_ok(
        &run_arks(&root, &global_cfg, &["add", "b.txt"]),
        "add b.txt",
    );
    assert_ok(
        &run_arks(&root, &global_cfg, &["commit", "-m", "child"]),
        "commit child",
    );
    fs::write(root.join("a.txt"), "line1\nline2-absorbed\n").unwrap();
    assert_ok(
        &run_arks(&root, &global_cfg, &["add", "a.txt"]),
        "add fixup a.txt",
    );
    assert_ok(
        &run_arks(&root, &global_cfg, &["commit", "-m", "fixup a"]),
        "commit fixup a",
    );

    let before_absorb_head = rev_parse(&root, &global_cfg, "HEAD");
    let before_absorb_ops = op_log_count(&root, &global_cfg);
    assert_ok(&run_arks(&root, &global_cfg, &["absorb"]), "arks absorb");
    let after_absorb_ops = op_log_count(&root, &global_cfg);
    assert_eq!(
        after_absorb_ops,
        before_absorb_ops + 1,
        "absorb must fold bookmark sync into 1 K-Journal op"
    );
    let post_absorb_alt = rev_parse(&root, &global_cfg, "refs/heads/alt");
    assert_ne!(post_absorb_alt, pre_amend_oid);
    assert_ne!(rev_parse(&root, &global_cfg, "HEAD"), before_absorb_head);

    assert_ok(&run_arks(&root, &global_cfg, &["undo"]), "arks undo absorb");
    assert_eq!(rev_parse(&root, &global_cfg, "HEAD"), before_absorb_head);
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/alt"),
        pre_amend_oid
    );
}

#[test]
fn undo_rejects_unconverged_multi_head_journal_until_converge() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    init_kinetic_repo(&root, &global_cfg);

    // Create two concurrent heads in K-Journal from the same base parent op.
    let kstore = arks_kinetic::KineticStore::open(root.join(".git")).unwrap();
    let (base_heads, mut v1) = kstore.journal().current_view().unwrap();
    let mut v2 = v1.clone();
    v1.lease_epoch = v1.lease_epoch.saturating_add(1);
    v2.lease_epoch = v2.lease_epoch.saturating_add(2);
    kstore
        .journal()
        .commit_op(
            base_heads.clone(),
            &v1,
            "agent-1",
            "ws-1",
            vec![],
            "concurrent op 1",
        )
        .unwrap();
    kstore
        .journal()
        .commit_op(
            base_heads,
            &v2,
            "agent-2",
            "ws-2",
            vec![],
            "concurrent op 2",
        )
        .unwrap();
    assert_eq!(kstore.journal().head_op_ids().unwrap().len(), 2);

    let prev_fail = run_arks(&root, &global_cfg, &["undo", "--preview"]);
    assert!(
        !prev_fail.status.success(),
        "undo --preview must reject multi-head journal"
    );
    let prev_err = String::from_utf8_lossy(&prev_fail.stderr);
    assert!(
        prev_err.contains("unconverged heads") && prev_err.contains("converge"),
        "expected unconverged heads guidance, got: {prev_err}"
    );

    let undo_fail = run_arks(&root, &global_cfg, &["undo"]);
    assert!(
        !undo_fail.status.success(),
        "undo must reject multi-head journal"
    );
    let undo_err = String::from_utf8_lossy(&undo_fail.stderr);
    assert!(
        undo_err.contains("unconverged heads") && undo_err.contains("op restore"),
        "expected op restore guidance, got: {undo_err}"
    );

    assert_ok(
        &run_arks(&root, &global_cfg, &["converge"]),
        "arks converge",
    );
    assert_eq!(kstore.journal().head_op_ids().unwrap().len(), 1);
    assert_ok(
        &run_arks(&root, &global_cfg, &["undo", "--preview"]),
        "undo --preview after converge",
    );
    assert_ok(
        &run_arks(&root, &global_cfg, &["undo"]),
        "undo after converge",
    );
}

#[test]
fn bookmark_rename_delete_cas_and_single_op_lane_amend() {
    let dir = TempDir::new().unwrap();
    let global_cfg = dir.path().join("empty.gitconfig");
    fs::write(&global_cfg, "").unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    init_kinetic_repo(&root, &global_cfg);

    assert_ok(
        &run_arks(&root, &global_cfg, &["lane", "create", "l1"]),
        "lane create l1",
    );
    fs::write(root.join("l1.txt"), "lane v1\n").unwrap();
    assert_ok(
        &run_arks(&root, &global_cfg, &["add", "l1.txt"]),
        "add l1.txt",
    );
    assert_ok(
        &run_arks(
            &root,
            &global_cfg,
            &["lane", "assign", "l1.txt", "--lane", "l1"],
        ),
        "lane assign",
    );
    assert_ok(
        &run_arks(
            &root,
            &global_cfg,
            &["lane", "commit", "l1", "-m", "lane initial"],
        ),
        "lane commit",
    );
    let initial_lane_oid = rev_parse(&root, &global_cfg, "refs/arks/lanes/l1");
    assert_ok(
        &run_arks(
            &root,
            &global_cfg,
            &["bookmark", "create", "bm-extra", "-r", "refs/arks/lanes/l1"],
        ),
        "bookmark create bm-extra",
    );
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/bm-extra"),
        initial_lane_oid
    );

    let before_ops = op_log_count(&root, &global_cfg);
    assert_ok(
        &run_arks(
            &root,
            &global_cfg,
            &["lane", "commit", "l1", "--amend", "-m", "lane amended"],
        ),
        "lane commit --amend",
    );
    let after_ops = op_log_count(&root, &global_cfg);
    assert_eq!(
        after_ops,
        before_ops + 1,
        "lane commit --amend must fold bookmark updates into 1 op without lock inversion"
    );

    let amended_lane_oid = rev_parse(&root, &global_cfg, "refs/arks/lanes/l1");
    assert_ne!(amended_lane_oid, initial_lane_oid);
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/bm-extra"),
        amended_lane_oid
    );

    assert_ok(
        &run_arks(
            &root,
            &global_cfg,
            &["bookmark", "rename", "bm-extra", "bm-renamed"],
        ),
        "bookmark rename",
    );
    assert!(!root.join(".git/refs/heads/bm-extra").exists());
    assert_eq!(
        rev_parse(&root, &global_cfg, "refs/heads/bm-renamed"),
        amended_lane_oid
    );

    assert_ok(
        &run_arks(&root, &global_cfg, &["bookmark", "delete", "bm-renamed"]),
        "bookmark delete",
    );
    assert!(!root.join(".git/refs/heads/bm-renamed").exists());
    let head_sym = assert_ok(
        &run_arks(&root, &global_cfg, &["symbolic-ref", "HEAD"]),
        "symref HEAD",
    );
    assert_eq!(head_sym.trim(), "refs/heads/main");
}
