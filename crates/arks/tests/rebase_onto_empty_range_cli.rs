//! `rebase --onto <newbase> <upstream>` with an empty replay range (#974).
//!
//! git-rebase(1) (<https://git-scm.com/docs/git-rebase>) replays `<upstream>..<branch>`
//! onto `<newbase>`. When that range is empty the branch is still reset to `<newbase>`
//! (`git rebase --onto main~1 main` drops the top commit of `main`). The "is up to
//! date" short-circuit applies only when the branch already sits on the new base.
//!
//! Fixed expectations run with arks alone. `matches_stock_git_oracle` additionally
//! compares arks with stock git case by case and skips when git is not installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const FIXED_DATE: &str = "2026-01-01T00:00:00Z";

fn with_env(cmd: &mut Command, dir: &Path) {
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("TERM", "xterm")
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_AUTHOR_DATE", FIXED_DATE)
        .env("GIT_COMMITTER_DATE", FIXED_DATE);
}

fn arks(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    with_env(&mut cmd, dir);
    cmd.env("ARKS_PERSONALITY", "git")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn stock_git(dir: &Path, args: &[&str]) -> Output {
    // arks-oracle: stock git is invoked strictly as a test oracle.
    let mut cmd = Command::new("git");
    with_env(&mut cmd, dir);
    cmd.args(args).output().expect("spawn git oracle")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args);
    assert!(
        out.status.success(),
        "arks {args:?} failed (code={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

fn commit_file(dir: &Path, file: &str, body: &str, msg: &str) {
    fs::write(dir.join(file), body).unwrap();
    ok(dir, &["add", file]);
    ok(dir, &["commit", "-q", "-m", msg]);
}

/// `main` with commits `one`, `two`, `three`, each rewriting file `a`.
fn base_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    ok(dir, &["init", "-q", "-b", "main"]);
    ok(dir, &["config", "core.autocrlf", "false"]);
    commit_file(dir, "a", "a\n", "one");
    commit_file(dir, "a", "a\nb\n", "two");
    commit_file(dir, "a", "a\nb\nc\n", "three");
}

/// Branch `topic` on top of `main` with commits `t1`, `t2` in file `t`; stays on `topic`.
fn add_topic(dir: &Path) {
    ok(dir, &["checkout", "-q", "-b", "topic"]);
    commit_file(dir, "t", "t1\n", "t1");
    commit_file(dir, "t", "t1\nt2\n", "t2");
}

/// Two more commits on the current branch, `f1` and `f2`, in files of their own.
fn add_files(dir: &Path) {
    commit_file(dir, "f1", "1\n", "f1");
    commit_file(dir, "f2", "2\n", "f2");
}

fn subjects(dir: &Path, rev: &str) -> String {
    ok(dir, &["log", "--format=%s", rev])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn rev(dir: &Path, name: &str) -> String {
    ok(dir, &["rev-parse", name]).trim().to_string()
}

fn head_ref(dir: &Path) -> String {
    let out = arks(dir, &["symbolic-ref", "-q", "HEAD"]);
    if out.status.success() {
        text(&out.stdout).trim().to_string()
    } else {
        "detached".into()
    }
}

/// Reflog messages of `name`, newest first, read from `.git/logs`.
fn reflog(dir: &Path, name: &str) -> Vec<String> {
    let raw = fs::read_to_string(dir.join(".git/logs").join(name)).unwrap_or_default();
    raw.lines()
        .rev()
        .map(|l| l.split_once('\t').map(|(_, m)| m).unwrap_or("").to_string())
        .collect()
}

fn status(dir: &Path) -> String {
    ok(dir, &["status", "--porcelain"])
}

fn rebase_in_progress(dir: &Path) -> bool {
    dir.join(".git/rebase-merge").exists() || dir.join(".git/rebase-apply").exists()
}

#[test]
fn onto_older_base_with_empty_range_moves_the_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    let old_tip = rev(&repo, "main");
    let new_base = rev(&repo, "main~1");

    let out = arks(&repo, &["rebase", "--onto", "main~1", "main"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "Successfully rebased and updated refs/heads/main.\n"
    );

    assert_eq!(head_ref(&repo), "refs/heads/main");
    assert_eq!(rev(&repo, "main"), new_base);
    assert_eq!(subjects(&repo, "HEAD"), "two one");
    assert_eq!(rev(&repo, "ORIG_HEAD"), old_tip);
    assert_eq!(status(&repo), "");
    assert_eq!(fs::read_to_string(repo.join("a")).unwrap(), "a\nb\n");
    assert!(!rebase_in_progress(&repo));

    let head_log = reflog(&repo, "HEAD");
    assert_eq!(head_log[0], "rebase (finish): returning to refs/heads/main");
    assert_eq!(head_log[1], "rebase (start): checkout main~1");
    assert_eq!(
        reflog(&repo, "refs/heads/main")[0],
        format!("rebase (finish): refs/heads/main onto {new_base}")
    );
}

#[test]
fn onto_older_base_can_drop_several_commits_quietly() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);

    let out = arks(&repo, &["rebase", "-q", "--onto", "main~2", "main"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), "");
    assert_eq!(subjects(&repo, "main"), "one");
    assert_eq!(fs::read_to_string(repo.join("a")).unwrap(), "a\n");
}

#[test]
fn local_changes_refuse_and_leave_everything_untouched() {
    let tmp = tempfile::tempdir().unwrap();

    // Unstaged change.
    let repo = tmp.path().join("dirty");
    base_repo(&repo);
    let tip = rev(&repo, "main");
    fs::write(repo.join("a"), "a\nb\nc\nx\n").unwrap();
    let out = arks(&repo, &["rebase", "--onto", "main~1", "main"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: cannot rebase: You have unstaged changes.\nerror: Please commit or stash them.\n"
    );
    assert_eq!(rev(&repo, "main"), tip);
    assert_eq!(head_ref(&repo), "refs/heads/main");
    assert_eq!(status(&repo), " M a\n");
    assert_eq!(fs::read_to_string(repo.join("a")).unwrap(), "a\nb\nc\nx\n");
    assert!(
        arks(&repo, &["rev-parse", "-q", "--verify", "ORIG_HEAD"])
            .stdout
            .is_empty()
    );
    assert!(!rebase_in_progress(&repo));

    // Staged change.
    let repo = tmp.path().join("staged");
    base_repo(&repo);
    let tip = rev(&repo, "main");
    fs::write(repo.join("a"), "a\nb\nc\nx\n").unwrap();
    ok(&repo, &["add", "a"]);
    let out = arks(&repo, &["rebase", "--onto", "main~1", "main"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        "error: cannot rebase: Your index contains uncommitted changes.\nerror: Please commit or stash them.\n"
    );
    assert_eq!(rev(&repo, "main"), tip);
    assert_eq!(status(&repo), "M  a\n");
    assert!(!rebase_in_progress(&repo));
}

#[test]
fn autostash_carries_local_changes_across_the_reset() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    add_files(&repo);
    // `a` is not touched by the dropped commit `f2`, so the stash reapplies cleanly.
    fs::write(repo.join("a"), "a\nb\nc\nx\n").unwrap();

    let out = arks(
        &repo,
        &["rebase", "--autostash", "--onto", "main~1", "main"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(subjects(&repo, "main"), "f1 three two one");
    assert!(!repo.join("f2").exists());
    assert_eq!(status(&repo), " M a\n");
    assert_eq!(fs::read_to_string(repo.join("a")).unwrap(), "a\nb\nc\nx\n");
    assert!(
        !arks(&repo, &["rev-parse", "-q", "--verify", "refs/stash"])
            .status
            .success(),
        "the autostash must not be left behind"
    );
}

#[test]
fn three_argument_form_resets_the_named_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    ok(&repo, &["branch", "topic"]);
    ok(&repo, &["checkout", "-q", "-b", "side", "main~2"]);
    let old_tip = rev(&repo, "topic");

    let out = arks(&repo, &["rebase", "--onto", "main~1", "main", "topic"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stderr),
        "Successfully rebased and updated refs/heads/topic.\n"
    );
    assert_eq!(head_ref(&repo), "refs/heads/topic");
    assert_eq!(subjects(&repo, "topic"), "two one");
    assert_eq!(subjects(&repo, "main"), "three two one");
    assert_eq!(rev(&repo, "ORIG_HEAD"), old_tip);
    assert_eq!(status(&repo), "");
}

#[test]
fn onto_ancestor_of_upstream_still_replays_the_range() {
    let tmp = tempfile::tempdir().unwrap();

    // Upstream is another branch: topic's commits move below main's tip.
    let repo = tmp.path().join("topic");
    base_repo(&repo);
    add_topic(&repo);
    let old_tip = rev(&repo, "topic");
    let out = arks(&repo, &["rebase", "--onto", "main~1", "main"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(subjects(&repo, "topic"), "t2 t1 two one");
    assert_eq!(rev(&repo, "ORIG_HEAD"), old_tip);
    assert_eq!(status(&repo), "");

    // Upstream is an ancestor of the branch itself: `f1` is cut out, `f2` is kept.
    let repo = tmp.path().join("cut");
    base_repo(&repo);
    add_files(&repo);
    let out = arks(&repo, &["rebase", "--onto", "main~2", "main~1"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(subjects(&repo, "main"), "f2 three two one");
    assert!(!repo.join("f1").exists());
    assert!(repo.join("f2").exists());
}

#[test]
fn branch_already_on_new_base_is_up_to_date() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    let tip = rev(&repo, "main");
    let entries = reflog(&repo, "HEAD").len();

    for args in [
        ["rebase", "--onto", "main", "main"],
        ["rebase", "--onto", "main~1", "main~1"],
    ] {
        let out = arks(&repo, &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(
            text(&out.stdout),
            "Current branch main is up to date.\n",
            "{args:?}"
        );
        assert_eq!(text(&out.stderr), "", "{args:?}");
        assert_eq!(rev(&repo, "main"), tip, "{args:?}");
    }
    assert_eq!(reflog(&repo, "HEAD").len(), entries, "no reflog entry");

    ok(&repo, &["checkout", "-q", "--detach"]);
    let out = arks(&repo, &["rebase", "--onto", "HEAD", "HEAD"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "HEAD is up to date.\n");
    assert_eq!(rev(&repo, "HEAD"), tip);
}

/// On `topic` with `f1` and `f2`; `main` has the change `f1` as a commit of its own, and its
/// commit `three`, where `topic` begins, does not.
fn picked(dir: &Path) {
    ok(dir, &["checkout", "-q", "-b", "topic"]);
    add_files(dir);
    ok(dir, &["checkout", "-q", "main"]);
    commit_file(dir, "m", "m\n", "m");
    ok(dir, &["cherry-pick", "topic~1"]);
    ok(dir, &["checkout", "-q", "topic"]);
}

#[test]
fn a_branch_on_the_new_base_keeps_what_upstream_has_too() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    picked(&repo);
    let tip = rev(&repo, "topic");

    for option in ["--merge", "--apply"] {
        let out = arks(&repo, &["rebase", option, "--onto", "main~2", "main"]);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert_eq!(
            text(&out.stdout),
            "Current branch topic is up to date.\n",
            "{option}"
        );
        assert_eq!(rev(&repo, "topic"), tip, "{option}");
        assert!(repo.join("f1").exists(), "{option}");
    }
    // Edits that are not committed stay too.
    fs::write(repo.join("a"), "a\nb\nc\nx\n").unwrap();
    let onto = ["--onto", "main~2", "main"];
    ok(&repo, &[&["rebase", "--autostash"], &onto[..]].concat());
    assert_eq!(rev(&repo, "topic"), tip);
    assert_eq!(status(&repo), " M a\n");
    ok(&repo, &["checkout", "--", "a"]);
    // Forced, the commit goes, and also on another base.
    ok(&repo, &[&["rebase", "-q", "-f"], &onto[..]].concat());
    assert_eq!(subjects(&repo, "topic"), "f2 three two one");
    ok(&repo, &["reset", "-q", "--hard", &tip]);
    ok(&repo, &["rebase", "-q", "--onto", "main~3", "main"]);
    assert_eq!(subjects(&repo, "topic"), "f2 two one");
}

#[test]
fn detached_head_with_empty_range_moves_head_only() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    base_repo(&repo);
    ok(&repo, &["checkout", "-q", "--detach"]);
    let old_tip = rev(&repo, "HEAD");

    let out = arks(&repo, &["rebase", "--onto", "HEAD~1", "HEAD"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stderr),
        "Successfully rebased and updated detached HEAD.\n"
    );
    assert_eq!(head_ref(&repo), "detached");
    assert_eq!(subjects(&repo, "HEAD"), "two one");
    assert_eq!(subjects(&repo, "main"), "three two one");
    assert_eq!(rev(&repo, "ORIG_HEAD"), old_tip);
    assert_eq!(status(&repo), "");
}

// ---------------------------------------------------------------------------
// Stock git oracle
// ---------------------------------------------------------------------------

/// Everything a rebase leaves behind that a user or script can observe.
fn observe(dir: &Path, out: &Output) -> String {
    let git = |args: &[&str]| {
        let o = stock_git(dir, args);
        format!(
            "{}{}",
            text(&o.stdout),
            if o.status.success() { "" } else { "<fail>\n" }
        )
    };
    let branch = text(&stock_git(dir, &["symbolic-ref", "-q", "--short", "HEAD"]).stdout);
    let mut s = String::new();
    s.push_str(&format!("rc={:?}\n", out.status.code()));
    s.push_str(&format!("stdout:\n{}", text(&out.stdout)));
    s.push_str(&format!("stderr:\n{}", text(&out.stderr)));
    s.push_str(&format!(
        "head-ref: {}",
        git(&["symbolic-ref", "-q", "HEAD"])
    ));
    s.push_str(&format!("head: {}", git(&["rev-parse", "HEAD"])));
    s.push_str(&format!("refs:\n{}", git(&["for-each-ref", "refs/heads"])));
    s.push_str(&format!(
        "orig-head: {}",
        git(&["rev-parse", "-q", "--verify", "ORIG_HEAD"])
    ));
    s.push_str(&format!("status:\n{}", git(&["status", "--porcelain"])));
    s.push_str(&format!("diff:\n{}", git(&["diff", "HEAD"])));
    s.push_str(&format!("stash:\n{}", git(&["stash", "list"])));
    // The two newest HEAD entries are the ones the rebase itself wrote.
    s.push_str(&format!(
        "reflog HEAD:\n{}",
        git(&["reflog", "show", "-2", "--format=%H %gs", "HEAD"])
    ));
    if !branch.trim().is_empty() {
        s.push_str(&format!(
            "reflog {}:\n{}",
            branch.trim(),
            git(&["reflog", "show", "-1", "--format=%H %gs", branch.trim()])
        ));
    }
    s.push_str(&format!("in-progress: {}\n", rebase_in_progress(dir)));
    s
}

/// Stock git's output without the sequence that clears the line before its last message:
/// git 2.43.0 writes it into a pipe too, git 2.56.1 does not.
fn without_clear_line(mut out: Output) -> Output {
    let text = String::from_utf8(out.stderr).unwrap();
    out.stderr = text
        .replace("\r\x1b[KSuccessfully rebased", "Successfully rebased")
        .into_bytes();
    out
}

#[test]
fn matches_stock_git_oracle() {
    if !Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skip: stock git not available; oracle comparison not run");
        return;
    }

    type Setup = fn(&Path);
    let none: Setup = |_| {};
    let dirty: Setup = |d| fs::write(d.join("a"), "a\nb\nc\nx\n").unwrap();
    let staged: Setup = |d| {
        fs::write(d.join("a"), "a\nb\nc\nx\n").unwrap();
        ok(d, &["add", "a"]);
    };
    let untracked: Setup = |d| fs::write(d.join("u"), "u\n").unwrap();
    let detach: Setup = |d| {
        ok(d, &["checkout", "-q", "--detach"]);
    };
    let topic_eq_main: Setup = |d| {
        ok(d, &["branch", "topic"]);
        ok(d, &["checkout", "-q", "-b", "side", "main~2"]);
    };
    let side: Setup = |d| {
        ok(d, &["checkout", "-q", "-b", "side", "main~2"]);
    };
    let topic: Setup = add_topic;
    let topic_from_main: Setup = |d| {
        add_topic(d);
        ok(d, &["checkout", "-q", "main"]);
    };
    let files: Setup = add_files;
    let files_dirty: Setup = |d| {
        add_files(d);
        fs::write(d.join("a"), "a\nb\nc\nx\n").unwrap();
    };
    let files_detached: Setup = |d| {
        add_files(d);
        ok(d, &["checkout", "-q", "--detach"]);
    };

    let files_on_side: Setup = |d| {
        add_files(d);
        ok(d, &["checkout", "-q", "-b", "side", "main~2"]);
    };
    // `topic` leaves main at its second commit.
    let forked: Setup = |d| {
        ok(d, &["checkout", "-q", "-b", "topic", "main~1"]);
        commit_file(d, "t", "t1\n", "t1");
    };
    let forked_dirty: Setup = |d| {
        ok(d, &["checkout", "-q", "-b", "topic", "main~1"]);
        commit_file(d, "t", "t1\n", "t1");
        fs::write(d.join("a"), "a\nx\n").unwrap();
    };
    // `lone` has no commit in common with main.
    let lone: Setup = |d| {
        ok(d, &["checkout", "-q", "--orphan", "lone"]);
        ok(d, &["rm", "-q", "-r", "-f", "."]);
        commit_file(d, "l", "1\n", "l1");
        commit_file(d, "l", "1\n2\n", "l2");
    };
    let lone_from_main: Setup = |d| {
        ok(d, &["checkout", "-q", "--orphan", "lone"]);
        ok(d, &["rm", "-q", "-r", "-f", "."]);
        commit_file(d, "l", "1\n", "l1");
        ok(d, &["checkout", "-q", "main"]);
    };

    let taken: Setup = picked;
    let taken_dirty: Setup = |d| {
        picked(d);
        fs::write(d.join("a"), "a\nb\nc\nx\n").unwrap();
    };
    let taken_detached: Setup = |d| {
        picked(d);
        ok(d, &["checkout", "-q", "--detach"]);
    };

    let cases: &[(&str, Setup, &[&str])] = &[
        ("repro", none, &["--onto", "main~1", "main"]),
        ("repro-quiet", none, &["-q", "--onto", "main~1", "main"]),
        ("drop-two", none, &["--onto", "main~2", "main"]),
        ("dirty", dirty, &["--onto", "main~1", "main"]),
        ("staged", staged, &["--onto", "main~1", "main"]),
        ("untracked", untracked, &["--onto", "main~1", "main"]),
        (
            "autostash",
            files_dirty,
            &["--autostash", "--onto", "main~1", "main"],
        ),
        (
            "three-arg",
            topic_eq_main,
            &["--onto", "main~1", "main", "topic"],
        ),
        (
            "three-arg-self",
            side,
            &["--onto", "main~1", "main", "main"],
        ),
        ("replay", topic, &["--onto", "main~1", "main"]),
        (
            "replay-three-arg",
            topic_from_main,
            &["--onto", "main~1", "main", "topic"],
        ),
        ("cut-middle", files, &["--onto", "main~2", "main~1"]),
        ("onto-x-x", none, &["--onto", "main", "main"]),
        ("onto-x-x-older", none, &["--onto", "main~1", "main~1"]),
        ("plain-up-to-date", topic, &["main"]),
        ("keep-base", topic, &["--keep-base", "main"]),
        ("detached", detach, &["--onto", "HEAD~1", "HEAD"]),
        ("detached-x-x", detach, &["--onto", "HEAD", "HEAD"]),
        (
            "detached-replay",
            files_detached,
            &["--onto", "HEAD~2", "HEAD~1"],
        ),
        (
            "cut-middle-quiet",
            files,
            &["-q", "--onto", "main~2", "main~1"],
        ),
        (
            "cut-middle-three-arg",
            files_on_side,
            &["--onto", "main~2", "main~1", "main"],
        ),
        ("fork-keep-base", forked, &["--keep-base", "main"]),
        (
            "fork-keep-base-quiet",
            forked,
            &["-q", "--keep-base", "main"],
        ),
        ("fork-onto-its-base", forked, &["--onto", "main~1", "main"]),
        ("fork-onto-below", forked, &["--onto", "main~2", "main"]),
        (
            "fork-onto-below-quiet",
            forked,
            &["-q", "--onto", "main~2", "main"],
        ),
        ("fork-plain", forked, &["main"]),
        ("root-onto", lone, &["--onto", "main", "--root"]),
        ("root-onto-quiet", lone, &["-q", "--onto", "main", "--root"]),
        (
            "root-onto-branch",
            lone_from_main,
            &["--onto", "main", "--root", "lone"],
        ),
        ("nothing-quiet", topic, &["-q", "main"]),
        ("nothing-dirty", dirty, &["--onto", "main", "main"]),
        ("nothing-staged", staged, &["--onto", "main", "main"]),
        ("nothing-dirty-fork", forked_dirty, &["--keep-base", "main"]),
        ("taken", taken, &["--onto", "main~2", "main"]),
        ("taken-quiet", taken, &["-q", "--onto", "main~2", "main"]),
        (
            "taken-detached",
            taken_detached,
            &["--onto", "main~2", "main"],
        ),
        ("taken-dirty", taken_dirty, &["--onto", "main~2", "main"]),
        (
            "taken-autostash",
            taken_dirty,
            &["--autostash", "--onto", "main~2", "main"],
        ),
    ];

    let tmp = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for (name, setup, args) in cases {
        let mut full = vec!["rebase"];
        full.extend_from_slice(args);

        // Both repositories are built by the same commands with fixed dates, so
        // object ids are identical and the observations compare byte for byte.
        let ours = tmp.path().join(format!("{name}-arks"));
        base_repo(&ours);
        setup(&ours);
        let ours_seen = observe(&ours, &arks(&ours, &full));

        let theirs = tmp.path().join(format!("{name}-git"));
        base_repo(&theirs);
        setup(&theirs);
        let theirs_seen = observe(&theirs, &without_clear_line(stock_git(&theirs, &full)));

        if ours_seen != theirs_seen {
            failures.push(format!(
                "case {name} ({full:?})\n--- stock git\n{theirs_seen}--- arks\n{ours_seen}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "arks differs from stock git:\n{}",
        failures.join("\n")
    );
}
