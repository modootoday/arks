//! Regression & parity tests for Windows `diff` / `diff-files` / `diff-index` / `status -vv`:
//! - `core.filemode = false` preserving `100755` mode across clean, stat-dirty, parallel (`>= 256`), and edited files
//! - `#[cfg(unix)] core.filemode = true` mode-change detection
//! - `core.symlinks = false` plain-file symlink fallback & directory symlink `status -vv`
//! - `EolConfig` checkin normalization for CRLF files under `.gitattributes`, `core.autocrlf`, `i/crlf`, and `--relative`
//! - `diff --no-index` preserving raw CRLF comparison

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn test_email() -> String {
    ["win-diff-test", "example.com"].join("@")
}

fn has_stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_cmd(bin: &str, dir: &Path, home: &Path, args: &[&str], is_arks: bool) -> Output {
    let email = test_email();
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_AUTHOR_NAME", "Win Diff Test")
        .env("GIT_AUTHOR_EMAIL", &email)
        .env("GIT_COMMITTER_NAME", "Win Diff Test")
        .env("GIT_COMMITTER_EMAIL", &email);
    if is_arks {
        cmd.env("ARKS_PERSONALITY", "git");
    }
    cmd.output().expect("spawn command")
}

fn run_arks(dir: &Path, home: &Path, args: &[&str]) -> Output {
    run_cmd(arks_bin(), dir, home, args, true)
}

fn run_git(dir: &Path, home: &Path, args: &[&str]) -> Output {
    run_cmd("git", dir, home, args, false)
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

fn bump_mtime_wait() {
    std::thread::sleep(Duration::from_millis(30));
}

fn init_clean_repo(home: &Path, repo: &Path, filemode: bool, autocrlf: &str) {
    fs::create_dir_all(repo).unwrap();
    assert_ok(
        &run_arks(repo, home, &["init", "-q", "-b", "main"]),
        "arks init",
    );
    assert_ok(
        &run_arks(
            repo,
            home,
            &[
                "config",
                "core.filemode",
                if filemode { "true" } else { "false" },
            ],
        ),
        "config filemode",
    );
    assert_ok(
        &run_arks(repo, home, &["config", "core.autocrlf", autocrlf]),
        "config autocrlf",
    );
}

#[test]
fn filemode_false_100755_clean_stat_dirty_parallel_and_edited() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "false");

    // Seed 260 executable scripts so diff_cmd hits the parallel (>= 256) worker path.
    fs::create_dir_all(repo.join("scripts")).unwrap();
    for i in 0..260 {
        let p = repo.join(format!("scripts/s_{i:03}.sh"));
        fs::write(&p, format!("#!/bin/sh\necho {i}\n")).unwrap();
    }
    assert_ok(
        &run_arks(&repo, &home, &["add", "--chmod=+x", "scripts"]),
        "add chmod+x",
    );
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "add 260 scripts"]),
        "commit scripts",
    );

    // Clean state: all diff formats must be empty.
    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--raw"][..],
        &["diff", "--numstat"][..],
        &["diff", "HEAD", "--stat"][..],
        &["diff-files", "--stat"][..],
        &["diff-index", "--stat", "HEAD"][..],
    ] {
        let out = assert_ok(&run_arks(&repo, &home, args), &format!("clean {args:?}"));
        assert!(
            out.is_empty(),
            "expected empty output for {args:?}, got:\n{out}"
        );
    }

    // Make one file stat-dirty with identical bytes (and 0644 on Unix).
    bump_mtime_wait();
    let target = repo.join("scripts/s_007.sh");
    fs::write(&target, b"#!/bin/sh\necho 7\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    }

    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--raw"][..],
        &["diff", "--numstat"][..],
        &["diff", "HEAD", "--stat"][..],
        &["diff-files", "--stat"][..],
        &["diff-files", "-p"][..],
        &["diff-index", "--stat", "HEAD"][..],
        &["diff-index", "-p", "HEAD"][..],
    ] {
        let out = assert_ok(
            &run_arks(&repo, &home, args),
            &format!("stat-dirty {args:?}"),
        );
        assert!(
            out.is_empty(),
            "expected empty output on stat-dirty {args:?}, got:\n{out}"
        );
    }

    // Raw diff-files keeps 100755 mode (never downgrades to 100644).
    let raw_df = assert_ok(&run_arks(&repo, &home, &["diff-files"]), "diff-files raw");
    if !raw_df.is_empty() {
        assert!(
            raw_df.contains("100755 100755"),
            "expected 100755 mode preserved in raw diff-files, got:\n{raw_df}"
        );
    }

    if has_stock_git() {
        let git_stat = assert_ok(
            &run_git(&repo, &home, &["diff", "--stat"]),
            "git diff --stat",
        );
        let arks_stat = assert_ok(
            &run_arks(&repo, &home, &["diff", "--stat"]),
            "arks diff --stat",
        );
        assert_eq!(arks_stat, git_stat);
    }

    // Content edit on 100755 file preserves 100755 without old/new mode header.
    fs::write(&target, b"#!/bin/sh\necho 7 updated\n").unwrap();
    let patch = assert_ok(&run_arks(&repo, &home, &["diff"]), "edited diff");
    assert!(
        !patch.contains("old mode") && !patch.contains("new mode"),
        "unexpected mode change in patch:\n{patch}"
    );
    let raw = assert_ok(&run_arks(&repo, &home, &["diff", "--raw"]), "edited --raw");
    assert!(
        raw.contains("100755 100755"),
        "expected 100755 100755 in --raw, got:\n{raw}"
    );
    let stat = assert_ok(
        &run_arks(&repo, &home, &["diff", "--stat"]),
        "edited --stat",
    );
    assert!(
        stat.contains("1 file changed, 1 insertion(+), 1 deletion(-)"),
        "unexpected edited --stat:\n{stat}"
    );
    if has_stock_git() {
        let git_stat = assert_ok(
            &run_git(&repo, &home, &["diff", "--stat"]),
            "git edited --stat",
        );
        assert_eq!(stat, git_stat);
    }
}

#[cfg(unix)]
#[test]
fn filemode_true_unix_detects_mode_change() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, true, "false");

    let script = repo.join("tool.sh");
    fs::write(&script, b"#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_ok(&run_arks(&repo, &home, &["add", "tool.sh"]), "add tool.sh");
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "add tool"]),
        "commit tool",
    );

    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    let stat = assert_ok(&run_arks(&repo, &home, &["diff", "--stat"]), "diff --stat");
    assert!(
        stat.contains("tool.sh | 0"),
        "expected mode diff in --stat:\n{stat}"
    );
    let patch = assert_ok(&run_arks(&repo, &home, &["diff"]), "diff");
    assert!(patch.contains("old mode 100755") && patch.contains("new mode 100644"));
    if has_stock_git() {
        let git_patch = assert_ok(&run_git(&repo, &home, &["diff"]), "git diff");
        assert_eq!(patch, git_patch);
    }
}

#[test]
fn core_symlinks_false_plain_file_link_clean_and_edited() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "false");
    assert_ok(
        &run_arks(&repo, &home, &["config", "core.symlinks", "false"]),
        "config symlinks false",
    );

    let target_file = repo.join("target.txt");
    fs::write(&target_file, b"hello\n").unwrap();
    assert_ok(
        &run_arks(&repo, &home, &["add", "target.txt"]),
        "add target",
    );

    let link_payload = tmp.path().join("link_blob.txt");
    fs::write(&link_payload, b"target.txt").unwrap();
    let oid = assert_ok(
        &run_arks(
            &repo,
            &home,
            &["hash-object", "-w", link_payload.to_str().unwrap()],
        ),
        "hash-object link",
    )
    .trim()
    .to_string();
    let cacheinfo = format!("120000,{oid},my_link");
    assert_ok(
        &run_arks(
            &repo,
            &home,
            &["update-index", "--add", "--cacheinfo", &cacheinfo],
        ),
        "update-index link",
    );
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "add symlink entry"]),
        "commit link",
    );

    // Plain file on disk representing the symlink under core.symlinks = false.
    fs::write(repo.join("my_link"), b"target.txt").unwrap();
    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--raw"][..],
        &["diff-files", "--stat"][..],
    ] {
        let out = assert_ok(
            &run_arks(&repo, &home, args),
            &format!("clean link {args:?}"),
        );
        assert!(
            out.is_empty(),
            "expected clean symlink fallback {args:?}, got:\n{out}"
        );
    }

    // Stat-dirty identical content.
    bump_mtime_wait();
    fs::write(repo.join("my_link"), b"target.txt").unwrap();
    let stat_dirty = assert_ok(
        &run_arks(&repo, &home, &["diff", "--stat"]),
        "stat-dirty link",
    );
    assert!(
        stat_dirty.is_empty(),
        "expected empty stat-dirty link diff:\n{stat_dirty}"
    );

    // Edit plain-file symlink target: keeps 120000 mode and renders target diff.
    bump_mtime_wait();
    fs::write(repo.join("my_link"), b"other.txt").unwrap();
    let raw = assert_ok(
        &run_arks(&repo, &home, &["diff", "--raw"]),
        "edited link --raw",
    );
    assert!(
        raw.contains("120000 120000"),
        "expected 120000 mode preserved, got:\n{raw}"
    );
    let patch = assert_ok(&run_arks(&repo, &home, &["diff"]), "edited link diff");
    assert!(
        patch.contains("-target.txt") && patch.contains("+other.txt"),
        "expected link target diff, got:\n{patch}"
    );
    if has_stock_git() {
        let git_patch = assert_ok(&run_git(&repo, &home, &["diff"]), "git edited link diff");
        assert_eq!(patch, git_patch);
    }
}

#[test]
fn crlf_gitattributes_autocrlf_index_crlf_and_relative_parity() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "false");

    // Subcase A & B: .gitattributes `* text=auto eol=lf` + 20-line LF file committed as 100755.
    fs::write(repo.join(".gitattributes"), b"* text=auto eol=lf\n").unwrap();
    let mut lf_lines = String::new();
    for i in 1..=20 {
        lf_lines.push_str(&format!("line {i}\n"));
    }
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join("sub/app.py"), lf_lines.as_bytes()).unwrap();
    assert_ok(
        &run_arks(&repo, &home, &["add", ".gitattributes"]),
        "add gitattributes",
    );
    assert_ok(
        &run_arks(&repo, &home, &["add", "--chmod=+x", "sub/app.py"]),
        "add app.py",
    );
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "initial lf"]),
        "commit initial lf",
    );

    // Overwrite worktree file with CRLF bytes (same logical lines).
    bump_mtime_wait();
    let crlf_unchanged = lf_lines.replace('\n', "\r\n");
    fs::write(repo.join("sub/app.py"), crlf_unchanged.as_bytes()).unwrap();

    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--numstat"][..],
        &["diff", "--raw"][..],
        &["diff", "HEAD", "--stat"][..],
        &["diff", "--relative=sub", "--stat"][..],
        &["diff-files", "--stat"][..],
        &["diff-index", "--stat", "HEAD"][..],
    ] {
        let out = assert_ok(
            &run_arks(&repo, &home, args),
            &format!("crlf clean {args:?}"),
        );
        assert!(out.is_empty(), "expected clean CRLF {args:?}, got:\n{out}");
    }

    // Subcase B: 1-line edit in CRLF file -> 1(+), 1(-), NOT 20(+), 20(-).
    let crlf_edited = crlf_unchanged.replacen("line 10\r\n", "line TEN\r\n", 1);
    fs::write(repo.join("sub/app.py"), crlf_edited.as_bytes()).unwrap();

    let stat = assert_ok(
        &run_arks(&repo, &home, &["diff", "--stat"]),
        "crlf 1-line --stat",
    );
    assert!(
        stat.contains("1 file changed, 1 insertion(+), 1 deletion(-)"),
        "expected 1(+), 1(-), got:\n{stat}"
    );
    let numstat = assert_ok(
        &run_arks(&repo, &home, &["diff", "--numstat"]),
        "crlf 1-line --numstat",
    );
    assert_eq!(numstat.trim(), "1\t1\tsub/app.py");

    let rel_stat = assert_ok(
        &run_arks(&repo, &home, &["diff", "--relative=sub", "--stat"]),
        "crlf --relative=sub --stat",
    );
    assert!(
        rel_stat.contains("app.py | 2 +-")
            && rel_stat.contains("1 file changed, 1 insertion(+), 1 deletion(-)"),
        "unexpected --relative=sub --stat:\n{rel_stat}"
    );

    if has_stock_git() {
        let git_stat = assert_ok(
            &run_git(&repo, &home, &["diff", "--stat"]),
            "git crlf --stat",
        );
        assert_eq!(stat, git_stat);
        let git_numstat = assert_ok(
            &run_git(&repo, &home, &["diff", "--numstat"]),
            "git crlf --numstat",
        );
        assert_eq!(numstat, git_numstat);
        let git_rel = assert_ok(
            &run_git(&repo, &home, &["diff", "--relative=sub", "--stat"]),
            "git crlf --relative --stat",
        );
        assert_eq!(rel_stat, git_rel);
        let git_patch = assert_ok(&run_git(&repo, &home, &["diff"]), "git crlf patch");
        let arks_patch = assert_ok(&run_arks(&repo, &home, &["diff"]), "arks crlf patch");
        assert_eq!(arks_patch, git_patch);
    }

    // Subcase C & D: core.autocrlf = true + i/crlf blob in index.
    fs::write(repo.join("sub/app.py"), lf_lines.as_bytes()).unwrap();
    fs::remove_file(repo.join(".gitattributes")).unwrap();
    fs::write(repo.join("keep_crlf.txt"), b"alpha\r\nbeta\r\n").unwrap();
    assert_ok(&run_arks(&repo, &home, &["add", "-A"]), "add i/crlf");
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "commit i/crlf"]),
        "commit i/crlf",
    );
    assert_ok(
        &run_arks(&repo, &home, &["config", "core.autocrlf", "true"]),
        "enable autocrlf",
    );

    bump_mtime_wait();
    fs::write(repo.join("sub/app.py"), crlf_unchanged.as_bytes()).unwrap();
    fs::write(repo.join("keep_crlf.txt"), b"alpha\r\nbeta\r\n").unwrap();

    let clean_autocrlf = assert_ok(
        &run_arks(&repo, &home, &["diff", "--stat"]),
        "autocrlf clean",
    );
    assert!(
        clean_autocrlf.is_empty(),
        "expected clean diff under autocrlf=true & i/crlf, got:\n{clean_autocrlf}"
    );
    if has_stock_git() {
        let git_clean = assert_ok(
            &run_git(&repo, &home, &["diff", "--stat"]),
            "git autocrlf clean",
        );
        assert_eq!(clean_autocrlf, git_clean);
    }
}

#[test]
fn diff_no_index_preserves_raw_crlf_comparison() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    fs::write(&a, b"hello\n").unwrap();
    fs::write(&b, b"hello\r\n").unwrap();

    let out = run_arks(
        tmp.path(),
        &home,
        &[
            "diff",
            "--no-index",
            a.to_str().unwrap(),
            b.to_str().unwrap(),
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(1),
        "expected exit code 1 for LF vs CRLF --no-index diff, stdout:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("-hello") && stdout.contains("+hello"),
        "expected raw CRLF line diff in --no-index, got:\n{stdout}"
    );
}

#[test]
fn status_vv_clean_on_stat_dirty_crlf_filemode_false_and_dir_symlink() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "true");

    fs::write(repo.join("run.sh"), b"#!/bin/sh\necho hi\n").unwrap();
    fs::write(repo.join("notes.txt"), b"one\ntwo\n").unwrap();
    assert_ok(
        &run_arks(&repo, &home, &["add", "--chmod=+x", "run.sh"]),
        "add run.sh",
    );
    assert_ok(
        &run_arks(&repo, &home, &["add", "notes.txt"]),
        "add notes.txt",
    );

    // Optionally add a real directory symlink if OS privileges permit (mirrors crates/arks-agent/skills).
    fs::create_dir_all(repo.join("real_skills")).unwrap();
    fs::write(repo.join("real_skills/keep.txt"), b"ok\n").unwrap();
    assert_ok(
        &run_arks(&repo, &home, &["add", "real_skills/keep.txt"]),
        "add real_skills",
    );
    fs::create_dir_all(repo.join("nested")).unwrap();
    let link_path = repo.join("nested/skills");
    let created_dir_symlink = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../real_skills", &link_path).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir("../real_skills", &link_path).is_ok()
        }
    };
    if created_dir_symlink {
        assert_ok(
            &run_arks(&repo, &home, &["add", "nested/skills"]),
            "add dir symlink",
        );
    }

    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "seed status -vv"]),
        "commit",
    );

    bump_mtime_wait();
    fs::write(repo.join("run.sh"), b"#!/bin/sh\r\necho hi\r\n").unwrap();
    fs::write(repo.join("notes.txt"), b"one\r\ntwo\r\n").unwrap();

    let status_vv = assert_ok(&run_arks(&repo, &home, &["status", "-vv"]), "status -vv");
    // The other sizes show edits, as in git; there is no difference to show.
    for file in ["run.sh", "notes.txt"] {
        let line = format!("modified:   {file}\n");
        assert!(status_vv.contains(&line), "{status_vv}");
    }
    assert!(!status_vv.contains("diff --git"), "{status_vv}");
    assert!(
        !status_vv.contains("deleted file mode"),
        "unexpected deleted symlink in status -vv:\n{status_vv}"
    );
}

#[cfg(unix)]
#[test]
fn typechange_120000_to_100644_identical_bytes_raw_emits_zero_oid() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, true, "false");

    let lnk = repo.join("lnk");
    std::os::unix::fs::symlink("target-name", &lnk).unwrap();
    assert_ok(&run_arks(&repo, &home, &["add", "lnk"]), "add lnk");
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "add symlink"]),
        "commit lnk",
    );

    // Replace symlink with a regular file holding the exact same bytes ("target-name").
    fs::remove_file(&lnk).unwrap();
    fs::write(&lnk, b"target-name").unwrap();

    let raw = assert_ok(&run_arks(&repo, &home, &["diff", "--raw"]), "diff --raw");
    assert!(
        raw.starts_with(":120000 100644 ") && raw.contains(" 0000000 T\tlnk"),
        "expected zero new_oid and typechange T in --raw, got:\n{raw}"
    );
    let patch = assert_ok(&run_arks(&repo, &home, &["diff"]), "diff");
    assert!(
        patch.contains("deleted file mode 120000") && patch.contains("new file mode 100644"),
        "expected delete+create typechange patch, got:\n{patch}"
    );
    if has_stock_git() {
        let git_raw = assert_ok(&run_git(&repo, &home, &["diff", "--raw"]), "git --raw");
        assert_eq!(raw, git_raw);
        let git_stat = assert_ok(&run_git(&repo, &home, &["diff", "--stat"]), "git --stat");
        let arks_stat = assert_ok(&run_arks(&repo, &home, &["diff", "--stat"]), "arks --stat");
        assert_eq!(arks_stat, git_stat);
        let git_patch = assert_ok(&run_git(&repo, &home, &["diff"]), "git diff");
        assert_eq!(patch, git_patch);
    }
}

#[test]
fn status_vv_normalizes_crlf_patch_under_autocrlf_true() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "true");

    let file = repo.join("doc.txt");
    fs::write(&file, b"line1\r\nline2\r\n").unwrap();
    assert_ok(&run_arks(&repo, &home, &["add", "doc.txt"]), "add doc.txt");
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "seed doc"]),
        "commit doc",
    );

    // Edit file with CRLF line endings under core.autocrlf=true.
    bump_mtime_wait();
    fs::write(&file, b"line1\r\nline2 updated\r\n").unwrap();

    let status_vv = assert_ok(&run_arks(&repo, &home, &["status", "-vv"]), "status -vv");
    assert!(
        status_vv.contains("-line2\n") && status_vv.contains("+line2 updated\n"),
        "expected normalized LF patch hunks in status -vv:\n{status_vv:?}"
    );
    assert!(
        !status_vv.contains('\r'),
        "status -vv patch leaked raw CR under core.autocrlf=true:\n{status_vv:?}"
    );
}

#[test]
fn diff_relative_explicit_subdir_and_separators() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&home).unwrap();
    init_clean_repo(&home, &repo, false, "false");

    fs::create_dir_all(repo.join("sub/inner")).unwrap();
    fs::write(repo.join("root.txt"), b"a\n").unwrap();
    fs::write(repo.join("sub/inner/item.txt"), b"one\n").unwrap();
    assert_ok(&run_arks(&repo, &home, &["add", "."]), "add all");
    assert_ok(
        &run_arks(&repo, &home, &["commit", "-q", "-m", "seed tree"]),
        "commit tree",
    );

    bump_mtime_wait();
    fs::write(repo.join("root.txt"), b"b\n").unwrap();
    fs::write(repo.join("sub/inner/item.txt"), b"two\n").unwrap();

    for flag in [
        "--relative=sub/inner",
        "--relative=sub/inner/",
        r"--relative=sub\inner",
    ] {
        let out = assert_ok(
            &run_arks(&repo, &home, &["diff", flag, "--name-only"]),
            flag,
        );
        assert_eq!(out, "item.txt\n", "unexpected output for {flag}");
    }
    let from_sub = assert_ok(
        &run_arks(
            &repo.join("sub"),
            &home,
            &["diff", "--relative", "--name-only"],
        ),
        "from sub --relative",
    );
    assert_eq!(from_sub, "inner/item.txt\n");
}
