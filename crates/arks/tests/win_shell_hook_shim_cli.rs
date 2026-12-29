//! Integration tests for cross-platform shell/hook/bisect/shim resolution:
//! - `pre-push` `#!/bin/sh` hook execution (`F-R17-029`)
//! - `commit --amend` with `GIT_EDITOR=true` (`F-R8-012`)
//! - `bisect run sh -c "grep ..."` (`F-R9-013`)
//! - `arks shim` hardlink/copy detection for `status`, `install`, `uninstall`

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn minimal_path_without_git_posix() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let filtered: Vec<_> = std::env::split_paths(&current)
            .filter(|dir| {
                let s = dir.to_string_lossy().to_ascii_lowercase();
                !s.contains("\\git\\") && !dir.join("sh.exe").is_file()
            })
            .collect();
        std::env::join_paths(filtered).ok()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn run_arks(dir: &Path, personality: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", personality)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Win Shell Test")
        .env("GIT_AUTHOR_EMAIL", "winshell@example.invalid")
        .env("GIT_COMMITTER_NAME", "Win Shell Test")
        .env("GIT_COMMITTER_EMAIL", "winshell@example.invalid");
    if let Some(path) = minimal_path_without_git_posix() {
        cmd.env("PATH", path);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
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

/// A hook gets `GIT_DIR`, and with paths `GIT_INDEX_FILE`, in a form that stock Git
/// takes, on Windows too.
#[test]
fn stock_git_stages_in_a_pre_commit_hook() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for form in [&["--", "f.txt"][..], &["-a"], &[]] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        fs::create_dir_all(&repo).unwrap();
        let ok = |args: &[&str]| {
            let out = run_arks(&repo, "git", args, &[]);
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(out.status.success(), "{form:?}, {args:?}: {stderr}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        ok(&["init", "-q", "-b", "main"]);
        fs::write(repo.join("f.txt"), "one\n").unwrap();
        ok(&["add", "f.txt"]);
        ok(&["commit", "-q", "-m", "base"]);

        let hook = repo.join(".git").join("hooks").join("pre-commit");
        fs::create_dir_all(hook.parent().unwrap()).unwrap();
        fs::write(&hook, "#!/bin/sh\necho h > h.txt\ngit add h.txt\n").unwrap();
        make_executable(&hook);

        fs::write(repo.join("f.txt"), "two\n").unwrap();
        if form.is_empty() {
            ok(&["add", "f.txt"]);
        }
        ok(&[&["commit", "-q", "-m", "one"], form].concat());
        let committed = ok(&["ls-tree", "--name-only", "HEAD"]);
        assert_eq!(committed, "f.txt\nh.txt\n", "{form:?}");
        assert_eq!(ok(&["show", "HEAD:f.txt"]).trim_end(), "two", "{form:?}");
    }
}

#[test]
fn pre_push_sh_hook_runs_and_enforces_exit_code() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("remote.git");
    let repo = tmp.path().join("local");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&repo).unwrap();

    assert!(
        run_arks(&bare, "git", &["init", "--bare", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );

    let bare_str = bare.to_str().unwrap();
    assert!(
        run_arks(&repo, "git", &["remote", "add", "origin", bare_str], &[])
            .status
            .success()
    );

    fs::write(repo.join("file.txt"), "hello\n").unwrap();
    assert!(
        run_arks(&repo, "git", &["add", "file.txt"], &[])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, "git", &["commit", "-q", "-m", "initial"], &[])
            .status
            .success()
    );

    let hooks_dir = repo.join(".git").join("hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    let marker = tmp.path().join("pre_push_marker.txt");
    let marker_norm = marker.to_string_lossy().replace('\\', "/");
    let hook_path = hooks_dir.join("pre-push");
    fs::write(
        &hook_path,
        format!(
            "#!/bin/sh\nread line\nprintf '%s|%s|%s\\n' \"$1\" \"$2\" \"$line\" > \"{marker_norm}\"\nexit 0\n"
        ),
    )
    .unwrap();
    make_executable(&hook_path);

    let push_ok = run_arks(&repo, "git", &["push", "origin", "main"], &[]);
    assert!(
        push_ok.status.success(),
        "push with passing pre-push hook failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&push_ok.stdout),
        String::from_utf8_lossy(&push_ok.stderr)
    );
    let recorded = fs::read_to_string(&marker).expect("pre-push hook did not write marker");
    assert!(
        recorded.contains("origin|") && recorded.contains("refs/heads/main"),
        "unexpected pre-push marker content: {recorded}"
    );

    // Second commit with failing pre-push hook must abort push.
    fs::write(repo.join("file.txt"), "second\n").unwrap();
    assert!(
        run_arks(&repo, "git", &["add", "file.txt"], &[])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, "git", &["commit", "-q", "-m", "second"], &[])
            .status
            .success()
    );
    fs::write(&hook_path, "#!/bin/sh\nexit 1\n").unwrap();
    make_executable(&hook_path);

    let push_fail = run_arks(&repo, "git", &["push", "origin", "main"], &[]);
    assert!(!push_fail.status.success());
    let stderr = String::from_utf8_lossy(&push_fail.stderr);
    assert!(
        stderr.contains("failed to push some refs"),
        "expected failed push error, got: {stderr}"
    );
}

#[test]
fn commit_amend_runs_posix_true_editor_via_resolved_sh() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        run_arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    assert!(
        run_arks(&repo, "git", &["add", "a.txt"], &[])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, "git", &["commit", "-q", "-m", "seed"], &[])
            .status
            .success()
    );

    let amend = run_arks(
        &repo,
        "git",
        &["commit", "--amend"],
        &[("ARKS_EDITOR", ""), ("GIT_EDITOR", "true"), ("EDITOR", "")],
    );
    assert!(
        amend.status.success(),
        "commit --amend with GIT_EDITOR=true failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&amend.stdout),
        String::from_utf8_lossy(&amend.stderr)
    );
}

#[test]
fn bisect_run_sh_grep_works_without_git_posix_on_path() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        run_arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );

    for (msg, body) in [
        ("c1 good", "ok 1\n"),
        ("c2 bad", "broken 2\n"),
        ("c3 bad", "broken 3\n"),
    ] {
        fs::write(repo.join("bisect_val.txt"), body).unwrap();
        assert!(
            run_arks(&repo, "git", &["add", "bisect_val.txt"], &[])
                .status
                .success()
        );
        assert!(
            run_arks(&repo, "git", &["commit", "-q", "-m", msg], &[])
                .status
                .success()
        );
    }

    assert!(
        run_arks(&repo, "git", &["bisect", "start", "HEAD", "HEAD~2"], &[])
            .status
            .success()
    );

    let run = run_arks(
        &repo,
        "git",
        &[
            "bisect",
            "run",
            "sh",
            "-c",
            "grep -q \"^ok \" bisect_val.txt",
        ],
        &[],
    );
    assert!(
        run.status.success(),
        "bisect run sh -c grep failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(
        out.replace('\'', "").contains("is the first bad commit"),
        "expected first bad commit message, got: {out}"
    );
}

#[test]
fn bisect_run_succeeds_with_core_autocrlf_true_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        run_arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    assert!(
        run_arks(&repo, "git", &["config", "core.autocrlf", "true"], &[])
            .status
            .success()
    );

    for (msg, body) in [
        ("c1 good", "ok 1\n"),
        ("c2 bad", "broken 2\n"),
        ("c3 bad", "broken 3\n"),
    ] {
        fs::write(repo.join("bisect_val.txt"), body).unwrap();
        assert!(
            run_arks(&repo, "git", &["add", "bisect_val.txt"], &[])
                .status
                .success()
        );
        assert!(
            run_arks(&repo, "git", &["commit", "-q", "-m", msg], &[])
                .status
                .success()
        );
    }

    let start = run_arks(&repo, "git", &["bisect", "start", "HEAD", "HEAD~2"], &[]);
    assert!(
        start.status.success(),
        "bisect start failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&start.stdout),
        String::from_utf8_lossy(&start.stderr)
    );
    let checked_out = fs::read(repo.join("bisect_val.txt")).unwrap();
    assert!(
        checked_out.windows(2).any(|w| w == b"\r\n"),
        "expected CRLF checkout under core.autocrlf=true, got: {:?}",
        String::from_utf8_lossy(&checked_out)
    );

    let run = run_arks(
        &repo,
        "git",
        &[
            "bisect",
            "run",
            "sh",
            "-c",
            "grep -q \"^ok \" bisect_val.txt",
        ],
        &[],
    );
    assert!(
        run.status.success(),
        "bisect run sh -c grep under core.autocrlf=true failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(
        out.replace('\'', "").contains("is the first bad commit"),
        "expected first bad commit message, got: {out}"
    );

    let reset = run_arks(&repo, "git", &["bisect", "reset"], &[]);
    assert!(
        reset.status.success(),
        "bisect reset failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&reset.stdout),
        String::from_utf8_lossy(&reset.stderr)
    );
}

#[test]
fn shim_handles_hardlink_and_copy_shims_and_rejects_foreign_files() {
    let tmp = tempfile::tempdir().unwrap();
    let shim_dir = tmp.path().join("shims");
    fs::create_dir_all(&shim_dir).unwrap();

    let git_name = if cfg!(windows) { "git.exe" } else { "git" };
    let gh_name = if cfg!(windows) { "gh.exe" } else { "gh" };
    let git_shim = shim_dir.join(git_name);
    let gh_foreign = shim_dir.join(gh_name);

    // Simulate Windows hardlink/copy shim fallback by copying arks_bin().
    fs::copy(arks_bin(), &git_shim).unwrap();
    // Simulate a pre-existing unrelated binary.
    fs::write(&gh_foreign, b"foreign-binary-content").unwrap();

    let status = run_arks(
        tmp.path(),
        "arks",
        &["shim", "status", "--dir", shim_dir.to_str().unwrap()],
        &[],
    );
    assert!(status.status.success());
    let st_out = String::from_utf8_lossy(&status.stdout);
    assert!(
        st_out.contains("hardlink/copy"),
        "expected hardlink/copy detection in status, got:\n{st_out}"
    );
    assert!(
        st_out.contains("(regular file)"),
        "expected regular file for foreign binary, got:\n{st_out}"
    );

    // Re-installing `--only git` over a matching copy/hardlink must succeed idempotently.
    let reinstall = run_arks(
        tmp.path(),
        "arks",
        &[
            "shim",
            "install",
            "--only",
            "git",
            "--dir",
            shim_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        reinstall.status.success(),
        "idempotent shim install over copy/hardlink failed: {}",
        String::from_utf8_lossy(&reinstall.stderr)
    );
    assert!(
        String::from_utf8_lossy(&reinstall.stdout).contains("already points to"),
        "expected idempotent message, got: {}",
        String::from_utf8_lossy(&reinstall.stdout)
    );

    // Installing `--only gh` over foreign binary without --force must refuse.
    let overwrite_foreign = run_arks(
        tmp.path(),
        "arks",
        &[
            "shim",
            "install",
            "--only",
            "gh",
            "--dir",
            shim_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!overwrite_foreign.status.success());

    // Uninstalling `--only git` over a matching copy/hardlink must succeed without --force.
    let uninstall_git = run_arks(
        tmp.path(),
        "arks",
        &[
            "shim",
            "uninstall",
            "--only",
            "git",
            "--dir",
            shim_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(
        uninstall_git.status.success(),
        "shim uninstall over copy/hardlink failed: {}",
        String::from_utf8_lossy(&uninstall_git.stderr)
    );
    assert!(!git_shim.exists());

    // Uninstalling `--only gh` over foreign binary without --force must refuse.
    let uninstall_foreign = run_arks(
        tmp.path(),
        "arks",
        &[
            "shim",
            "uninstall",
            "--only",
            "gh",
            "--dir",
            shim_dir.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!uninstall_foreign.status.success());
    assert!(gh_foreign.exists());
}
