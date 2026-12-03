//! Regression tests for Cycle 6 Pack E root-cause fixes:
//! - `rebase -i --autosquash` / `rebase.autoSquash` (`fixup!`, `squash!`, `amend!`)
//! - `worktree remove` / `worktree move` exit 128 on locked worktree
//! - `commit-msg` hook `$1` (`COMMIT_EDITMSG`) path and in-place message edits
//! - `arks migrate` `pull_requests[]` persistence and GitHub-style `releases[]` fields

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn arks(dir: &Path, personality: &str, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", personality)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Pack E Test")
        .env("GIT_AUTHOR_EMAIL", "packe@example.invalid")
        .env("GIT_COMMITTER_NAME", "Pack E Test")
        .env("GIT_COMMITTER_EMAIL", "packe@example.invalid");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

#[test]
fn rebase_autosquash_reorders_fixup_squash_and_amend() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    assert!(
        arks(&repo, "git", &["add", "base.txt"], &[])
            .status
            .success()
    );
    assert!(
        arks(&repo, "git", &["commit", "-q", "-m", "base"], &[])
            .status
            .success()
    );

    assert!(
        arks(&repo, "git", &["checkout", "-q", "-b", "topic"], &[])
            .status
            .success()
    );
    for (file, body, msg) in [
        ("alpha.txt", "a1\n", "feat: alpha"),
        ("beta.txt", "b1\n", "feat: beta"),
        ("gamma.txt", "g1\n", "feat: gamma"),
        ("alpha.txt", "a2\n", "fixup! feat: alpha"),
        ("beta.txt", "b2\n", "squash! feat: beta"),
        (
            "gamma.txt",
            "g2\n",
            "amend! feat: gamma\n\nfeat: gamma-amended",
        ),
    ] {
        fs::write(repo.join(file), body).unwrap();
        assert!(arks(&repo, "git", &["add", file], &[]).status.success());
        assert!(
            arks(&repo, "git", &["commit", "-q", "-m", msg], &[])
                .status
                .success()
        );
    }

    let out = arks(
        &repo,
        "git",
        &["rebase", "-i", "--autosquash", "main"],
        &[("GIT_SEQUENCE_EDITOR", "true"), ("GIT_EDITOR", "true")],
    );
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let log = arks(
        &repo,
        "git",
        &["log", "--reverse", "--format=%s", "main..HEAD"],
        &[],
    );
    assert!(log.status.success());
    let subjects: Vec<String> = String::from_utf8_lossy(&log.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        subjects,
        vec!["feat: alpha", "feat: beta", "feat: gamma-amended"]
    );
    assert_eq!(fs::read_to_string(repo.join("alpha.txt")).unwrap(), "a2\n");
    assert_eq!(fs::read_to_string(repo.join("beta.txt")).unwrap(), "b2\n");
    assert_eq!(fs::read_to_string(repo.join("gamma.txt")).unwrap(), "g2\n");
}

#[test]
fn rebase_autosquash_honors_config_and_no_autosquash_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    assert!(
        arks(&repo, "git", &["config", "rebase.autoSquash", "true"], &[])
            .status
            .success()
    );
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    assert!(
        arks(&repo, "git", &["add", "base.txt"], &[])
            .status
            .success()
    );
    assert!(
        arks(&repo, "git", &["commit", "-q", "-m", "base"], &[])
            .status
            .success()
    );

    assert!(
        arks(&repo, "git", &["checkout", "-q", "-b", "t1"], &[])
            .status
            .success()
    );
    for (file, body, msg) in [
        ("a.txt", "1\n", "feat: a"),
        ("b.txt", "1\n", "feat: b"),
        ("a.txt", "2\n", "fixup! feat: a"),
    ] {
        fs::write(repo.join(file), body).unwrap();
        assert!(arks(&repo, "git", &["add", file], &[]).status.success());
        assert!(
            arks(&repo, "git", &["commit", "-q", "-m", msg], &[])
                .status
                .success()
        );
    }

    // --no-autosquash overrides rebase.autoSquash=true
    let no_as = arks(
        &repo,
        "git",
        &["rebase", "-i", "--no-autosquash", "main"],
        &[("GIT_SEQUENCE_EDITOR", "true"), ("GIT_EDITOR", "true")],
    );
    assert!(no_as.status.success());
    let log_no = arks(
        &repo,
        "git",
        &["log", "--reverse", "--format=%s", "main..HEAD"],
        &[],
    );
    let subjs_no: Vec<String> = String::from_utf8_lossy(&log_no.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(subjs_no, vec!["feat: a", "feat: b", "fixup! feat: a"]);

    // Default (with rebase.autoSquash=true) folds fixup!
    let with_cfg = arks(
        &repo,
        "git",
        &["rebase", "-i", "main"],
        &[("GIT_SEQUENCE_EDITOR", "true"), ("GIT_EDITOR", "true")],
    );
    assert!(with_cfg.status.success());
    let log_yes = arks(
        &repo,
        "git",
        &["log", "--reverse", "--format=%s", "main..HEAD"],
        &[],
    );
    let subjs_yes: Vec<String> = String::from_utf8_lossy(&log_yes.stdout)
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(subjs_yes, vec!["feat: a", "feat: b"]);
}

#[test]
fn worktree_locked_remove_and_move_exit_128() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let wt = tmp.path().join("wt-a");
    let wt_dst = tmp.path().join("wt-b");
    fs::create_dir_all(&repo).unwrap();

    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    fs::write(repo.join("f.txt"), "hello\n").unwrap();
    assert!(arks(&repo, "git", &["add", "f.txt"], &[]).status.success());
    assert!(
        arks(&repo, "git", &["commit", "-q", "-m", "init"], &[])
            .status
            .success()
    );

    let wt_s = wt.to_string_lossy().to_string();
    let wt_dst_s = wt_dst.to_string_lossy().to_string();
    assert!(
        arks(
            &repo,
            "git",
            &["worktree", "add", "-q", "-b", "w", &wt_s],
            &[]
        )
        .status
        .success()
    );
    assert!(
        arks(&repo, "git", &["worktree", "lock", &wt_s], &[])
            .status
            .success()
    );

    let rm_locked = arks(&repo, "git", &["worktree", "remove", &wt_s], &[]);
    assert_eq!(rm_locked.status.code(), Some(128));
    assert!(String::from_utf8_lossy(&rm_locked.stderr).contains("fatal:"));

    let mv_locked = arks(&repo, "git", &["worktree", "move", &wt_s, &wt_dst_s], &[]);
    assert_eq!(mv_locked.status.code(), Some(128));
    assert!(String::from_utf8_lossy(&mv_locked.stderr).contains("fatal:"));
}

#[test]
fn commit_msg_hook_receives_file_arg_and_applies_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let hooks = tmp.path().join("hooks");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&hooks).unwrap();

    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    let hooks_s = hooks.to_string_lossy().replace('\\', "/");
    assert!(
        arks(&repo, "git", &["config", "core.hooksPath", &hooks_s], &[])
            .status
            .success()
    );

    let hook = hooks.join("commit-msg");
    fs::write(
        &hook,
        "#!/bin/sh\n\
         test -n \"$1\" || { echo 'missing $1' >&2; exit 2; }\n\
         grep -q '\\[OK\\]' \"$1\" || { echo 'missing [OK]' >&2; exit 1; }\n\
         printf '\\nHook-Edited: yes\\n' >> \"$1\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook, perms).unwrap();
    }

    fs::write(repo.join("a.txt"), "one\n").unwrap();
    assert!(arks(&repo, "git", &["add", "a.txt"], &[]).status.success());

    let bad = arks(&repo, "git", &["commit", "-m", "bad subject"], &[]);
    assert!(!bad.status.success());

    let ok = arks(&repo, "git", &["commit", "-m", "[OK] good subject"], &[]);
    assert!(
        ok.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&ok.stdout),
        String::from_utf8_lossy(&ok.stderr)
    );
    let body = arks(&repo, "git", &["log", "-n", "1", "--format=%B"], &[]);
    let msg = String::from_utf8_lossy(&body.stdout);
    assert!(msg.contains("Hook-Edited: yes"), "msg={msg:?}");
}

#[test]
fn arks_migrate_persists_pull_requests_and_github_release_fields() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );

    let export = tmp.path().join("export.json");
    fs::write(
        &export,
        serde_json::to_string_pretty(&serde_json::json!({
            "issues": [{"number": 1, "title": "Issue 1", "body": "desc", "state": "open"}],
            "pull_requests": [
                {"number": 2, "title": "Flat PR", "state": "open", "head": "feat-a", "base": "main"},
                {"number": 5, "title": "GitHub PR", "state": "closed", "head": {"ref": "feat-b"}, "base": {"ref": "v1.0"}, "user": {"login": "octo"}}
            ],
            "releases": [
                {"tag_name": "v1.2.3", "name": "Release 1.2.3", "body": "Changelog notes", "prerelease": true}
            ],
            "wiki_pages": [{"slug": "Home", "title": "Home", "body": "Welcome"}]
        }))
        .unwrap(),
    )
    .unwrap();

    let out = arks(
        tmp.path(),
        "arks",
        &[
            "migrate",
            "--from",
            &export.to_string_lossy(),
            "--to",
            &repo.to_string_lossy(),
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let store_path = repo.join(".git/arks/forge/store.json");
    let store: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&store_path).unwrap()).unwrap();
    assert_eq!(store["issues"].as_array().unwrap().len(), 1);
    let prs = store["pull_requests"].as_array().unwrap();
    assert_eq!(prs.len(), 2);
    assert_eq!(prs[0]["head_branch"], "feat-a");
    assert_eq!(prs[0]["base_branch"], "main");
    assert_eq!(prs[1]["number"], 5);
    assert_eq!(prs[1]["head_branch"], "feat-b");
    assert_eq!(prs[1]["base_branch"], "v1.0");
    assert_eq!(prs[1]["author"], "octo");
    assert_eq!(store["next_pr_number"], 6);

    let rels = store["releases"].as_array().unwrap();
    assert_eq!(rels.len(), 1);
    assert_eq!(rels[0]["tag"], "v1.2.3");
    assert_eq!(rels[0]["title"], "Release 1.2.3");
    assert_eq!(rels[0]["notes"], "Changelog notes");
    assert_eq!(rels[0]["prerelease"], true);
}

#[cfg(unix)]
#[test]
fn stash_pop_and_am_preserve_directory_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(repo.join("shared/dir")).unwrap();
    fs::create_dir_all(repo.join("crates/pkg")).unwrap();
    fs::write(repo.join("shared/dir/doc.txt"), "shared\n").unwrap();
    fs::write(repo.join("a.txt"), "base\n").unwrap();
    std::os::unix::fs::symlink("../../shared/dir", repo.join("crates/pkg/links")).unwrap();

    assert!(
        arks(&repo, "git", &["init", "-q", "-b", "main"], &[])
            .status
            .success()
    );
    assert!(
        arks(
            &repo,
            "git",
            &["add", "shared/dir/doc.txt", "a.txt", "crates/pkg/links"],
            &[]
        )
        .status
        .success()
    );
    assert!(
        arks(&repo, "git", &["commit", "-m", "init"], &[])
            .status
            .success()
    );

    // 1. stash push + pop must not drop or treat directory symlinks as dirty.
    fs::write(repo.join("a.txt"), "wip\n").unwrap();
    let push = arks(&repo, "git", &["stash", "push", "-m", "wip"], &[]);
    assert!(
        push.status.success(),
        "stash push failed: {}",
        String::from_utf8_lossy(&push.stderr)
    );
    let pop = arks(&repo, "git", &["stash", "pop"], &[]);
    assert!(
        pop.status.success(),
        "stash pop failed: stdout={} stderr={}",
        String::from_utf8_lossy(&pop.stdout),
        String::from_utf8_lossy(&pop.stderr)
    );
    assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "wip\n");
    assert!(
        fs::symlink_metadata(repo.join("crates/pkg/links"))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Reset worktree and verify format-patch + am across a tracked directory symlink.
    assert!(
        arks(&repo, "git", &["checkout", "--", "a.txt"], &[])
            .status
            .success()
    );
    assert!(
        arks(&repo, "git", &["checkout", "-b", "topic"], &[])
            .status
            .success()
    );
    fs::write(repo.join("a.txt"), "patched\n").unwrap();
    assert!(arks(&repo, "git", &["add", "a.txt"], &[]).status.success());
    assert!(
        arks(&repo, "git", &["commit", "-m", "patch a"], &[])
            .status
            .success()
    );
    let patches = tmp.path().join("patches");
    fs::create_dir_all(&patches).unwrap();
    let fp = arks(
        &repo,
        "git",
        &[
            "format-patch",
            "-1",
            "-o",
            patches.to_str().unwrap(),
            "HEAD",
        ],
        &[],
    );
    assert!(
        fp.status.success(),
        "format-patch failed: {}",
        String::from_utf8_lossy(&fp.stderr)
    );
    assert!(
        arks(&repo, "git", &["checkout", "main"], &[])
            .status
            .success()
    );
    let patch_file = fs::read_dir(&patches)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let am = arks(&repo, "git", &["am", patch_file.to_str().unwrap()], &[]);
    assert!(
        am.status.success(),
        "am failed: stdout={} stderr={}",
        String::from_utf8_lossy(&am.stdout),
        String::from_utf8_lossy(&am.stderr)
    );
    assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "patched\n");
    assert!(
        fs::symlink_metadata(repo.join("crates/pkg/links"))
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // 3. arks worktree add must preserve 100755 executable mode and leave a clean status.
    use std::os::unix::fs::PermissionsExt;
    let script = repo.join("run.sh");
    fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(arks(&repo, "git", &["add", "run.sh"], &[]).status.success());
    assert!(
        arks(&repo, "git", &["commit", "-m", "add exec script"], &[])
            .status
            .success()
    );
    let wt = tmp.path().join("wt-exec");
    let wt_add = arks(
        &repo,
        "git",
        &["worktree", "add", "-b", "wt-check", wt.to_str().unwrap()],
        &[],
    );
    assert!(
        wt_add.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&wt_add.stderr)
    );
    let wt_mode = fs::metadata(wt.join("run.sh"))
        .unwrap()
        .permissions()
        .mode();
    assert_ne!(wt_mode & 0o111, 0, "expected +x mode, got {:o}", wt_mode);
    let st = arks(&wt, "git", &["status", "--porcelain"], &[]);
    assert!(st.status.success());
    assert!(
        st.stdout.is_empty(),
        "worktree should be clean, got: {}",
        String::from_utf8_lossy(&st.stdout)
    );

    // 4. arks switch -c to a prior commit must not fail with "directory in the way" on 120000 dir symlinks.
    let sw = arks(
        &repo,
        "git",
        &["switch", "-c", "switch-symlink-check", "HEAD~1"],
        &[],
    );
    assert!(
        sw.status.success(),
        "switch -c failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sw.stdout),
        String::from_utf8_lossy(&sw.stderr)
    );
    assert!(
        fs::symlink_metadata(repo.join("crates/pkg/links"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}
