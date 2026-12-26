//! Stock-Git oracle tests for client-side hook resolution (Issue #760).
//!
//! Verifies 1:1 parity with stock `git` for:
//! - `core.hooksPath` (relative to worktree root) in `arks push`
//! - `$GIT_COMMON_DIR/hooks` in linked worktrees (`arks worktree add` + `arks push`)
//! - Working-directory root (`GIT_WORK_TREE`) when pushing from a subdirectory
//! - `-c core.hooksPath=...` CLI override precedence over `config.worktree`
//! - `arks hook run` and `arks bugreport` honoring `core.hooksPath` and linked worktrees

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn has_stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn forward_slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

fn run_arks(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_AUTHOR_NAME", "Oracle Test")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
        .env("GIT_COMMITTER_NAME", "Oracle Test")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
        .output()
        .expect("spawn arks")
}

fn run_git(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_AUTHOR_NAME", "Oracle Test")
        .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
        .env("GIT_COMMITTER_NAME", "Oracle Test")
        .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
        .output()
        .expect("spawn git")
}

fn init_repo_with_remote(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let global_cfg = root.join("empty.gitconfig");
    fs::write(&global_cfg, "[maintenance]\n\tauto = false\n").unwrap();

    let remote = root.join("remote.git");
    let repo = root.join("repo");
    fs::create_dir_all(&remote).unwrap();
    fs::create_dir_all(&repo).unwrap();

    assert!(
        run_arks(
            &remote,
            &global_cfg,
            &["init", "--bare", "-q", "-b", "main"]
        )
        .status
        .success()
    );
    assert!(
        run_arks(&repo, &global_cfg, &["init", "-q", "-b", "main"])
            .status
            .success()
    );
    let remote_s = forward_slash(&remote);
    assert!(
        run_arks(&repo, &global_cfg, &["remote", "add", "origin", &remote_s])
            .status
            .success()
    );

    fs::write(repo.join("root_marker.txt"), "root\n").unwrap();
    assert!(
        run_arks(&repo, &global_cfg, &["add", "root_marker.txt"])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, &global_cfg, &["commit", "-q", "-m", "initial"])
            .status
            .success()
    );
    (repo, remote, global_cfg)
}

#[test]
fn pre_push_honors_relative_core_hooks_path_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, remote, gcfg) = init_repo_with_remote(tmp.path());

    let hooks_dir = repo.join(".hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    let hook = hooks_dir.join("pre-push");
    fs::write(&hook, "#!/bin/sh\necho blocked >&2\nexit 1\n").unwrap();
    make_executable(&hook);

    assert!(
        run_arks(&repo, &gcfg, &["config", "core.hooksPath", ".hooks"])
            .status
            .success()
    );

    if has_stock_git() {
        let g_block = run_git(&repo, &gcfg, &["push", "origin", "main"]);
        assert!(!g_block.status.success(), "stock git should block push");
        assert!(
            String::from_utf8_lossy(&g_block.stderr).contains("blocked"),
            "git stderr: {}",
            String::from_utf8_lossy(&g_block.stderr)
        );
    }

    let a_block = run_arks(&repo, &gcfg, &["push", "origin", "main"]);
    assert!(
        !a_block.status.success(),
        "arks push should block when core.hooksPath hook rejects"
    );
    assert!(
        String::from_utf8_lossy(&a_block.stderr).contains("blocked"),
        "arks stderr: {}",
        String::from_utf8_lossy(&a_block.stderr)
    );
    let remote_check = run_arks(
        &remote,
        &gcfg,
        &["rev-parse", "--verify", "refs/heads/main"],
    );
    assert!(
        !remote_check.status.success(),
        "remote main must not exist after rejected push"
    );

    let git_marker = tmp.path().join("git_marker.txt");
    let arks_marker = tmp.path().join("arks_marker.txt");

    if has_stock_git() {
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\nread line\nprintf '%s|%s|%s\\n' \"$1\" \"$2\" \"$line\" > \"{}\"\nexit 0\n",
                forward_slash(&git_marker)
            ),
        )
        .unwrap();
        make_executable(&hook);

        let g_ok = run_git(&repo, &gcfg, &["push", "origin", "main"]);
        assert!(
            g_ok.status.success(),
            "git push failed: {}",
            String::from_utf8_lossy(&g_ok.stderr)
        );

        fs::write(repo.join("root_marker.txt"), "second\n").unwrap();
        assert!(
            run_arks(&repo, &gcfg, &["add", "root_marker.txt"])
                .status
                .success()
        );
        assert!(
            run_arks(&repo, &gcfg, &["commit", "-q", "-m", "second"])
                .status
                .success()
        );
    }

    fs::write(
        &hook,
        format!(
            "#!/bin/sh\nread line\nprintf '%s|%s|%s\\n' \"$1\" \"$2\" \"$line\" > \"{}\"\nexit 0\n",
            forward_slash(&arks_marker)
        ),
    )
    .unwrap();
    make_executable(&hook);

    let a_ok = run_arks(&repo, &gcfg, &["push", "origin", "main"]);
    assert!(
        a_ok.status.success(),
        "arks push failed: {}",
        String::from_utf8_lossy(&a_ok.stderr)
    );

    let recorded = fs::read_to_string(&arks_marker).expect("arks pre-push hook did not run");
    assert!(
        recorded.starts_with("origin|") && recorded.contains("refs/heads/main"),
        "unexpected arks pre-push marker: {recorded:?}"
    );
    if has_stock_git() {
        let g_rec = fs::read_to_string(&git_marker).expect("git pre-push hook did not run");
        let g_prefix = g_rec.split_whitespace().next().unwrap_or("");
        let a_prefix = recorded.split_whitespace().next().unwrap_or("");
        assert_eq!(a_prefix, g_prefix, "remote/url/local_ref prefix mismatch");
    }
}

#[test]
fn pre_push_honors_common_dir_in_linked_worktree_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _remote, gcfg) = init_repo_with_remote(tmp.path());

    assert!(
        run_arks(&repo, &gcfg, &["push", "-u", "origin", "main"])
            .status
            .success()
    );

    let wt = tmp.path().join("wt");
    let wt_s = forward_slash(&wt);
    let wt_out = run_arks(&repo, &gcfg, &["worktree", "add", "-b", "feat", &wt_s]);
    assert!(
        wt_out.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&wt_out.stderr)
    );

    fs::write(wt.join("wt.txt"), "worktree change\n").unwrap();
    assert!(run_arks(&wt, &gcfg, &["add", "wt.txt"]).status.success());
    assert!(
        run_arks(&wt, &gcfg, &["commit", "-q", "-m", "wt commit"])
            .status
            .success()
    );

    let hooks_dir = repo.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    let hook = hooks_dir.join("pre-push");
    fs::write(&hook, "#!/bin/sh\necho common-dir-blocked >&2\nexit 1\n").unwrap();
    make_executable(&hook);

    if has_stock_git() {
        let g_block = run_git(&wt, &gcfg, &["push", "origin", "feat"]);
        assert!(!g_block.status.success());
        assert!(String::from_utf8_lossy(&g_block.stderr).contains("common-dir-blocked"));
    }

    let a_block = run_arks(&wt, &gcfg, &["push", "origin", "feat"]);
    assert!(
        !a_block.status.success(),
        "arks push in linked worktree must execute common-dir pre-push hook"
    );
    assert!(
        String::from_utf8_lossy(&a_block.stderr).contains("common-dir-blocked"),
        "stderr: {}",
        String::from_utf8_lossy(&a_block.stderr)
    );

    let wt_marker = tmp.path().join("wt_marker.txt");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntest -f root_marker.txt || {{ echo 'not at wt root' >&2; exit 2; }}\nprintf 'ran\\n' > \"{}\"\nexit 0\n",
            forward_slash(&wt_marker)
        ),
    )
    .unwrap();
    make_executable(&hook);

    let a_ok = run_arks(&wt, &gcfg, &["push", "origin", "feat"]);
    assert!(
        a_ok.status.success(),
        "arks push in linked worktree failed: {}",
        String::from_utf8_lossy(&a_ok.stderr)
    );
    assert_eq!(
        fs::read_to_string(&wt_marker).unwrap_or_default().trim(),
        "ran"
    );
}

#[test]
fn pre_push_from_subdirectory_runs_at_worktree_root_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _remote, gcfg) = init_repo_with_remote(tmp.path());

    let sub = repo.join("sub").join("nested");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("sub.txt"), "nested\n").unwrap();
    assert!(
        run_arks(&repo, &gcfg, &["add", "sub/nested/sub.txt"])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, &gcfg, &["commit", "-q", "-m", "sub"])
            .status
            .success()
    );

    let hooks_dir = repo.join(".hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    let probe = tmp.path().join("cwd_probe.txt");
    let hook = hooks_dir.join("pre-push");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntest -f root_marker.txt || {{ echo 'wrong cwd' >&2; exit 3; }}\nprintf 'ok\\n' > \"{}\"\nexit 0\n",
            forward_slash(&probe)
        ),
    )
    .unwrap();
    make_executable(&hook);
    assert!(
        run_arks(&repo, &gcfg, &["config", "core.hooksPath", ".hooks"])
            .status
            .success()
    );

    if has_stock_git() {
        let g_ok = run_git(&sub, &gcfg, &["push", "origin", "main"]);
        assert!(
            g_ok.status.success(),
            "stock git push from subdir failed: {}",
            String::from_utf8_lossy(&g_ok.stderr)
        );
        assert!(probe.is_file());
        fs::remove_file(&probe).unwrap();

        fs::write(sub.join("sub.txt"), "nested 2\n").unwrap();
        assert!(
            run_arks(&repo, &gcfg, &["add", "sub/nested/sub.txt"])
                .status
                .success()
        );
        assert!(
            run_arks(&repo, &gcfg, &["commit", "-q", "-m", "sub2"])
                .status
                .success()
        );
    }

    let a_ok = run_arks(&sub, &gcfg, &["push", "origin", "main"]);
    assert!(
        a_ok.status.success(),
        "arks push from subdir failed: {}",
        String::from_utf8_lossy(&a_ok.stderr)
    );
    assert_eq!(fs::read_to_string(&probe).unwrap_or_default().trim(), "ok");
}

#[test]
fn pre_push_cli_c_hooks_path_overrides_worktree_config_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _remote, gcfg) = init_repo_with_remote(tmp.path());

    let wt = tmp.path().join("wt");
    let wt_s = forward_slash(&wt);
    assert!(
        run_arks(&repo, &gcfg, &["worktree", "add", "-b", "wt-cfg", &wt_s])
            .status
            .success()
    );

    let block_dir = tmp.path().join("block_hooks");
    let allow_dir = tmp.path().join("allow_hooks");
    fs::create_dir_all(&block_dir).unwrap();
    fs::create_dir_all(&allow_dir).unwrap();

    let block_hook = block_dir.join("pre-push");
    fs::write(
        &block_hook,
        "#!/bin/sh\necho blocked-by-wt-cfg >&2\nexit 1\n",
    )
    .unwrap();
    make_executable(&block_hook);

    let allow_marker = tmp.path().join("allow_override.txt");
    let allow_hook = allow_dir.join("pre-push");
    fs::write(
        &allow_hook,
        format!(
            "#!/bin/sh\nprintf 'override\\n' > \"{}\"\nexit 0\n",
            forward_slash(&allow_marker)
        ),
    )
    .unwrap();
    make_executable(&allow_hook);

    assert!(
        run_arks(
            &repo,
            &gcfg,
            &["config", "--local", "extensions.worktreeConfig", "true"]
        )
        .status
        .success()
    );
    let block_s = forward_slash(&block_dir);
    assert!(
        run_arks(
            &wt,
            &gcfg,
            &["config", "--worktree", "core.hooksPath", &block_s]
        )
        .status
        .success()
    );

    let allow_arg = format!("core.hooksPath={}", forward_slash(&allow_dir));
    if has_stock_git() {
        let g_ok = run_git(&wt, &gcfg, &["-c", &allow_arg, "push", "origin", "wt-cfg"]);
        assert!(
            g_ok.status.success(),
            "stock git -c override failed: {}",
            String::from_utf8_lossy(&g_ok.stderr)
        );
        assert!(allow_marker.is_file());
        fs::remove_file(&allow_marker).unwrap();

        fs::write(wt.join("extra.txt"), "extra\n").unwrap();
        assert!(run_arks(&wt, &gcfg, &["add", "extra.txt"]).status.success());
        assert!(
            run_arks(&wt, &gcfg, &["commit", "-q", "-m", "extra"])
                .status
                .success()
        );
    }

    let a_ok = run_arks(&wt, &gcfg, &["-c", &allow_arg, "push", "origin", "wt-cfg"]);
    assert!(
        a_ok.status.success(),
        "arks -c core.hooksPath must override config.worktree: {}",
        String::from_utf8_lossy(&a_ok.stderr)
    );
    assert_eq!(
        fs::read_to_string(&allow_marker).unwrap_or_default().trim(),
        "override"
    );
}

#[test]
fn hook_run_and_bugreport_honor_hooks_path_and_linked_worktree_oracle() {
    let tmp = tempfile::tempdir().unwrap();
    let (repo, _remote, gcfg) = init_repo_with_remote(tmp.path());

    let hooks_dir = repo.join(".hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    let marker = tmp.path().join("hook_run_marker.txt");
    let hook = hooks_dir.join("pre-push");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntest -f root_marker.txt || exit 2\nprintf '%s|%s\\n' \"$1\" \"$2\" > \"{}\"\necho hook-err >&2\nexit 0\n",
            forward_slash(&marker)
        ),
    )
    .unwrap();
    make_executable(&hook);
    assert!(
        run_arks(&repo, &gcfg, &["config", "core.hooksPath", ".hooks"])
            .status
            .success()
    );

    if has_stock_git() {
        let g_run = run_git(
            &repo,
            &gcfg,
            &["hook", "run", "pre-push", "--", "origin", "url1"],
        );
        assert!(
            g_run.status.success(),
            "stock git hook run failed: {}",
            String::from_utf8_lossy(&g_run.stderr)
        );
        assert_eq!(
            fs::read_to_string(&marker).unwrap_or_default().trim(),
            "origin|url1"
        );
        fs::remove_file(&marker).unwrap();
    }

    let a_run = run_arks(
        &repo,
        &gcfg,
        &["hook", "run", "pre-push", "--", "origin", "url2"],
    );
    assert!(
        a_run.status.success(),
        "arks hook run failed: {}",
        String::from_utf8_lossy(&a_run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&a_run.stderr).contains("hook-err"),
        "arks hook run must forward hook stderr: {}",
        String::from_utf8_lossy(&a_run.stderr)
    );
    assert_eq!(
        fs::read_to_string(&marker).unwrap_or_default().trim(),
        "origin|url2"
    );

    // Linked worktree with default common-dir hook (unset core.hooksPath).
    assert!(
        run_arks(&repo, &gcfg, &["config", "--unset", "core.hooksPath"])
            .status
            .success()
    );
    let common_hook = repo.join(".git").join("hooks").join("pre-commit");
    fs::write(
        &common_hook,
        "#!/bin/sh\necho common-hook-ran >&2\nexit 0\n",
    )
    .unwrap();
    make_executable(&common_hook);

    let wt = tmp.path().join("wt2");
    let wt_s = forward_slash(&wt);
    assert!(
        run_arks(&repo, &gcfg, &["worktree", "add", "-b", "wt-hook", &wt_s])
            .status
            .success()
    );

    let wt_run = run_arks(&wt, &gcfg, &["hook", "run", "pre-commit"]);
    assert!(
        wt_run.status.success(),
        "arks hook run in linked worktree failed: {}",
        String::from_utf8_lossy(&wt_run.stderr)
    );
    assert!(String::from_utf8_lossy(&wt_run.stderr).contains("common-hook-ran"));

    // bugreport should list hooks from core.hooksPath under [Enabled Hooks].
    assert!(
        run_arks(&repo, &gcfg, &["config", "core.hooksPath", ".hooks"])
            .status
            .success()
    );
    let report_dir = tmp.path().join("reports");
    fs::create_dir_all(&report_dir).unwrap();
    let report_out = run_arks(
        &repo,
        &gcfg,
        &[
            "bugreport",
            "-o",
            &forward_slash(&report_dir),
            "-s",
            "fixed",
        ],
    );
    assert!(
        report_out.status.success(),
        "arks bugreport failed: {}",
        String::from_utf8_lossy(&report_out.stderr)
    );
    let report_body = fs::read_to_string(report_dir.join("git-bugreport-fixed.txt")).unwrap();
    assert!(
        report_body.contains("[Enabled Hooks]\npre-push"),
        "bugreport did not list pre-push from core.hooksPath:\n{report_body}"
    );
}
