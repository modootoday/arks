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
        .env("GIT_CONFIG_NOSYSTEM", "1")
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
        start_out.contains("Bisecting:") || start_out.contains("is the first 'bad' commit"),
        "unexpected bisect start output: {start_out}"
    );

    // Only the skipped commit and the bad one are left: exit code 2, as in Git
    let skip = run_arks(dir, &["bisect", "skip"]);
    let skip_out = String::from_utf8_lossy(&skip.stdout).to_string();
    assert_eq!(skip.status.code(), Some(2), "{skip_out}");
    assert!(
        skip_out.contains("skip'ped"),
        "unexpected bisect skip output: {skip_out}"
    );

    // Explicit bisect reset <commit> checks out c2 and cleans up bisect state
    ok_stdout(dir, &["bisect", "reset", &c2]);
    let head_after = ok_stdout(dir, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(head_after, c2);
    assert!(!dir.join(".git/arks/state/bisect").exists());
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
    let run = run_arks(dir, &["bisect", "run", script_path.to_str().unwrap()]);
    let run_out = String::from_utf8_lossy(&run.stdout).to_string();
    // The first bad commit is c2 or c3, and c2 cannot be tested: exit code 2, as in Git
    assert_eq!(run.status.code(), Some(2), "{run_out}");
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

#[test]
fn add_populates_unix_index_stat_cache_and_diff_status_fast_path_parity() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    ok_stdout(dir, &["config", "user.name", "Bench User"]);
    ok_stdout(dir, &["config", "user.email", "bench@example.com"]);

    fs::create_dir_all(dir.join("pkg/sub")).unwrap();
    fs::write(dir.join("pkg/sub/clean.txt"), "hello world\n").unwrap();
    fs::write(dir.join("pkg/dirty.txt"), "line1\nline2\n").unwrap();
    fs::write(dir.join("pkg/deleted.txt"), "remove me\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("sub/clean.txt", dir.join("pkg/link.txt")).unwrap();

    ok_stdout(dir, &["add", "."]);
    ok_stdout(dir, &["commit", "-m", "initial"]);

    // Verify Unix index stat cache fields (ino/dev/uid/gid) are populated so
    // diff stat_clean() hits without re-reading clean files from disk.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let idx =
            arks_index::Index::read_path(&dir.join(".git/index"), arks_oid::OidKind::Sha1).unwrap();
        let clean_ent = idx
            .entries
            .iter()
            .find(|e| e.path == "pkg/sub/clean.txt")
            .expect("clean.txt must be in index");
        let meta = fs::symlink_metadata(dir.join("pkg/sub/clean.txt")).unwrap();
        assert_eq!(clean_ent.ino, meta.ino() as u32);
        assert_eq!(clean_ent.dev, meta.dev() as u32);
        assert_eq!(clean_ent.uid, meta.uid());
        assert_eq!(clean_ent.gid, meta.gid());
        assert_ne!(clean_ent.ino, 0, "Unix inode must be persisted in index");
    }

    // Clean worktree must report empty status and empty diff.
    assert_eq!(ok_stdout(dir, &["status", "--porcelain"]), "");
    assert_eq!(ok_stdout(dir, &["diff"]), "");
    assert_eq!(ok_stdout(dir, &["diff", "--stat"]), "");

    // Mutate one file, delete one file, add one untracked file, and verify parity.
    fs::write(dir.join("pkg/dirty.txt"), "line1\nline2-edited\n").unwrap();
    fs::remove_file(dir.join("pkg/deleted.txt")).unwrap();
    fs::write(dir.join("pkg/new_untracked.txt"), "brand new\n").unwrap();

    let st = ok_stdout(dir, &["status", "--porcelain"]);
    assert!(st.contains(" D pkg/deleted.txt"), "status={st:?}");
    assert!(st.contains(" M pkg/dirty.txt"), "status={st:?}");
    assert!(st.contains("?? pkg/new_untracked.txt"), "status={st:?}");
    assert!(
        !st.contains("clean.txt"),
        "clean file must stay clean: {st:?}"
    );

    let diff_stat = ok_stdout(dir, &["diff", "--stat"]);
    assert!(
        diff_stat.contains("pkg/dirty.txt"),
        "diff_stat={diff_stat:?}"
    );
    assert!(
        diff_stat.contains("pkg/deleted.txt"),
        "diff_stat={diff_stat:?}"
    );
    assert!(
        !diff_stat.contains("clean.txt"),
        "clean file must not appear in diff: {diff_stat:?}"
    );
}

#[test]
fn clone_from_local_bundle_file_unpacks_and_checks_out() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    ok_stdout(&src, &["init", "-q", "-b", "main"]);
    commit_file(&src, "hello.txt", "from bundle\n", "init");

    let bundle_path = tmp.path().join("repo.bundle");
    ok_stdout(
        &src,
        &["bundle", "create", bundle_path.to_str().unwrap(), "--all"],
    );

    let dest = tmp.path().join("cloned");
    ok_stdout(
        tmp.path(),
        &[
            "clone",
            bundle_path.to_str().unwrap(),
            dest.to_str().unwrap(),
        ],
    );

    assert_eq!(
        fs::read_to_string(dest.join("hello.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "from bundle\n"
    );
    let rev = ok_stdout(&dest, &["rev-parse", "origin/main"])
        .trim()
        .to_string();
    let head = ok_stdout(&dest, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(rev, head);
    ok_stdout(&dest, &["fsck", "--full"]);
}

#[test]
fn merge_theirs_rename_and_ours_modify_auto_merges() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let initial = "line1\nline2\nline3\nline4\n";
    commit_file(dir, "rename_me.txt", initial, "base");

    ok_stdout(dir, &["checkout", "-b", "feat"]);
    ok_stdout(dir, &["mv", "rename_me.txt", "moved_me.txt"]);
    ok_stdout(dir, &["commit", "-m", "rename on theirs"]);

    ok_stdout(dir, &["checkout", "main"]);
    commit_file(
        dir,
        "rename_me.txt",
        "line1\nline2-ours\nline3\nline4\n",
        "modify on ours",
    );

    ok_stdout(dir, &["merge", "feat", "-m", "merge rename+modify"]);
    assert!(!dir.join("rename_me.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.join("moved_me.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "line1\nline2-ours\nline3\nline4\n"
    );
    ok_stdout(dir, &["fsck", "--full"]);
}

#[test]
fn merge_ours_rename_and_theirs_modify_auto_merges() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let initial = "line1\nline2\nline3\nline4\n";
    commit_file(dir, "rename_me.txt", initial, "base");

    ok_stdout(dir, &["checkout", "-b", "feat"]);
    commit_file(
        dir,
        "rename_me.txt",
        "line1\nline2-theirs\nline3\nline4\n",
        "modify on theirs",
    );

    ok_stdout(dir, &["checkout", "main"]);
    ok_stdout(dir, &["mv", "rename_me.txt", "moved_me.txt"]);
    ok_stdout(dir, &["commit", "-m", "rename on ours"]);

    ok_stdout(dir, &["merge", "feat", "-m", "merge ours-rename"]);
    assert!(!dir.join("rename_me.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.join("moved_me.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "line1\nline2-theirs\nline3\nline4\n"
    );
    ok_stdout(dir, &["fsck", "--full"]);
}

#[test]
fn merge_rename_and_both_sides_modify_disjoint_lines_auto_merges() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    let base: String = (1..=10).map(|i| format!("L{i}\n")).collect();
    commit_file(dir, "old.txt", &base, "base");

    ok_stdout(dir, &["checkout", "-b", "feat"]);
    ok_stdout(dir, &["mv", "old.txt", "new.txt"]);
    let theirs_mod = base.replace("L1\n", "L1-theirs\n");
    commit_file(dir, "new.txt", &theirs_mod, "theirs rename+edit L1");

    ok_stdout(dir, &["checkout", "main"]);
    let ours_mod = base.replace("L10\n", "L10-ours\n");
    commit_file(dir, "old.txt", &ours_mod, "ours edit L10");

    ok_stdout(dir, &["merge", "feat", "-m", "merge disjoint"]);
    assert!(!dir.join("old.txt").exists());
    let expected = base
        .replace("L1\n", "L1-theirs\n")
        .replace("L10\n", "L10-ours\n");
    assert_eq!(
        fs::read_to_string(dir.join("new.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        expected
    );
    ok_stdout(dir, &["fsck", "--full"]);
}

#[test]
fn merge_rename_rename_1to2_conflicts_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    commit_file(dir, "a.txt", "same content\nline2\n", "base");

    ok_stdout(dir, &["checkout", "-b", "feat"]);
    ok_stdout(dir, &["mv", "a.txt", "c.txt"]);
    ok_stdout(dir, &["commit", "-m", "theirs rename"]);

    ok_stdout(dir, &["checkout", "main"]);
    ok_stdout(dir, &["mv", "a.txt", "b.txt"]);
    ok_stdout(dir, &["commit", "-m", "ours rename"]);

    let out = run_arks(dir, &["merge", "feat", "-m", "merge 1to2"]);
    assert!(
        !out.status.success(),
        "rename/rename (1to2) must fail closed, got status={:?} stdout={} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn stash_push_keep_index_then_stash_branch_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    commit_file(dir, "tracked.txt", "t0\n", "t0");

    fs::write(dir.join("tracked.txt"), "staged\n").unwrap();
    ok_stdout(dir, &["add", "tracked.txt"]);
    fs::write(dir.join("tracked.txt"), "unstaged\n").unwrap();
    fs::write(dir.join("untracked_s.txt"), "u\n").unwrap();

    ok_stdout(
        dir,
        &["stash", "push", "-u", "--keep-index", "-m", "keep-idx"],
    );
    assert_eq!(
        fs::read_to_string(dir.join("tracked.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "staged\n"
    );

    // The staged version is still there, and the entry has another one of the same line: git
    // 2.43.0 and 2.56.1 stop with a conflict on the new branch and keep the entry.
    let out = run_arks(dir, &["stash", "branch", "from-stash"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        fs::read_to_string(dir.join("tracked.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "<<<<<<< Updated upstream\nstaged\n=======\nunstaged\n>>>>>>> Stashed changes\n"
    );
    assert_eq!(ok_stdout(dir, &["stash", "list"]).lines().count(), 1);
    assert_eq!(
        fs::read_to_string(dir.join("untracked_s.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "u\n"
    );
    let branch = ok_stdout(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();
    assert_eq!(branch, "from-stash");
    ok_stdout(dir, &["fsck", "--full"]);
}

#[test]
fn issue_800_status_ignores_concurrent_external_index_lock() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    ok_stdout(dir, &["init", "-b", "main"]);
    ok_stdout(dir, &["config", "user.name", "Tester"]);
    ok_stdout(dir, &["config", "user.email", "tester@example.com"]);

    fs::create_dir_all(dir.join("a")).unwrap();
    for i in 0..30 {
        fs::write(dir.join(format!("a/f{i}.txt")), format!("{i}\n")).unwrap();
    }
    ok_stdout(dir, &["add", "."]);
    ok_stdout(dir, &["commit", "-m", "init"]);

    // 1. Direct deterministic reproduction: external `index.lock` held while `arks status` runs.
    let lock_path = dir.join(".git/index.lock");
    fs::write(&lock_path, b"999999\n").unwrap();
    let with_lock = run_arks(dir, &["status", "--porcelain"]);
    assert!(
        with_lock.status.success(),
        "arks status must succeed when external index.lock is held; stderr={}",
        String::from_utf8_lossy(&with_lock.stderr)
    );
    fs::remove_file(&lock_path).ok();

    // 2. Race test: background writer continuously toggles `.git/index.lock` while `arks status`
    // runs in a tight loop, reproducing concurrent `git commit` / `arks commit` index writes.
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let bg_lock = lock_path.clone();
    let handle = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            let _ = fs::write(&bg_lock, b"concurrent\n");
            std::thread::sleep(Duration::from_millis(2));
            let _ = fs::remove_file(&bg_lock);
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = fs::remove_file(&bg_lock);
    });

    for i in 0..40 {
        let out = run_arks(dir, &["status", "--porcelain"]);
        assert!(
            out.status.success(),
            "run #{i}: arks status failed under concurrent external index.lock:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();

    // 3. When no writer exists, `arks status` must never leave `.git/index.lock` behind.
    assert!(!lock_path.exists());
    let clean = run_arks(dir, &["status"]);
    assert!(clean.status.success());
    assert!(!lock_path.exists());
}
