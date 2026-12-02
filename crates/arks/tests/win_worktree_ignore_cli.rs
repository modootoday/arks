//! Integration tests for Windows-host & cross-platform `worktree` and `check-ignore` parity:
//! - `worktree add` / `move` / `list --porcelain` write and emit POSIX forward-slash pointers
//! - `worktree remove` succeeds on clean `core.autocrlf=true`, `i/crlf`, bare-CR, and `core.symlinks=false` worktrees
//! - `check-ignore` C-quotes `m.source` and queried paths when `!nul` (honoring `core.quotePath`) and keeps `-z` raw

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Worktree Ignore Parity")
        .env("GIT_AUTHOR_EMAIL", "wt-ignore-parity@example.com")
        .env("GIT_COMMITTER_NAME", "Worktree Ignore Parity")
        .env("GIT_COMMITTER_EMAIL", "wt-ignore-parity@example.com");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn run_arks_stdin(
    dir: &Path,
    args: &[&str],
    stdin_bytes: &[u8],
    extra_env: &[(&str, &str)],
) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn arks");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin_bytes)
        .expect("write stdin");
    child.wait_with_output().expect("wait arks")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed ({:?})\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn worktree_add_move_list_repair_and_prune_use_posix_pointers() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let wt1 = tmp.path().join("wt-one");
    let wt2 = tmp.path().join("wt-two");
    let wt3 = tmp.path().join("wt-three");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "README.md"], &[]), "add");
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &[]), "commit");

    assert_ok(
        &run_arks(
            &repo,
            &["worktree", "add", "-b", "topic-one", &wt1.to_string_lossy()],
            &[],
        ),
        "worktree add wt1",
    );

    let wt1_git = fs::read_to_string(wt1.join(".git")).unwrap();
    assert!(
        wt1_git.starts_with("gitdir: ") && !wt1_git.contains('\\'),
        "<wt1>/.git must use POSIX forward slashes, got: {wt1_git:?}"
    );
    assert!(
        wt1_git.trim_end().ends_with("/.git/worktrees/wt-one"),
        "unexpected gitdir target in <wt1>/.git: {wt1_git:?}"
    );

    let admin_gitdir_path = repo.join(".git/worktrees/wt-one/gitdir");
    let admin_gitdir = fs::read_to_string(&admin_gitdir_path).unwrap();
    assert!(
        !admin_gitdir.contains('\\') && admin_gitdir.trim_end().ends_with("/wt-one/.git"),
        "admin gitdir must use POSIX forward slashes ending in /.git, got: {admin_gitdir:?}"
    );

    let listed1 = assert_ok(
        &run_arks(&repo, &["worktree", "list", "--porcelain"], &[]),
        "worktree list porcelain after add",
    );
    for line in listed1.lines().filter(|l| l.starts_with("worktree ")) {
        assert!(
            !line.contains('\\') && !line.ends_with("/.git"),
            "porcelain worktree line must use POSIX slashes without trailing /.git: {line:?}"
        );
    }
    assert!(
        listed1.contains("/wt-one\n"),
        "porcelain output missing wt-one:\n{listed1}"
    );

    assert_ok(
        &run_arks(
            &repo,
            &[
                "worktree",
                "move",
                &wt1.to_string_lossy(),
                &wt2.to_string_lossy(),
            ],
            &[],
        ),
        "worktree move wt1 -> wt2",
    );
    let wt2_git = fs::read_to_string(wt2.join(".git")).unwrap();
    assert!(
        wt2_git.starts_with("gitdir: ") && !wt2_git.contains('\\'),
        "<wt2>/.git must use POSIX forward slashes after move, got: {wt2_git:?}"
    );
    let admin_gitdir_moved = fs::read_to_string(&admin_gitdir_path).unwrap();
    assert!(
        !admin_gitdir_moved.contains('\\')
            && admin_gitdir_moved.trim_end().ends_with("/wt-two/.git"),
        "admin gitdir after move must use POSIX forward slashes ending in /wt-two/.git, got: {admin_gitdir_moved:?}"
    );

    let listed2 = assert_ok(
        &run_arks(&repo, &["worktree", "list", "--porcelain"], &[]),
        "worktree list porcelain after move",
    );
    assert!(
        listed2.contains("/wt-two\n") && !listed2.contains("/wt-one\n"),
        "porcelain output did not update after move:\n{listed2}"
    );

    assert_ok(
        &run_arks(&repo, &["worktree", "repair"], &[]),
        "worktree repair",
    );
    assert_ok(
        &run_arks(&repo, &["worktree", "remove", &wt2.to_string_lossy()], &[]),
        "worktree remove wt2",
    );
    assert!(!wt2.exists());

    assert_ok(
        &run_arks(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "topic-three",
                &wt3.to_string_lossy(),
            ],
            &[],
        ),
        "worktree add wt3",
    );
    fs::remove_dir_all(&wt3).unwrap();
    assert_ok(
        &run_arks(&repo, &["worktree", "prune"], &[]),
        "worktree prune",
    );
    assert!(
        !repo.join(".git/worktrees/wt-three").exists(),
        "prune must clean up admin dir for deleted worktree"
    );
}

#[test]
fn worktree_remove_succeeds_for_autocrlf_icrlf_bare_cr_and_symlinks_and_refuses_dirty() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("wt-eol-repo");
    let wt_clean = tmp.path().join("wt-clean");
    let wt_dirty = tmp.path().join("wt-dirty");
    let wt_sym = tmp.path().join("wt-sym");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "false"], &[]),
        "autocrlf false",
    );

    let normal_lf = b"line1\nline2\n";
    let icrlf_bytes = b"col1,col2\r\n1,2\r\n";
    let bare_cr_bytes =
        b"Updating files:  25% (1/4)\rUpdating files: 100% (4/4), done.\nline1\r\nline2\n";
    fs::write(repo.join("normal.txt"), normal_lf).unwrap();
    fs::write(repo.join("icrlf.csv"), icrlf_bytes).unwrap();
    fs::write(repo.join("bare_cr.log"), bare_cr_bytes).unwrap();
    assert_ok(
        &run_arks(
            &repo,
            &["add", "normal.txt", "icrlf.csv", "bare_cr.log"],
            &[],
        ),
        "add base",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    // Enable Windows-style `core.autocrlf=true` before adding linked worktrees.
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf true",
    );

    assert_ok(
        &run_arks(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "clean-branch",
                &wt_clean.to_string_lossy(),
            ],
            &[],
        ),
        "worktree add wt_clean",
    );
    assert_eq!(
        fs::read(wt_clean.join("normal.txt")).unwrap(),
        b"line1\r\nline2\r\n"
    );
    assert_eq!(fs::read(wt_clean.join("icrlf.csv")).unwrap(), icrlf_bytes);
    assert_eq!(
        fs::read(wt_clean.join("bare_cr.log")).unwrap(),
        bare_cr_bytes
    );

    // Force stat-cache mismatch without changing bytes.
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(wt_clean.join("icrlf.csv"), icrlf_bytes).unwrap();
    fs::write(wt_clean.join("bare_cr.log"), bare_cr_bytes).unwrap();

    assert_ok(
        &run_arks(
            &repo,
            &["worktree", "remove", &wt_clean.to_string_lossy()],
            &[],
        ),
        "worktree remove clean autocrlf/icrlf/bare-cr",
    );
    assert!(!wt_clean.exists());

    // Modified worktree must still be refused without `--force`.
    assert_ok(
        &run_arks(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "dirty-branch",
                &wt_dirty.to_string_lossy(),
            ],
            &[],
        ),
        "worktree add wt_dirty",
    );
    fs::write(wt_dirty.join("normal.txt"), b"changed\r\n").unwrap();
    let refuse = run_arks(
        &repo,
        &["worktree", "remove", &wt_dirty.to_string_lossy()],
        &[],
    );
    assert!(
        !refuse.status.success(),
        "worktree remove must refuse modified worktree without --force"
    );
    assert_ok(
        &run_arks(
            &repo,
            &["worktree", "remove", "-f", &wt_dirty.to_string_lossy()],
            &[],
        ),
        "worktree remove -f wt_dirty",
    );
    assert!(!wt_dirty.exists());

    // Symlink (`0o120000`) entry with `core.symlinks=false` plain-file fallback.
    assert_ok(
        &run_arks(&repo, &["config", "core.symlinks", "false"], &[]),
        "core.symlinks false",
    );
    let sym_oid = assert_ok(
        &run_arks_stdin(&repo, &["hash-object", "-w", "--stdin"], b"normal.txt", &[]),
        "hash-object symlink target",
    )
    .trim()
    .to_string();
    assert_ok(
        &run_arks(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{sym_oid},link.txt"),
            ],
            &[],
        ),
        "update-index 120000",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "add symlink"], &[]),
        "commit symlink",
    );
    assert_ok(
        &run_arks(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "sym-branch",
                &wt_sym.to_string_lossy(),
            ],
            &[],
        ),
        "worktree add wt_sym",
    );
    assert_eq!(fs::read(wt_sym.join("link.txt")).unwrap(), b"normal.txt");
    assert_ok(
        &run_arks(
            &repo,
            &["worktree", "remove", &wt_sym.to_string_lossy()],
            &[],
        ),
        "worktree remove clean plain-file symlink",
    );
    assert!(!wt_sym.exists());
}

#[test]
fn check_ignore_c_quotes_paths_and_sources_unless_nul() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("ign-repo");
    fs::create_dir_all(&repo).unwrap();

    let home_dir = tmp.path().join("home");
    fs::create_dir_all(&home_dir).unwrap();
    // Ensure global ignore path includes a backslash on all platforms (directory separator on Windows,
    // literal filename char on POSIX) so C-quoting of `m.source` is always exercised.
    let global_ign = home_dir.join(r"sub\global.ignore");
    if let Some(parent) = global_ign.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&global_ign, "*.globign\n").unwrap();

    let home_str = home_dir.to_string_lossy().into_owned();
    let env = [("HOME", home_str.as_str())];

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(
            &repo,
            &["config", "core.excludesFile", &global_ign.to_string_lossy()],
            &env,
        ),
        "set core.excludesFile",
    );
    fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
    fs::write(repo.join("user.globign"), "x\n").unwrap();
    fs::write(repo.join("café.log"), "y\n").unwrap();

    let raw_src = global_ign.to_string_lossy().into_owned();
    let escaped_src = raw_src.replace('\\', "\\\\");
    let expected_quoted_src = format!("\"{escaped_src}\"");

    // 1. `check-ignore -v` (!nul) must C-quote backslash in `m.source` and non-ASCII path.
    let out_v = assert_ok(
        &run_arks(
            &repo,
            &["check-ignore", "-v", "user.globign", "café.log"],
            &env,
        ),
        "check-ignore -v",
    );
    let expected_v = format!(
        "{expected_quoted_src}:1:*.globign\tuser.globign\n.gitignore:1:*.log\t\"caf\\303\\251.log\"\n"
    );
    assert_eq!(out_v.replace("\r\n", "\n"), expected_v);

    // 2. `core.quotePath=false` keeps UTF-8 `café.log` unquoted while STILL C-quoting `\` in `m.source`.
    let out_qp_false = assert_ok(
        &run_arks(
            &repo,
            &[
                "-c",
                "core.quotePath=false",
                "check-ignore",
                "-v",
                "user.globign",
                "café.log",
            ],
            &env,
        ),
        "check-ignore -v quotePath=false",
    );
    let expected_qp_false =
        format!("{expected_quoted_src}:1:*.globign\tuser.globign\n.gitignore:1:*.log\tcafé.log\n");
    assert_eq!(out_qp_false.replace("\r\n", "\n"), expected_qp_false);

    // 3. `--stdin -z` (`nul=true`) emits raw unquoted paths and sources separated by NUL.
    let out_z = assert_ok(
        &run_arks_stdin(
            &repo,
            &["check-ignore", "-v", "-n", "--stdin", "-z"],
            b"user.globign\0caf\xc3\xa9.log\0unmatched.txt\0",
            &env,
        ),
        "check-ignore -v -n --stdin -z",
    );
    let expected_z = format!(
        "{raw_src}\01\0*.globign\0user.globign\0.gitignore\01\0*.log\0café.log\0\0\0\0unmatched.txt\0"
    );
    assert_eq!(out_z, expected_z);

    // 4. Plain `check-ignore` without `-v` C-quotes paths when `!nul`.
    let out_plain = assert_ok(
        &run_arks(&repo, &["check-ignore", "café.log"], &env),
        "check-ignore plain",
    );
    assert_eq!(out_plain.replace("\r\n", "\n"), "\"caf\\303\\251.log\"\n");
}
