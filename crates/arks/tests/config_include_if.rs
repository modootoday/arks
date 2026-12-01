//! CLI integration tests for conditional `[includeIf]` config loading
//! (`gitdir:`, `gitdir/i:`, `onbranch:`) and `--show-origin --show-scope`.
//!
//! Primary: <https://git-scm.com/docs/git-config#_conditional_includes>.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks_cmd(dir: &Path, home: &Path, global_cfg: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "IncludeIf Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "IncludeIf Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .output()
        .expect("spawn arks")
}

fn posix_slash(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut s = stripped.replace('\\', "/");
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

#[test]
fn config_include_if_gitdir_icase_onbranch_and_origin_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let work_root = tmp.path().join("work");
    let other_root = tmp.path().join("other");
    let work_repo = work_root.join("repo");
    let other_repo = other_root.join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work_repo).unwrap();
    fs::create_dir_all(&other_repo).unwrap();

    let inc_work = home.join("inc-work.gitconfig");
    let inc_icase = home.join("inc-icase.gitconfig");
    let inc_branch = home.join("inc-branch.gitconfig");
    fs::write(
        &inc_work,
        "[user]\n\temail = work-include@example.invalid\n[custom]\n\torg = acme-work\n",
    )
    .unwrap();
    fs::write(&inc_icase, "[custom]\n\ticase = matched-upper\n").unwrap();
    fs::write(&inc_branch, "[custom]\n\tbranchtag = feat-active\n").unwrap();

    let work_posix = posix_slash(&work_root);
    let global_cfg = home.join(".gitconfig");
    fs::write(
        &global_cfg,
        format!(
            "[user]\n\tname = Base\n\temail = base@example.invalid\n\
             [includeIf \"gitdir:{work_posix}\"]\n\tpath = {}\n\
             [includeIf \"gitdir/i:{}\"]\n\tpath = {}\n\
             [includeIf \"onbranch:feature/\"]\n\tpath = {}\n",
            inc_work.to_string_lossy().replace('\\', "/"),
            work_posix.to_uppercase(),
            inc_icase.to_string_lossy().replace('\\', "/"),
            inc_branch.to_string_lossy().replace('\\', "/"),
        ),
    )
    .unwrap();

    for repo in [&work_repo, &other_repo] {
        let out = arks_cmd(repo, &home, &global_cfg, &["init", "-q", "-b", "main"]);
        assert!(out.status.success(), "{:?}", out);
    }

    // gitdir: matches work_repo, isolated from other_repo
    let w_email = arks_cmd(
        &work_repo,
        &home,
        &global_cfg,
        &["config", "--get", "user.email"],
    );
    assert!(w_email.status.success());
    assert_eq!(
        String::from_utf8_lossy(&w_email.stdout).trim(),
        "work-include@example.invalid"
    );

    let o_email = arks_cmd(
        &other_repo,
        &home,
        &global_cfg,
        &["config", "--get", "user.email"],
    );
    assert!(o_email.status.success());
    assert_eq!(
        String::from_utf8_lossy(&o_email.stdout).trim(),
        "base@example.invalid"
    );

    // gitdir/i: matches case-insensitively
    let ic = arks_cmd(
        &work_repo,
        &home,
        &global_cfg,
        &["config", "--get", "custom.icase"],
    );
    assert!(ic.status.success());
    assert_eq!(String::from_utf8_lossy(&ic.stdout).trim(), "matched-upper");

    // --show-origin --show-scope preserves global scope and included file path
    let orig = arks_cmd(
        &work_repo,
        &home,
        &global_cfg,
        &[
            "config",
            "--show-origin",
            "--show-scope",
            "--get",
            "custom.org",
        ],
    );
    assert!(orig.status.success());
    let orig_out = String::from_utf8_lossy(&orig.stdout);
    assert!(orig_out.starts_with("global\tfile:"), "got: {orig_out}");
    assert!(orig_out.contains("inc-work.gitconfig"), "got: {orig_out}");
    assert!(
        orig_out.trim_end().ends_with("\tacme-work"),
        "got: {orig_out}"
    );

    // onbranch: unset on main, active on feature/demo
    fs::write(work_repo.join("seed.txt"), "seed\n").unwrap();
    assert!(
        arks_cmd(&work_repo, &home, &global_cfg, &["add", "seed.txt"])
            .status
            .success()
    );
    assert!(
        arks_cmd(
            &work_repo,
            &home,
            &global_cfg,
            &["commit", "-q", "-m", "init"]
        )
        .status
        .success()
    );
    let ob_main = arks_cmd(
        &work_repo,
        &home,
        &global_cfg,
        &["config", "--get", "custom.branchtag"],
    );
    assert_eq!(ob_main.status.code(), Some(1));

    assert!(
        arks_cmd(
            &work_repo,
            &home,
            &global_cfg,
            &["checkout", "-q", "-b", "feature/demo"]
        )
        .status
        .success()
    );
    let ob_feat = arks_cmd(
        &work_repo,
        &home,
        &global_cfg,
        &["config", "--get", "custom.branchtag"],
    );
    assert!(ob_feat.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ob_feat.stdout).trim(),
        "feat-active"
    );
}
