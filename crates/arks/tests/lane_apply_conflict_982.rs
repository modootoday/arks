//! A lane applied with conflicts against `HEAD` is recorded, shown, held as
//! unmerged index entries, and finished by a merge onto `HEAD` or aborted (#982).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §2.14.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Conflict Tester")
        .env("GIT_AUTHOR_EMAIL", "conflict@example.com")
        .env("GIT_COMMITTER_NAME", "Conflict Tester")
        .env("GIT_COMMITTER_EMAIL", "conflict@example.com")
        .env("ARKS_ACTOR", "conflict-tester")
        .env("ARKS_PERSONALITY", personality)
        .env_remove("GIT_INDEX_FILE")
        .env_remove("ARKS_LANE")
        .output()
        .expect("spawn arks")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
    .replace('\r', "")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\n{}",
        out.status.code(),
        text(out)
    );
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn arks(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "arks"), &args.join(" "))
}

fn git(root: &Path, args: &[&str]) -> String {
    ok(&run(root, args, "git"), &args.join(" "))
}

fn numbered() -> String {
    (1..=30).map(|n| format!("{n}\n")).collect()
}

fn set_line(path: &Path, line: usize, value: &str) {
    let text = fs::read_to_string(path).unwrap().replace('\r', "");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    lines[line - 1] = value.to_string();
    fs::write(path, format!("{}\n", lines.join("\n"))).unwrap();
}

/// Lanes `la` (on `pkg-a`) and `lb` (on `pkg-b`); `la` committed `lane-5` on
/// line 5 of `pkg-a/x` and was unapplied, then `main` committed `human-5`.
/// With `delete`, `la` deleted `pkg-a/x` instead.
fn conflicted_repo(delete: bool) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    for d in ["pkg-a", "pkg-b"] {
        fs::create_dir_all(root.join(d)).unwrap();
    }
    fs::write(root.join("pkg-a/x"), numbered()).unwrap();
    fs::write(root.join("pkg-b/y"), numbered()).unwrap();
    arks(&root, &["init", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    arks(&root, &["add", "pkg-a/x", "pkg-b/y"]);
    arks(&root, &["commit", "-m", "init"]);
    arks(&root, &["kinetic", "enable"]);
    for (lane, path, holder) in [("la", "pkg-a", "a"), ("lb", "pkg-b", "b")] {
        arks(&root, &["lane", "create", lane]);
        arks(
            &root,
            &[
                "lease", "acquire", "--path", path, "--lane", lane, "--holder", holder, "--ttl",
                "600",
            ],
        );
    }
    if delete {
        fs::remove_file(root.join("pkg-a/x")).unwrap();
        arks(&root, &["lane", "commit", "la", "-m", "la: delete x"]);
    } else {
        set_line(&root.join("pkg-a/x"), 5, "lane-5");
        arks(&root, &["lane", "commit", "la", "-m", "la five"]);
    }
    arks(&root, &["lane", "unapply", "la"]);
    set_line(&root.join("pkg-a/x"), 5, "human-5");
    git(&root, &["commit", "-q", "-a", "-m", "human: five"]);
    (dir, root)
}

fn apply_la(root: &Path) -> String {
    arks(root, &["lane", "apply", "la"])
}

fn x(root: &Path) -> String {
    fs::read_to_string(root.join("pkg-a/x"))
        .unwrap()
        .replace('\r', "")
}

fn status(root: &Path) -> String {
    git(root, &["status", "--porcelain"])
}

fn lane_json(root: &Path) -> serde_json::Value {
    serde_json::from_str(&arks(root, &["lane", "status", "la", "--json"])).unwrap()
}

/// Remove the conflict markers, keeping the lane line.
fn keep_lane_line(root: &Path) {
    let current = x(root);
    let kept: Vec<&str> = current
        .lines()
        .filter(|l| {
            !(l.starts_with("<<<<<<<")
                || l.starts_with("|||||||")
                || l.starts_with("=======")
                || l.starts_with(">>>>>>>")
                || *l == "human-5"
                || *l == "5")
        })
        .collect::<Vec<_>>();
    fs::write(root.join("pkg-a/x"), format!("{}\n", kept.join("\n"))).unwrap();
}

#[test]
fn apply_conflict_is_recorded_and_visible() {
    let (_dir, root) = conflicted_repo(false);
    let out = apply_la(&root);
    assert!(out.contains("with conflicts on: pkg-a/x"), "{out}");
    assert!(out.contains("arks lane commit la"), "{out}");
    assert!(x(&root).contains("<<<<<<<"), "markers expected");

    let status_json = lane_json(&root);
    let entry = &status_json["lanes"][0];
    assert_eq!(entry["conflicts"][0]["path"], "pkg-a/x", "{status_json}");
    assert_eq!(
        entry["lane"]["apply_conflict"]["paths"][0]["kind"],
        "content"
    );

    let list: serde_json::Value =
        serde_json::from_str(&arks(&root, &["conflict", "list", "--json"])).unwrap();
    assert_eq!(list["lane_conflicts"][0]["lane"], "la", "{list}");
    assert_eq!(list["classic_index_conflicts"], serde_json::json!([]));
    let text_list = arks(&root, &["conflict", "list"]);
    assert!(text_list.contains("lane la"), "{text_list}");
}

#[test]
fn apply_conflict_holds_unmerged_entries_and_blocks_classic_commit() {
    let (_dir, root) = conflicted_repo(false);
    apply_la(&root);
    let head = git(&root, &["rev-parse", "HEAD"]);

    assert_eq!(status(&root), "UU pkg-a/x\n");
    let stages: Vec<String> = git(&root, &["ls-files", "-s", "pkg-a/x"])
        .lines()
        .map(|l| l.split_whitespace().nth(2).unwrap().to_string())
        .collect();
    assert_eq!(stages, ["1", "2", "3"]);

    let commit = run(&root, &["commit", "-m", "bad"], "git");
    assert!(!commit.status.success());
    assert!(
        text(&commit).contains("unmerged files"),
        "{}",
        text(&commit)
    );
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), head);

    // Other lanes and integration wait for the conflict, as Git does.
    let integrate = run(
        &root,
        &["swarm", "integrate", "lane(la)", "--onto", "main"],
        "arks",
    );
    assert!(!integrate.status.success());
    assert!(text(&integrate).contains("unfinished apply conflict"));
}

#[test]
fn hand_resolution_finishes_as_a_merge_onto_head_and_integrates() {
    let (_dir, root) = conflicted_repo(false);
    apply_la(&root);
    let head = git(&root, &["rev-parse", "HEAD"]).trim().to_string();
    let old_lane = git(&root, &["rev-parse", "refs/arks/lanes/la"])
        .trim()
        .to_string();

    // Markers left: refused, nothing moves.
    let refused = run(&root, &["lane", "commit", "la", "-m", "too early"], "arks");
    assert!(!refused.status.success());
    assert!(
        text(&refused).contains("conflict markers"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        git(&root, &["rev-parse", "refs/arks/lanes/la"]).trim(),
        old_lane
    );

    keep_lane_line(&root);
    arks(
        &root,
        &["lane", "commit", "la", "-m", "la: merge onto main"],
    );

    let parents = git(
        &root,
        &["rev-list", "--parents", "-n", "1", "refs/arks/lanes/la"],
    );
    let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
    assert_eq!(parents, [head.as_str(), old_lane.as_str()]);
    let lane = lane_json(&root);
    assert_eq!(lane["lanes"][0]["lane"]["base_commit_oid"], head.as_str());
    assert!(lane["lanes"][0]["lane"].get("apply_conflict").is_none());
    assert_eq!(lane["lanes"][0]["conflicts"], serde_json::json!([]));
    assert!(!status(&root).contains("UU"));

    arks(
        &root,
        &[
            "swarm",
            "integrate",
            "lane(la)",
            "--onto",
            "main",
            "--linear",
        ],
    );
    let line5 = git(&root, &["show", "HEAD:pkg-a/x"])
        .lines()
        .nth(4)
        .map(str::to_string);
    assert_eq!(line5.as_deref(), Some("lane-5"));
    assert_eq!(status(&root), "");
    git(&root, &["fsck", "--full", "--strict"]);
}

/// Beside an `index.lock` that stays, no file, lane or branch changes, and the same command works
/// when the lock is gone.
#[test]
fn a_lock_that_stays_ends_the_resolution_before_anything_moves() {
    // `lane commit` leaves `HEAD` alone, so the merged file differs from it afterwards.
    let commands: [(&[&str], &str); 2] = [
        (&["conflict", "resolve", "--lane", "la", "--ours"], ""),
        (&["lane", "commit", "la", "-m", "merge"], " M pkg-a/x\n"),
    ];
    for (command, then) in commands {
        let (_dir, root) = conflicted_repo(false);
        apply_la(&root);
        if command[0] == "lane" {
            keep_lane_line(&root);
        }
        let state = || {
            let places = ["for-each-ref", "refs/heads", "refs/arks/lanes"];
            let index = fs::read(root.join(".git/index")).unwrap();
            (git(&root, &places), x(&root), index)
        };
        let before = state();
        let lock = root.join(".git/index.lock");
        fs::write(&lock, "").unwrap();
        let out = run(&root, command, "arks");
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(text(&out).contains("index.lock"), "{}", text(&out));
        assert_eq!(state(), before, "{command:?}");
        fs::remove_file(&lock).unwrap();
        arks(&root, command);
        assert_eq!(status(&root), then);
    }
}

#[test]
fn conflict_resolve_takes_one_side() {
    for (side, expected) in [("--theirs", "lane-5"), ("--ours", "human-5")] {
        let (_dir, root) = conflicted_repo(false);
        apply_la(&root);
        let out = arks(&root, &["conflict", "resolve", "--lane", "la", side]);
        assert!(out.contains("merge onto"), "{out}");
        assert_eq!(x(&root).lines().nth(4), Some(expected), "{side}");
        let tree_line = git(&root, &["show", "refs/arks/lanes/la:pkg-a/x"]);
        assert_eq!(tree_line.lines().nth(4), Some(expected), "{side}");
        let msg = git(&root, &["log", "-1", "--format=%s", "refs/arks/lanes/la"]);
        assert_eq!(msg.trim(), "Merge lane 'la' into main");
    }
}

#[test]
fn modify_delete_is_tracked_and_finishes_either_way() {
    let (_dir, root) = conflicted_repo(true);
    let out = apply_la(&root);
    assert!(out.contains("with conflicts on: pkg-a/x"), "{out}");
    assert_eq!(status(&root), "UD pkg-a/x\n");
    assert_eq!(
        lane_json(&root)["lanes"][0]["lane"]["apply_conflict"]["paths"][0]["kind"],
        "modify/delete"
    );
    arks(&root, &["conflict", "resolve", "--theirs"]);
    assert!(!root.join("pkg-a/x").exists());
    let files = git(
        &root,
        &["ls-tree", "-r", "--name-only", "refs/arks/lanes/la"],
    );
    assert_eq!(files, "pkg-b/y\n");

    let (_dir2, root2) = conflicted_repo(true);
    apply_la(&root2);
    arks(&root2, &["lane", "commit", "la", "-m", "la: keep x"]);
    let kept = git(&root2, &["show", "refs/arks/lanes/la:pkg-a/x"]);
    assert_eq!(kept.lines().nth(4), Some("human-5"));
    assert_eq!(status(&root2), "");
}

#[test]
fn unapply_aborts_and_apply_records_it_again() {
    let (_dir, root) = conflicted_repo(false);
    apply_la(&root);
    let mut edited = x(&root);
    edited.push_str("hand edit\n");
    fs::write(root.join("pkg-a/x"), edited).unwrap();

    arks(&root, &["lane", "unapply", "la"]);
    assert_eq!(status(&root), "");
    assert_eq!(x(&root), git(&root, &["show", "HEAD:pkg-a/x"]));
    assert!(
        lane_json(&root)["lanes"][0]["lane"]
            .get("apply_conflict")
            .is_none()
    );

    apply_la(&root);
    assert_eq!(status(&root), "UU pkg-a/x\n");
    arks(&root, &["undo"]);
    assert_eq!(status(&root), "");
    assert!(
        lane_json(&root)["lanes"][0]["lane"]
            .get("apply_conflict")
            .is_none()
    );
}

#[test]
fn other_lanes_wait_while_a_lane_conflict_is_unfinished() {
    let (_dir, root) = conflicted_repo(false);
    arks(&root, &["lane", "unapply", "lb"]);
    apply_la(&root);
    let out = run(&root, &["lane", "apply", "lb"], "arks");
    assert!(!out.status.success());
    assert!(
        text(&out).contains("unfinished apply conflict"),
        "{}",
        text(&out)
    );
    let amend = run(
        &root,
        &["lane", "commit", "la", "--amend", "-m", "x"],
        "arks",
    );
    assert!(!amend.status.success());
}

#[test]
fn committed_overlap_with_another_lane_is_refused_before_any_change() {
    let (_dir, root) = conflicted_repo(false);
    // Give `pkg-a` to a new lane `lc` that commits its own line 5.
    arks(
        &root,
        &["lease", "release", "--path", "pkg-a", "--holder", "a"],
    );
    arks(&root, &["lane", "create", "lc"]);
    arks(
        &root,
        &[
            "lease", "acquire", "--path", "pkg-a", "--lane", "lc", "--holder", "c", "--ttl", "600",
        ],
    );
    set_line(&root.join("pkg-a/x"), 5, "c-5");
    arks(&root, &["lane", "commit", "lc", "-m", "lc five"]);
    let before = x(&root);

    let out = run(&root, &["lane", "apply", "la"], "arks");
    assert!(!out.status.success());
    assert!(
        text(&out).contains("overlap another applied lane"),
        "{}",
        text(&out)
    );
    assert_eq!(x(&root), before);
    let la = lane_json(&root);
    assert_eq!(la["lanes"][0]["lane"]["applied"], false, "{la}");
}

#[test]
fn commit_hooks_run_when_a_conflict_is_finished() {
    let (_dir, root) = conflicted_repo(false);
    apply_la(&root);
    keep_lane_line(&root);
    let hook = root.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let refused = run(&root, &["lane", "commit", "la", "-m", "fin"], "arks");
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(text(&refused).contains("pre-commit"), "{}", text(&refused));
    assert!(lane_json(&root)["lanes"][0]["lane"]["apply_conflict"].is_object());

    arks(&root, &["lane", "commit", "la", "-m", "fin", "--no-verify"]);
    assert!(
        lane_json(&root)["lanes"][0]["lane"]
            .get("apply_conflict")
            .is_none()
    );
}

#[test]
fn abort_keeps_the_lanes_earlier_uncommitted_edits() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/x"), numbered()).unwrap();
    arks(&root, &["init", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    arks(&root, &["add", "pkg-a/x"]);
    arks(&root, &["commit", "-m", "init"]);
    arks(&root, &["kinetic", "enable"]);
    arks(&root, &["lane", "create", "la"]);
    arks(
        &root,
        &[
            "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl", "600",
        ],
    );
    set_line(&root.join("pkg-a/x"), 5, "lane-5");
    arks(&root, &["lane", "commit", "la", "-m", "la five"]);
    set_line(&root.join("pkg-a/x"), 20, "wip-20");
    arks(&root, &["lane", "status", "la"]);
    arks(&root, &["lane", "unapply", "la"]);
    set_line(&root.join("pkg-a/x"), 5, "human-5");
    git(&root, &["commit", "-q", "-a", "-m", "human: five"]);

    apply_la(&root);
    assert!(x(&root).contains("wip-20"));
    let mut edited = x(&root);
    edited.push_str("hand\n");
    fs::write(root.join("pkg-a/x"), edited).unwrap();

    arks(&root, &["lane", "unapply", "la"]);
    assert_eq!(status(&root), "");
    apply_la(&root);
    let again = x(&root);
    assert!(again.contains("wip-20"), "{again}");
    assert!(!again.contains("hand\n"), "{again}");
}

#[test]
fn sibling_lanes_work_and_delete_is_refused_while_a_conflict_is_open() {
    let (_dir, root) = conflicted_repo(false);
    apply_la(&root);
    let mut y = fs::read_to_string(root.join("pkg-b/y")).unwrap();
    y.push_str("b1\n");
    fs::write(root.join("pkg-b/y"), y).unwrap();
    arks(&root, &["lane", "commit", "lb", "-m", "lb one"]);
    arks(&root, &["lane", "create", "lc"]);
    arks(&root, &["lane", "unapply", "lc"]);
    assert!(status(&root).contains("UU pkg-a/x"));

    let delete = run(&root, &["lane", "delete", "la", "--force"], "arks");
    assert!(!delete.status.success());
    assert!(
        text(&delete).contains("apply conflict"),
        "{}",
        text(&delete)
    );
}
