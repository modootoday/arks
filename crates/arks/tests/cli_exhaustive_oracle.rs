//! Exhaustive 1:1 CLI compatibility & stock-Git oracle test suite (v1.7.0, X1-X6).
//!
//! Covers:
//! - X1: Symlink-faithful staging (`0o120000`, `read_link`, broken symlinks) vs stock `git`
//! - X2: Machine-readable `status` (`--porcelain`, `--porcelain=v2`, `--short`, `-s`, `-z`) banner purity
//! - X3: Complete `git(1) §OPTIONS` global flags + `--git-dir` / `--work-tree` / `--bare`
//! - X4: Unborn HEAD edge parity (`checkout -b`, `switch -c`, `log`, `log --all`, `status`)
//! - X5: Subcommand `--help` / `-h` (preserving `grep -h`) and `arks help <cmd>`
//! - X6: Subdir/spaces, merge-conflict state machine, and pipe/stdin plumbing matrix

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Oracle Test")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
        .env("GIT_COMMITTER_NAME", "Oracle Test")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
        .output()
        .expect("spawn arks")
}

fn run_arks_stdin(cwd: &Path, args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_AUTHOR_NAME", "Oracle Test")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
        .env("GIT_COMMITTER_NAME", "Oracle Test")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
        .spawn()
        .expect("spawn arks");
    if let Some(mut si) = child.stdin.take() {
        si.write_all(stdin_bytes).expect("write stdin");
    }
    child.wait_with_output().expect("wait arks")
}

fn has_stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_git(cwd: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Oracle Test")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
        .env("GIT_COMMITTER_NAME", "Oracle Test")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
        .output()
        .expect("spawn git")
}

fn init_repo(dir: &Path) {
    let o = run_arks(dir, &["init", "-b", "main"]);
    assert!(
        o.status.success(),
        "arks init failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    let _ = run_arks(dir, &["config", "user.name", "Oracle Test"]);
    let _ = run_arks(dir, &["config", "user.email", "oracle@example.com"]);
}

#[cfg(unix)]
#[test]
fn x1_symlink_staging_and_mode_120000_exact_stock_git_parity() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());

    fs::write(td.path().join("run.sh"), "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(td.path().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("run.sh", td.path().join("link.sh")).unwrap();
    symlink("nonexistent/target", td.path().join("broken.lnk")).unwrap();

    let add = run_arks(td.path(), &["add", "."]);
    assert!(
        add.status.success(),
        "arks add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );
    let commit = run_arks(td.path(), &["commit", "-m", "symlinks and exec"]);
    assert!(
        commit.status.success(),
        "arks commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );

    let lst = run_arks(td.path(), &["ls-tree", "HEAD"]);
    assert!(lst.status.success());
    let lst_out = String::from_utf8_lossy(&lst.stdout);
    assert!(
        lst_out.contains("120000 blob ") && lst_out.contains("\tlink.sh\n"),
        "link.sh must be staged as 120000 symlink, got:\n{lst_out}"
    );
    assert!(
        lst_out.contains("120000 blob ") && lst_out.contains("\tbroken.lnk\n"),
        "broken.lnk must be staged as 120000 symlink, got:\n{lst_out}"
    );
    assert!(
        lst_out.contains("100755 blob ") && lst_out.contains("\trun.sh\n"),
        "run.sh must be staged as 100755 executable, got:\n{lst_out}"
    );

    if has_stock_git() {
        let g_st = run_git(td.path(), &["status", "--short"]);
        assert!(g_st.status.success());
        assert_eq!(
            String::from_utf8_lossy(&g_st.stdout).trim(),
            "",
            "stock git must see clean working tree after arks add+commit of symlinks, got: {:?}",
            String::from_utf8_lossy(&g_st.stdout)
        );
        let g_di = run_git(td.path(), &["diff-index", "HEAD"]);
        assert!(g_di.status.success());
        assert_eq!(
            String::from_utf8_lossy(&g_di.stdout).trim(),
            "",
            "stock git diff-index HEAD must be empty"
        );
        let g_fsck = run_git(td.path(), &["fsck", "--full", "--strict"]);
        assert!(
            g_fsck.status.success(),
            "stock git fsck failed: {}",
            String::from_utf8_lossy(&g_fsck.stderr)
        );
    }
}

#[test]
fn x2_porcelain_and_short_status_zero_banner_pollution() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());
    fs::write(td.path().join("a.txt"), "hello\n").unwrap();
    assert!(run_arks(td.path(), &["add", "a.txt"]).status.success());
    assert!(
        run_arks(td.path(), &["commit", "-m", "c1"])
            .status
            .success()
    );
    fs::write(td.path().join("a.txt"), "changed\n").unwrap();
    fs::write(td.path().join("untracked.txt"), "u\n").unwrap();

    for flags in [
        &["status", "--porcelain"][..],
        &["status", "--porcelain=v1"][..],
        &["status", "--porcelain=v2"][..],
        &["status", "--porcelain=v2", "--branch"][..],
        &["status", "--short"][..],
        &["status", "-s"][..],
        &["status", "-z"][..],
    ] {
        let o = run_arks(td.path(), flags);
        assert!(o.status.success(), "arks {flags:?} failed");
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(
            !out.contains("=== Git") && !out.contains("=== Forge"),
            "machine-readable {flags:?} MUST NOT emit human banners, got:\n{out}"
        );
    }
}

#[test]
fn x3_global_git_options_and_git_dir_work_tree_parity() {
    let td = tempfile::tempdir().unwrap();
    let repo_dir = td.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    init_repo(&repo_dir);
    fs::write(repo_dir.join("f.txt"), "v1\n").unwrap();
    assert!(run_arks(&repo_dir, &["add", "f.txt"]).status.success());
    assert!(
        run_arks(&repo_dir, &["commit", "-m", "init"])
            .status
            .success()
    );

    let outside = td.path();
    let gd_arg = format!("--git-dir={}", repo_dir.join(".git").display());
    let wt_arg = format!("--work-tree={}", repo_dir.display());
    let c_attached = format!("-C{}", repo_dir.display());

    // Version, path queries, and post-global --version
    for args in [
        vec!["-v"],
        vec!["--exec-path"],
        vec!["--html-path"],
        vec!["--man-path"],
        vec!["--info-path"],
        vec!["-C", repo_dir.to_str().unwrap(), "--version"],
        vec![c_attached.as_str(), "--version"],
        vec!["-c", "user.name=Test", "--version"],
        vec!["--literal-pathspecs", "--version"],
        vec!["--glob-pathspecs", "--version"],
        vec!["--noglob-pathspecs", "--version"],
        vec!["--icase-pathspecs", "--version"],
        vec!["--no-replace-objects", "--version"],
        vec!["--namespace=ns1", "--version"],
        vec!["--no-pager", "--no-optional-locks", "--version"],
        vec!["--bare", "--version"],
    ] {
        let o = run_arks(outside, &args);
        assert!(
            o.status.success(),
            "global option {args:?} failed: stderr={}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
            "global option {args:?} returned empty stdout"
        );
    }

    // --git-dir + --work-tree from outside the repo
    let o = run_arks(outside, &[&gd_arg, &wt_arg, "status", "--short"]);
    assert!(
        o.status.success(),
        "--git-dir + --work-tree status failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "");

    // --config-env resolution
    let o = Command::new(arks_bin())
        .args([
            "--config-env=custom.probe=ARKS_TEST_CFG_VAL",
            "config",
            "--get",
            "custom.probe",
        ])
        .current_dir(&repo_dir)
        .env("ARKS_TEST_CFG_VAL", "hello-from-env")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "--config-env failed: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hello-from-env");
}

#[test]
fn x4_unborn_head_checkout_b_switch_c_and_log_parity() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());

    // `arks log` on unborn HEAD must exit 128 like stock git
    let log = run_arks(td.path(), &["log"]);
    assert_eq!(
        log.status.code(),
        Some(128),
        "unborn HEAD log must exit 128, got {:?} stderr={}",
        log.status.code(),
        String::from_utf8_lossy(&log.stderr)
    );

    // `arks log --all` on empty repo must exit 0
    let log_all = run_arks(td.path(), &["log", "--all"]);
    assert!(log_all.status.success());

    // `arks checkout -b feat` on unborn HEAD must succeed (rc=0)
    let co = run_arks(td.path(), &["checkout", "-b", "feat"]);
    assert!(
        co.status.success(),
        "unborn checkout -b feat failed: {}",
        String::from_utf8_lossy(&co.stderr)
    );
    let head = fs::read_to_string(td.path().join(".git/HEAD")).unwrap();
    assert_eq!(head.trim(), "ref: refs/heads/feat");

    // `arks switch -c topic` on unborn HEAD must succeed (rc=0)
    let sw = run_arks(td.path(), &["switch", "-c", "topic"]);
    assert!(
        sw.status.success(),
        "unborn switch -c topic failed: {}",
        String::from_utf8_lossy(&sw.stderr)
    );
    let head2 = fs::read_to_string(td.path().join(".git/HEAD")).unwrap();
    assert_eq!(head2.trim(), "ref: refs/heads/topic");
}

#[test]
fn x5_subcommand_help_and_help_cmd_consistency() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());
    fs::write(td.path().join("g.txt"), "needle here\n").unwrap();
    assert!(run_arks(td.path(), &["add", "g.txt"]).status.success());
    assert!(run_arks(td.path(), &["commit", "-m", "g"]).status.success());

    for cmd in [
        "init",
        "status",
        "add",
        "commit",
        "diff",
        "log",
        "branch",
        "checkout",
        "switch",
        "merge",
        "rebase",
        "stash",
        "tag",
        "push",
        "pull",
        "fetch",
        "remote",
        "rev-parse",
        "ls-files",
        "cat-file",
        "fsck",
    ] {
        for flag in ["--help", "-h"] {
            let o = run_arks(td.path(), &[cmd, flag]);
            assert!(
                o.status.success(),
                "arks {cmd} {flag} failed: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            let out = String::from_utf8_lossy(&o.stdout);
            assert!(
                out.contains("usage:") && out.contains(cmd),
                "arks {cmd} {flag} missing usage line: {out}"
            );
        }
        let h = run_arks(td.path(), &["help", cmd]);
        assert!(h.status.success(), "arks help {cmd} failed");
        assert!(
            String::from_utf8_lossy(&h.stdout).contains(cmd),
            "arks help {cmd} did not describe {cmd}"
        );
    }

    // `grep -h` MUST still mean `--no-filename` (not help!)
    let gr = run_arks(td.path(), &["grep", "-h", "needle"]);
    assert!(gr.status.success(), "arks grep -h needle failed");
    assert_eq!(String::from_utf8_lossy(&gr.stdout).trim(), "needle here");
}

#[test]
fn x6_merge_conflict_state_machine_and_subdir_spaces_parity() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());
    let sub = td.path().join("sub dir");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("hello world.txt"), "base\nline2\n").unwrap();
    assert!(run_arks(td.path(), &["add", "."]).status.success());
    assert!(
        run_arks(td.path(), &["commit", "-m", "base"])
            .status
            .success()
    );

    // Subdir relative path checks
    let pfx = run_arks(&sub, &["rev-parse", "--show-prefix"]);
    assert!(pfx.status.success());
    assert_eq!(String::from_utf8_lossy(&pfx.stdout), "sub dir/\n");
    let lsf = run_arks(&sub, &["ls-files"]);
    assert!(lsf.status.success());
    assert_eq!(
        String::from_utf8_lossy(&lsf.stdout).trim(),
        "hello world.txt"
    );

    // Create conflicting branch
    assert!(
        run_arks(td.path(), &["checkout", "-b", "side"])
            .status
            .success()
    );
    fs::write(sub.join("hello world.txt"), "side\nline2\n").unwrap();
    assert!(
        run_arks(td.path(), &["commit", "-am", "side"])
            .status
            .success()
    );
    assert!(run_arks(td.path(), &["checkout", "main"]).status.success());
    fs::write(sub.join("hello world.txt"), "main\nline2\n").unwrap();
    assert!(
        run_arks(td.path(), &["commit", "-am", "main"])
            .status
            .success()
    );

    let m = run_arks(td.path(), &["merge", "side"]);
    assert!(
        !m.status.success(),
        "conflicting merge must return non-zero"
    );

    let st = run_arks(td.path(), &["status", "--porcelain=v2"]);
    assert!(st.status.success());
    let st_out = String::from_utf8_lossy(&st.stdout);
    assert!(
        st_out.starts_with("u UU "),
        "conflict porcelain=v2 must start with `u UU ` without banners, got:\n{st_out}"
    );
    if has_stock_git() {
        let g_st = run_git(td.path(), &["status", "--porcelain=v2"]);
        assert_eq!(st_out, String::from_utf8_lossy(&g_st.stdout));
    }

    let ab = run_arks(td.path(), &["merge", "--abort"]);
    assert!(
        ab.status.success(),
        "merge --abort failed: {}",
        String::from_utf8_lossy(&ab.stderr)
    );
    if has_stock_git() {
        assert!(
            run_git(td.path(), &["fsck", "--full", "--strict"])
                .status
                .success()
        );
    }
}

#[test]
fn x6_plumbing_and_pipe_stdin_oracle_matrix() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());
    fs::write(td.path().join(".gitattributes"), "*.txt text eol=lf\n").unwrap();
    fs::write(td.path().join(".gitignore"), "*.log\n").unwrap();
    fs::write(
        td.path().join(".mailmap"),
        "Canonical Name <canon@example.com> <oracle@example.com>\n",
    )
    .unwrap();
    fs::write(td.path().join("doc.txt"), "alpha\nbeta\n").unwrap();
    assert!(run_arks(td.path(), &["add", "."]).status.success());
    assert!(
        run_arks(td.path(), &["commit", "-m", "initial"])
            .status
            .success()
    );
    assert!(
        run_arks(td.path(), &["tag", "-a", "v0.1", "-m", "release 0.1"])
            .status
            .success()
    );

    // hash-object --stdin -w
    let ho = run_arks_stdin(
        td.path(),
        &["hash-object", "-w", "--stdin"],
        b"plumbing payload\n",
    );
    assert!(ho.status.success());
    let oid = String::from_utf8_lossy(&ho.stdout).trim().to_string();
    assert_eq!(oid.len(), 40);

    // cat-file --batch
    let cf = run_arks_stdin(
        td.path(),
        &["cat-file", "--batch"],
        format!("{oid}\n").as_bytes(),
    );
    assert!(cf.status.success());
    let cf_out = String::from_utf8_lossy(&cf.stdout);
    assert!(cf_out.contains(&format!("{oid} blob 17\nplumbing payload\n")));

    // mktree + commit-tree + update-ref --stdin
    let mt = run_arks_stdin(
        td.path(),
        &["mktree"],
        format!("100644 blob {oid}\tfrom_mktree.txt\n").as_bytes(),
    );
    assert!(mt.status.success());
    let tree_oid = String::from_utf8_lossy(&mt.stdout).trim().to_string();
    assert_eq!(tree_oid.len(), 40);

    let ct = run_arks_stdin(td.path(), &["commit-tree", &tree_oid], b"plumbing commit\n");
    assert!(ct.status.success());
    let commit_oid = String::from_utf8_lossy(&ct.stdout).trim().to_string();
    assert_eq!(commit_oid.len(), 40);

    let ur = run_arks_stdin(
        td.path(),
        &["update-ref", "--stdin"],
        format!("create refs/heads/plumbing-branch {commit_oid}\n").as_bytes(),
    );
    assert!(ur.status.success());

    // mktag
    let tag_input = format!(
        "object {commit_oid}\ntype commit\ntag plumbing-tag\ntagger Oracle Test <oracle@example.com> 1700000000 +0000\n\nplumbing tag\n"
    );
    let mkt = run_arks_stdin(td.path(), &["mktag"], tag_input.as_bytes());
    assert!(
        mkt.status.success(),
        "mktag failed: {}",
        String::from_utf8_lossy(&mkt.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&mkt.stdout).trim().len(), 40);

    // check-ignore --stdin, check-attr, check-mailmap
    let ci = run_arks_stdin(td.path(), &["check-ignore", "--stdin"], b"debug.log\n");
    assert!(ci.status.success());
    assert_eq!(String::from_utf8_lossy(&ci.stdout).trim(), "debug.log");

    let ca = run_arks(td.path(), &["check-attr", "eol", "--", "doc.txt"]);
    assert!(ca.status.success());
    assert!(String::from_utf8_lossy(&ca.stdout).contains("eol: lf"));

    let cm = run_arks(td.path(), &["check-mailmap", "Old <oracle@example.com>"]);
    assert!(cm.status.success());
    assert!(String::from_utf8_lossy(&cm.stdout).contains("Canonical Name <canon@example.com>"));

    // stripspace, interpret-trailers, patch-id, mailinfo
    let ss = run_arks_stdin(td.path(), &["stripspace"], b"  hello   \n\n\nworld  \n\n");
    assert!(ss.status.success());
    assert_eq!(String::from_utf8_lossy(&ss.stdout), "  hello\n\nworld\n");

    let it = run_arks_stdin(
        td.path(),
        &[
            "interpret-trailers",
            "--trailer",
            "Signed-off-by: Alice <a@b.c>",
        ],
        b"subject line\n",
    );
    assert!(it.status.success());
    assert!(String::from_utf8_lossy(&it.stdout).contains("Signed-off-by: Alice <a@b.c>"));

    let pi = run_arks_stdin(
        td.path(),
        &["patch-id"],
        b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n",
    );
    assert!(pi.status.success());
    assert_eq!(
        String::from_utf8_lossy(&pi.stdout)
            .split_whitespace()
            .next()
            .unwrap()
            .len(),
        40
    );

    // annotate, describe, count-objects, for-each-ref, diff-index, show-branch, rerere status, fsck
    for cmd in [
        &["annotate", "doc.txt"][..],
        &["describe", "--tags"][..],
        &["count-objects"][..],
        &["for-each-ref"][..],
        &["diff-index", "HEAD"][..],
        &["show-branch"][..],
        &["rerere", "status"][..],
        &["fsck", "--full", "--strict"][..],
    ] {
        let o = run_arks(td.path(), cmd);
        assert!(
            o.status.success(),
            "arks {cmd:?} failed: stderr={}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    // merge-file 3-way clean merge
    let base = td.path().join("mf_base.txt");
    let ours = td.path().join("mf_ours.txt");
    let theirs = td.path().join("mf_theirs.txt");
    fs::write(&base, "line1\nline2\nline3\n").unwrap();
    fs::write(&ours, "LINE1\nline2\nline3\n").unwrap();
    fs::write(&theirs, "line1\nline2\nLINE3\n").unwrap();
    let mf = run_arks(
        td.path(),
        &[
            "merge-file",
            "-p",
            ours.to_str().unwrap(),
            base.to_str().unwrap(),
            theirs.to_str().unwrap(),
        ],
    );
    assert!(mf.status.success());
    assert_eq!(String::from_utf8_lossy(&mf.stdout), "LINE1\nline2\nLINE3\n");
}

#[test]
fn config_git_grammar_emits_raw_output_and_exact_exit_without_overlap_banners() {
    let td = tempfile::tempdir().unwrap();
    init_repo(td.path());

    let set = run_arks(td.path(), &["config", "user.name", "Alice"]);
    assert!(set.status.success());
    assert_eq!(String::from_utf8_lossy(&set.stdout), "");

    let get_flag = run_arks(td.path(), &["config", "--get", "user.name"]);
    assert!(get_flag.status.success());
    assert_eq!(String::from_utf8_lossy(&get_flag.stdout), "Alice\n");

    let get_pos = run_arks(td.path(), &["config", "user.name"]);
    assert!(get_pos.status.success());
    assert_eq!(String::from_utf8_lossy(&get_pos.stdout), "Alice\n");

    let list = run_arks(td.path(), &["config", "--list", "--local"]);
    assert!(list.status.success());
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        !list_out.contains("=== Git") && !list_out.contains("=== Forge"),
        "config --list MUST NOT emit overlap banners, got:\n{list_out}"
    );
    assert!(list_out.contains("user.name=Alice"));

    let missing = run_arks(td.path(), &["config", "--get", "missing.key"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&missing.stdout), "");
}
