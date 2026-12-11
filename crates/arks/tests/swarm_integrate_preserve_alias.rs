//! End-to-end CLI tests: `arks swarm integrate --preserve` is a second spelling of
//! `--linear`, reports the `linear` mode, and the help says what the modes do (#985).
//!
//! Spec: `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.5 item 2.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn run_arks(cwd: &Path, args: &[&str], personality: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Lane Tester")
        .env("GIT_AUTHOR_EMAIL", "lane@example.com")
        .env("GIT_COMMITTER_NAME", "Lane Tester")
        .env("GIT_COMMITTER_EMAIL", "lane@example.com")
        .env("ARKS_ACTOR", "lane-tester")
        .env("ARKS_PERSONALITY", personality)
        .output()
        .expect("spawn arks")
}

fn ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn body(extra: &[&str]) -> String {
    let mut s: String = (1..=30).map(|n| format!("{n}\n")).collect();
    for e in extra {
        s.push_str(e);
        s.push('\n');
    }
    s
}

/// Workspace with lanes `la` (`pkg-a`) and `lb` (`pkg-b`), one commit each on top of `main`.
fn repo_with_two_lanes() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    ok(&run_arks(&root, &["init", "-b", "main"], "arks"), "init");
    fs::write(root.join("pkg-a/x"), body(&[])).unwrap();
    fs::write(root.join("pkg-b/y"), body(&[])).unwrap();
    ok(&run_arks(&root, &["add", "-A"], "arks"), "add");
    ok(
        &run_arks(&root, &["commit", "-m", "init"], "arks"),
        "commit",
    );
    ok(&run_arks(&root, &["kinetic", "enable"], "arks"), "enable");
    for (lane, pkg, holder, file, line, msg) in [
        ("la", "pkg-a", "a", "pkg-a/x", "a1", "la one"),
        ("lb", "pkg-b", "b", "pkg-b/y", "b1", "lb one"),
    ] {
        ok(
            &run_arks(&root, &["lane", "create", lane], "arks"),
            "lane create",
        );
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", pkg, "--lane", lane, "--holder", holder, "--ttl",
                    "600",
                ],
                "arks",
            ),
            "lease",
        );
        fs::write(root.join(file), body(&[line])).unwrap();
        ok(
            &run_arks(&root, &["lane", "commit", lane, "-m", msg], "arks"),
            "lane commit",
        );
    }
    (dir, root)
}

fn git(root: &Path, args: &[&str]) -> String {
    ok(&run_arks(root, args, "git"), "git")
}

fn rev(root: &Path, name: &str) -> String {
    git(root, &["rev-parse", name]).trim().to_string()
}

/// What an integration left on `main`, in terms that do not depend on commit timestamps.
#[derive(Debug, PartialEq)]
struct Shape {
    mode: String,
    integrated_count: u64,
    /// `(subject, change id carried over from the source)` per integrated commit, in order.
    integrated: Vec<(String, bool)>,
    /// `<parent count> <author> <subject>` for every commit of `main`, newest first.
    history: Vec<String>,
    tree: String,
}

fn integrate(flag: &str) -> Shape {
    let (_dir, root) = repo_with_two_lanes();
    let la = rev(&root, "refs/arks/lanes/la");
    let lb = rev(&root, "refs/arks/lanes/lb");
    let out: serde_json::Value = serde_json::from_str(&ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la,
                &lb,
                "--onto",
                "main",
                flag,
                "--json",
            ],
            "arks",
        ),
        "swarm integrate",
    ))
    .unwrap();

    let source_change_id = |oid: &str| {
        git(
            &root,
            &[
                "log",
                "-1",
                "--format=%(trailers:key=Arks-Change-Id,valueonly,separator=)",
                oid,
            ],
        )
        .trim()
        .to_string()
    };
    let integrated = out["integrated_commits"]
        .as_array()
        .map(|commits| {
            commits
                .iter()
                .map(|c| {
                    let new = c["commit_oid"].as_str().unwrap();
                    let src = c["source_commit_oid"].as_str().unwrap();
                    assert!([la.as_str(), lb.as_str()].contains(&src), "source {src}");
                    let kept = !source_change_id(src).is_empty()
                        && source_change_id(src) == source_change_id(new);
                    (c["subject"].as_str().unwrap().to_string(), kept)
                })
                .collect()
        })
        .unwrap_or_default();

    // `%p` prints the abbreviated parents separated by spaces: count them.
    let history = git(&root, &["log", "--format=%p|%an|%s", "main"])
        .lines()
        .map(|l| {
            let (parents, rest) = l.split_once('|').unwrap();
            format!("{} {rest}", parents.split_whitespace().count())
        })
        .collect();

    Shape {
        mode: out["mode"].as_str().unwrap().to_string(),
        integrated_count: out["integrated_count"].as_u64().unwrap(),
        integrated,
        history,
        tree: rev(&root, "main^{tree}"),
    }
}

#[test]
fn preserve_is_the_linear_mode_and_reports_it() {
    let preserve = integrate("--preserve");
    let linear = integrate("--linear");

    // One spelling, one mode: identical report and identical history shape.
    assert_eq!(preserve, linear);
    assert_eq!(preserve.mode, "linear");
    assert_eq!(preserve.integrated_count, 2);
    // What the mode preserves: one commit per source commit with its subject, author,
    // and change id; what it does not: merge structure (every commit has one parent).
    assert_eq!(
        preserve.integrated,
        [("la one".to_string(), true), ("lb one".to_string(), true)]
    );
    assert_eq!(
        preserve.history,
        [
            "1 Lane Tester|lb one",
            "1 Lane Tester|la one",
            "0 Lane Tester|init"
        ]
    );
}

#[test]
fn squash_is_a_different_mode_from_preserve() {
    let squash = integrate("--squash");
    assert_eq!(squash.mode, "squash");
    assert!(squash.integrated.is_empty());
    // One folded commit on top of `init`, with the same content as the linear replay.
    assert_eq!(squash.history.len(), 2);
    assert_eq!(squash.tree, integrate("--preserve").tree);
}

#[test]
fn preserve_text_summary_names_the_linear_mode() {
    let (_dir, root) = repo_with_two_lanes();
    let la = rev(&root, "refs/arks/lanes/la");
    let text = ok(
        &run_arks(
            &root,
            &["swarm", "integrate", &la, "--onto", "main", "--preserve"],
            "arks",
        ),
        "swarm integrate --preserve",
    );
    assert!(text.contains("(linear)"), "summary: {text}");
}

#[test]
fn preserve_and_squash_cannot_be_combined() {
    let (_dir, root) = repo_with_two_lanes();
    let la = rev(&root, "refs/arks/lanes/la");
    let main_before = rev(&root, "main");
    let out = run_arks(
        &root,
        &[
            "swarm",
            "integrate",
            &la,
            "--onto",
            "main",
            "--preserve",
            "--squash",
        ],
        "arks",
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(rev(&root, "main"), main_before);
}

#[test]
fn help_says_what_the_three_modes_do() {
    let dir = TempDir::new().unwrap();
    for args in [
        &["swarm", "integrate", "--help"][..],
        &["swarm", "--help"][..],
    ] {
        let help = ok(&run_arks(dir.path(), args, "arks"), "swarm help");
        let line = |flag: &str| {
            help.lines()
                .find(|l| l.trim_start().starts_with(flag))
                .unwrap_or_else(|| panic!("no `{flag}` description in help:\n{help}"))
                .to_string()
        };
        assert!(line("--squash ").contains("one new commit"), "{help}");
        assert!(line("--linear ").contains("Replay each"), "{help}");
        assert!(
            line("--preserve ").contains("Same mode as `--linear`"),
            "{help}"
        );
        assert!(help.contains("reported as `linear`"), "{help}");
        assert!(help.contains("not object IDs or merge structure"), "{help}");
    }
}
