//! Adversarial CLI integration tests for worktree symlink materialization,
//! symlink directory escape refusal, `stash push`/`pop`, `cherry-pick`/`rebase`,
//! `switch`/`reset --hard` mode transitions, and `merge-base` determinism.

use std::path::Path;
use std::process::{Command, Output};

fn arks(dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Test Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "Test Committer")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    arks(dir).args(args).output().expect("spawn arks")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let o = run(dir, args);
    assert!(
        o.status.success(),
        "{args:?} failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn stash_push_and_pop_preserves_modified_symlinks_and_exec_modes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("repo");
    std::fs::create_dir_all(d.join("dir_a")).unwrap();
    std::fs::create_dir_all(d.join("dir_b")).unwrap();
    std::fs::write(d.join("dir_a/x.txt"), "a\n").unwrap();
    std::fs::write(d.join("dir_b/y.txt"), "b\n").unwrap();
    std::fs::write(d.join("f1.txt"), "original f1\n").unwrap();
    std::fs::write(d.join("f2.txt"), "original f2\n").unwrap();
    std::fs::write(d.join("tool.sh"), "#!/bin/sh\necho hi\n").unwrap();
    symlink("dir_a", d.join("link_dir")).unwrap();
    symlink("f1.txt", d.join("link_file")).unwrap();

    ok(&d, &["init", "-q", "-b", "main"]);
    ok(&d, &["add", "."]);
    ok(&d, &["commit", "-q", "-m", "initial"]);

    // Modify directory symlink, modify file symlink, chmod +x tool.sh, and add untracked symlink.
    std::fs::remove_file(d.join("link_dir")).unwrap();
    symlink("dir_b", d.join("link_dir")).unwrap();
    std::fs::remove_file(d.join("link_file")).unwrap();
    symlink("f2.txt", d.join("link_file")).unwrap();
    std::fs::set_permissions(d.join("tool.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("nonexistent_target", d.join("untracked_dangling")).unwrap();

    ok(&d, &["stash", "push", "-u", "-m", "symlink-and-mode"]);

    // After push, worktree must be back to HEAD state.
    assert_eq!(
        std::fs::read_link(d.join("link_dir")).unwrap(),
        Path::new("dir_a")
    );
    assert_eq!(
        std::fs::read_link(d.join("link_file")).unwrap(),
        Path::new("f1.txt")
    );
    assert_eq!(
        std::fs::metadata(d.join("tool.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    assert!(std::fs::symlink_metadata(d.join("untracked_dangling")).is_err());

    // Pop must restore symlinks without EISDIR or overwriting f1.txt, plus restore +x and untracked symlink.
    ok(&d, &["stash", "pop"]);
    assert_eq!(
        std::fs::read_link(d.join("link_dir")).unwrap(),
        Path::new("dir_b")
    );
    assert_eq!(
        std::fs::read_link(d.join("link_file")).unwrap(),
        Path::new("f2.txt")
    );
    assert_eq!(
        std::fs::read_to_string(d.join("f1.txt")).unwrap(),
        "original f1\n",
        "modifying symlink target must never overwrite old target file"
    );
    assert_ne!(
        std::fs::metadata(d.join("tool.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0,
        "stash pop must preserve 100755 execute bit"
    );
    assert_eq!(
        std::fs::read_link(d.join("untracked_dangling")).unwrap(),
        Path::new("nonexistent_target")
    );
}

#[cfg(unix)]
#[test]
fn cherry_pick_handles_tracked_dir_and_dangling_symlinks_and_preserves_modes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("repo");
    std::fs::create_dir_all(d.join("real_dir")).unwrap();
    std::fs::write(d.join("real_dir/a.txt"), "a\n").unwrap();
    std::fs::write(d.join("base.txt"), "base\n").unwrap();
    symlink("real_dir", d.join("dir_link")).unwrap();
    symlink("does_not_exist", d.join("dangling_link")).unwrap();

    ok(&d, &["init", "-q", "-b", "main"]);
    ok(&d, &["add", "."]);
    ok(&d, &["commit", "-q", "-m", "base with symlinks"]);

    // Feature branch adds a 100755 script and a new 120000 symlink.
    ok(&d, &["checkout", "-q", "-b", "feat"]);
    std::fs::write(d.join("run.sh"), "#!/bin/sh\necho ok\n").unwrap();
    std::fs::set_permissions(d.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("real_dir", d.join("second_link")).unwrap();
    ok(&d, &["add", "run.sh", "second_link"]);
    ok(&d, &["commit", "-q", "-m", "add exec and symlink"]);
    let feat_oid = ok(&d, &["rev-parse", "HEAD"]).trim().to_string();

    // Advance main with an independent change.
    ok(&d, &["checkout", "-q", "main"]);
    std::fs::write(d.join("main_only.txt"), "main\n").unwrap();
    ok(&d, &["add", "main_only.txt"]);
    ok(&d, &["commit", "-q", "-m", "main change"]);

    // First verify untracked dangling symlink at a target path blocks cherry-pick cleanly.
    symlink("nowhere", d.join("run.sh")).unwrap();
    let blocked = run(&d, &["cherry-pick", &feat_oid]);
    assert!(
        !blocked.status.success(),
        "cherry-pick must refuse to overwrite an untracked dangling symlink"
    );
    assert_eq!(
        std::fs::read_link(d.join("run.sh")).unwrap(),
        Path::new("nowhere")
    );
    std::fs::remove_file(d.join("run.sh")).unwrap();

    // Now cherry-pick must succeed despite tracked dir_link and dangling_link in HEAD,
    // and must materialize 100755 run.sh + 120000 second_link faithfully.
    ok(&d, &["cherry-pick", &feat_oid]);
    assert_ne!(
        std::fs::metadata(d.join("run.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0,
        "cherry-pick must preserve 100755 execute mode"
    );
    assert_eq!(
        std::fs::read_link(d.join("second_link")).unwrap(),
        Path::new("real_dir")
    );
    let ls = ok(&d, &["ls-tree", "-r", "HEAD"]);
    assert!(ls.contains("100755 blob") && ls.contains("run.sh"), "{ls}");
    assert!(
        ls.contains("120000 blob") && ls.contains("second_link"),
        "{ls}"
    );
    assert!(
        ls.contains("120000 blob") && ls.contains("dir_link"),
        "{ls}"
    );
    assert!(ok(&d, &["status", "--porcelain"]).trim().is_empty());
}

#[cfg(unix)]
#[test]
fn switch_and_reset_hard_block_symlink_escape_and_dangling_overwrite() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = tempfile::tempdir().unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let d = tmp.path().join("repo");
    std::fs::create_dir_all(&d).unwrap();

    ok(&d, &["init", "-q", "-b", "main"]);
    std::fs::write(d.join("script.sh"), "#!/bin/sh\necho 1\n").unwrap();
    std::fs::set_permissions(d.join("script.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    ok(&d, &["add", "script.sh"]);
    ok(&d, &["commit", "-q", "-m", "main exec"]);

    ok(&d, &["checkout", "-q", "-b", "nested"]);
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("sub/pwned.txt"), "should not escape\n").unwrap();
    std::fs::set_permissions(d.join("script.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    ok(&d, &["add", "sub/pwned.txt", "script.sh"]);
    ok(&d, &["commit", "-q", "-m", "add nested and drop exec"]);

    ok(&d, &["checkout", "-q", "main"]);
    assert!(!d.join("sub").exists());

    // Place an untracked symlink pointing outside the worktree at `sub`.
    symlink(&outside, d.join("sub")).unwrap();
    let sw = run(&d, &["switch", "nested"]);
    assert!(
        !sw.status.success(),
        "switch must refuse to write through symlink ancestor `sub`"
    );
    assert!(
        !outside.join("pwned.txt").exists(),
        "symlink directory escape occurred during switch"
    );

    let rh = run(&d, &["reset", "--hard", "nested"]);
    assert!(
        !rh.status.success(),
        "reset --hard must refuse to write through symlink ancestor `sub`"
    );
    assert!(
        !outside.join("pwned.txt").exists(),
        "symlink directory escape occurred during reset --hard"
    );
    std::fs::remove_file(d.join("sub")).unwrap();

    // Place an untracked dangling symlink at `sub/pwned.txt` and ensure switch refuses overwrite.
    std::fs::create_dir_all(d.join("sub")).unwrap();
    symlink("dangling_nowhere", d.join("sub/pwned.txt")).unwrap();
    let sw_dang = run(&d, &["switch", "nested"]);
    assert!(
        !sw_dang.status.success(),
        "switch must refuse to overwrite untracked dangling symlink"
    );
    assert_eq!(
        std::fs::read_link(d.join("sub/pwned.txt")).unwrap(),
        Path::new("dangling_nowhere")
    );
    std::fs::remove_dir_all(d.join("sub")).unwrap();

    // Clean reset --hard to nested must downgrade script.sh from 100755 to 100644 on disk.
    ok(&d, &["reset", "--hard", "nested"]);
    assert_eq!(
        std::fs::metadata(d.join("script.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0,
        "reset --hard must clear stale +x when switching 100755 -> 100644"
    );
}

#[test]
fn merge_base_equal_timestamp_crisscross_is_deterministic() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("repo");
    std::fs::create_dir_all(&d).unwrap();
    ok(&d, &["init", "-q", "-b", "main"]);
    std::fs::write(d.join("base.txt"), "0\n").unwrap();
    ok(&d, &["add", "base.txt"]);
    ok(&d, &["commit", "-q", "-m", "root"]);

    ok(&d, &["checkout", "-q", "-b", "side"]);
    std::fs::write(d.join("side.txt"), "s\n").unwrap();
    ok(&d, &["add", "side.txt"]);
    ok(&d, &["commit", "-q", "-m", "b"]);
    let b = ok(&d, &["rev-parse", "HEAD"]).trim().to_string();

    ok(&d, &["checkout", "-q", "main"]);
    std::fs::write(d.join("main.txt"), "m\n").unwrap();
    ok(&d, &["add", "main.txt"]);
    ok(&d, &["commit", "-q", "-m", "a"]);
    let a = ok(&d, &["rev-parse", "HEAD"]).trim().to_string();

    ok(&d, &["checkout", "-q", "-b", "m1", &a]);
    ok(&d, &["merge", "-q", "--no-ff", "-m", "m1", &b]);
    ok(&d, &["checkout", "-q", "-b", "m2", &b]);
    ok(&d, &["merge", "-q", "--no-ff", "-m", "m2", &a]);

    let first = ok(&d, &["merge-base", "--all", "m1", "m2"]);
    for _ in 0..5 {
        assert_eq!(ok(&d, &["merge-base", "--all", "m1", "m2"]), first);
    }
    let lines: Vec<&str> = first.lines().collect();
    assert_eq!(lines.len(), 2, "{first}");
    assert!(lines.contains(&a.as_str()) && lines.contains(&b.as_str()));
}

#[cfg(unix)]
#[test]
fn stash_detects_aged_chmod_honors_filemode_false_and_symlink_to_file() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::time::{Duration, SystemTime};

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().join("repo");
    std::fs::create_dir_all(&d).unwrap();
    let old_time = SystemTime::now() - Duration::from_secs(60);

    std::fs::write(d.join("aged.sh"), "#!/bin/sh\necho aged\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("aged.sh"))
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    std::fs::write(d.join("exec.sh"), "#!/bin/sh\necho exec\n").unwrap();
    std::fs::set_permissions(d.join("exec.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink("target1", d.join("link")).unwrap();

    ok(&d, &["init", "-q", "-b", "main"]);
    ok(&d, &["add", "."]);
    ok(&d, &["commit", "-q", "-m", "initial"]);

    // 1. Mode-only chmod +x on an aged file (index_stat_matches() returns true!).
    std::fs::set_permissions(d.join("aged.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = ok(&d, &["stash", "push", "-m", "aged-chmod"]);
    assert!(
        out.contains("Saved working directory"),
        "mode-only chmod on aged file must be detected by stash push: {out}"
    );
    assert_eq!(
        std::fs::metadata(d.join("aged.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0
    );
    ok(&d, &["stash", "pop"]);
    assert_ne!(
        std::fs::metadata(d.join("aged.sh"))
            .unwrap()
            .permissions()
            .mode()
            & 0o111,
        0,
        "stash pop must restore mode-only chmod +x on aged file"
    );
    ok(&d, &["checkout", "--", "aged.sh"]);

    // 2. Symlink replaced by regular file with identical byte length.
    std::fs::remove_file(d.join("link")).unwrap();
    std::fs::write(d.join("link"), "target1").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(d.join("link"))
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    let out2 = ok(&d, &["stash", "push", "-m", "sym-to-file"]);
    assert!(
        out2.contains("Saved working directory"),
        "symlink->file typechange must be detected by stash push: {out2}"
    );
    assert!(
        std::fs::symlink_metadata(d.join("link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    ok(&d, &["stash", "pop"]);
    let link_meta = std::fs::symlink_metadata(d.join("link")).unwrap();
    assert!(
        link_meta.is_file() && !link_meta.file_type().is_symlink(),
        "stash pop must restore regular file over symlink"
    );
    assert_eq!(std::fs::read_to_string(d.join("link")).unwrap(), "target1");
    ok(&d, &["checkout", "--", "link"]);

    // 3. core.filemode=false must preserve 100755 when content is modified even if disk lacks +x.
    ok(&d, &["config", "core.filemode", "false"]);
    std::fs::set_permissions(d.join("exec.sh"), std::fs::Permissions::from_mode(0o644)).unwrap();
    std::fs::write(d.join("exec.sh"), "#!/bin/sh\necho exec v2\n").unwrap();
    ok(&d, &["stash", "push", "-m", "filemode-false"]);
    let ls = ok(&d, &["ls-tree", "refs/stash", "exec.sh"]);
    assert!(
        ls.starts_with("100755 blob "),
        "core.filemode=false must preserve 100755 in stash tree: {ls}"
    );
    ok(&d, &["stash", "pop"]);
    assert_eq!(
        std::fs::read_to_string(d.join("exec.sh")).unwrap(),
        "#!/bin/sh\necho exec v2\n"
    );
}
