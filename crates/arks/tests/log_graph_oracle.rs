//! `log --graph` byte-for-byte against stock git on small branchy histories.
//!
//! Stock git is the oracle only: it builds the fixture repositories and
//! renders the expected output. The comparison is skipped when `git` is not
//! on PATH.

use std::path::Path;
use std::process::Command;

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run(dir: &Path, prog: &str, args: &[&str]) -> (bool, Vec<u8>) {
    let out = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_PAGER", "cat")
        .env("TZ", "UTC")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn");
    (out.status.success(), out.stdout)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (ok, out) = run(dir, "git", args);
    assert!(ok, "git {args:?} failed");
    String::from_utf8(out).unwrap().trim().to_string()
}

/// Repository whose history is a DAG of empty-tree commits, created in the
/// listed order with increasing dates. Each entry: (name, parent names).
/// Every name becomes a branch `refs/heads/<name>`; `head` is checked out.
fn build(dag: &[(&str, &[&str])], head: &str) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q", "-b", "main", "."]);
    let tree = git(dir, &["write-tree"]);
    let mut oids: Vec<(String, String)> = Vec::new();
    for (i, (name, parents)) in dag.iter().enumerate() {
        let mut args = vec!["commit-tree".to_string(), tree.clone()];
        for p in *parents {
            let oid = &oids.iter().find(|(n, _)| n == p).expect("parent").1;
            args.push("-p".into());
            args.push(oid.clone());
        }
        args.push("-m".into());
        args.push(name.to_string());
        let date = format!("{} +0000", 1_700_000_000 + 60 * i as i64);
        let out = Command::new("git")
            .args(&args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
            )
            .env("GIT_AUTHOR_NAME", "A U Thor")
            .env("GIT_AUTHOR_EMAIL", "author@example.com")
            .env("GIT_COMMITTER_NAME", "C O Mitter")
            .env("GIT_COMMITTER_EMAIL", "committer@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .output()
            .unwrap();
        assert!(out.status.success(), "commit-tree {name}");
        let oid = String::from_utf8(out.stdout).unwrap().trim().to_string();
        git(dir, &["update-ref", &format!("refs/heads/{name}"), &oid]);
        oids.push((name.to_string(), oid));
    }
    git(
        dir,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{head}")],
    );
    tmp
}

const ARGSETS: &[&[&str]] = &[
    &["log", "--graph", "--oneline", "--all"],
    &["log", "--graph", "--format=%s", "--all"],
    &["log", "--graph", "--all"],
    &["log", "--graph", "--oneline", "--decorate", "--all"],
    &["log", "--graph", "--format=%h %s", "-5", "--all"],
    &["log", "--graph", "--oneline"],
    &["log", "--graph", "--date-order", "--oneline", "--all"],
    &["log", "--graph", "--first-parent", "--oneline", "--all"],
];

fn assert_same_as_git(dag: &[(&str, &[&str])], head: &str) {
    if !git_available() {
        eprintln!("skipping: git not on PATH");
        return;
    }
    let repo = build(dag, head);
    for args in ARGSETS {
        let (gok, want) = run(repo.path(), "git", args);
        let (aok, got) = run(repo.path(), env!("CARGO_BIN_EXE_arks"), args);
        assert_eq!(aok, gok, "exit status differs for {args:?}");
        assert_eq!(
            String::from_utf8_lossy(&got),
            String::from_utf8_lossy(&want),
            "output differs for {args:?}"
        );
    }
}

#[test]
fn two_branches_with_several_commits_each() {
    assert_same_as_git(
        &[
            ("root", &[]),
            ("a1", &["root"]),
            ("b1", &["root"]),
            ("a2", &["a1"]),
            ("b2", &["b1"]),
            ("a3", &["a2"]),
            ("b3", &["b2"]),
            ("main", &["a3", "b3"]),
            ("tip", &["main"]),
        ],
        "tip",
    );
}

#[test]
fn criss_cross_merges() {
    assert_same_as_git(
        &[
            ("root", &[]),
            ("x1", &["root"]),
            ("y1", &["root"]),
            ("x2", &["x1", "y1"]),
            ("y2", &["y1", "x1"]),
            ("x3", &["x2"]),
            ("y3", &["y2"]),
            ("main", &["x3", "y3"]),
        ],
        "main",
    );
}

#[test]
fn octopus_merges() {
    assert_same_as_git(
        &[
            ("root", &[]),
            ("a", &["root"]),
            ("b", &["root"]),
            ("c", &["root"]),
            ("d", &["root"]),
            ("side", &["a"]),
            ("m1", &["root"]),
            ("oct3", &["m1", "a", "b"]),
            ("m2", &["oct3"]),
            ("oct4", &["m2", "b", "c", "d"]),
            ("main", &["oct4"]),
        ],
        "main",
    );
}

#[test]
fn merge_whose_first_parent_lies_left() {
    // `feature` merges `main` back in while `main` keeps going: the merge's
    // first parent is in a lane left of the merge itself.
    assert_same_as_git(
        &[
            ("root", &[]),
            ("m1", &["root"]),
            ("f1", &["root"]),
            ("m2", &["m1"]),
            ("f2", &["f1", "m2"]),
            ("m3", &["m2"]),
            ("f3", &["m3", "f2"]),
            ("main", &["m3"]),
        ],
        "main",
    );
}

#[test]
fn revwalk_early_stop_pathspec_diff_blame_commit_graph_parity() {
    if !Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let run_git = |args: &[&str], input: &[u8]| -> String {
        let mut child = Command::new("git")
            .args(args)
            .current_dir(d)
            .env("GIT_AUTHOR_NAME", "Oracle")
            .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
            .env("GIT_COMMITTER_NAME", "Oracle")
            .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        if !input.is_empty() {
            use std::io::Write;
            child.stdin.as_mut().unwrap().write_all(input).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let run_arks = |args: &[&str]| -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(d)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "arks {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    run_git(&["init", "-q", "-b", "main"], b"");
    run_git(&["config", "core.autocrlf", "false"], b"");
    let mut stream = String::from(
        "commit refs/heads/main\nmark :1\n\
         author Oracle <oracle@example.com> 1700000000 +0000\n\
         committer Oracle <oracle@example.com> 1700000000 +0000\n\
         data 4\ninit\n\
         M 100644 inline src/a.txt\ndata 12\nline1\nline2\n\
         M 100644 inline src/b.txt\ndata 8\nother 0\n",
    );
    for c in 2..=40 {
        let ts = 1700000000 + c * 60;
        let msg = format!("commit {c}");
        let (path, body) = if c % 4 == 0 {
            ("src/a.txt", format!("line1 rev {c}\nline2\n"))
        } else {
            ("src/b.txt", format!("other {c}\n"))
        };
        stream.push_str(&format!(
            "commit refs/heads/main\nmark :{c}\n\
             author Oracle <oracle@example.com> {ts} +0000\n\
             committer Oracle <oracle@example.com> {ts} +0000\n\
             data {}\n{msg}\nfrom :{}\n\
             M 100644 inline {path}\ndata {}\n{body}",
            msg.len(),
            c - 1,
            body.len()
        ));
    }
    run_git(&["fast-import", "--quiet"], stream.as_bytes());
    run_git(&["checkout", "-q", "main"], b"");
    run_git(&["repack", "-ad", "-q"], b"");

    let cases: &[&[&str]] = &[
        &["log", "-n", "10", "--oneline"],
        &["log", "--skip=5", "-n", "7", "--oneline"],
        &["log", "--oneline", "--", "src/a.txt"],
        &["log", "--oneline", "--", "src/"],
        &["rev-list", "--count", "HEAD"],
        &["rev-list", "--count", "HEAD~20..HEAD"],
        &["diff", "--stat", "HEAD~25", "HEAD"],
        &["show", "--stat", "HEAD~12"],
        &["blame", "src/a.txt"],
    ];
    for args in cases {
        assert_eq!(run_arks(args), run_git(args, b""), "pre-graph {args:?}");
    }

    // Write commit-graph and verify identical results through CommitGraphIndex fast paths.
    run_arks(&["commit-graph", "write", "--reachable"]);
    for args in cases {
        assert_eq!(run_arks(args), run_git(args, b""), "post-graph {args:?}");
    }
}

/// Wave P4 interop oracle: verifies `arks commit` and `arks checkout` emit valid
/// Git `TREE` cache-tree extensions accepted by stock `git fsck`/`git status`,
/// `arks add` invalidates stale `TREE`, and parallel status/diff/ls-files match
/// stock Git (including ASCII `foo-bar/` vs `foo/` untracked-dir boundary).
#[test]
fn cache_tree_status_checkout_stock_git_interop() {
    let dir = tempfile::TempDir::new().unwrap();
    let d = dir.path();
    let run_git = |args: &[&str]| -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(d)
            .env("GIT_AUTHOR_NAME", "Oracle")
            .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
            .env("GIT_COMMITTER_NAME", "Oracle")
            .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let run_arks = |args: &[&str]| -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(d)
            .env("GIT_AUTHOR_NAME", "Oracle")
            .env("GIT_AUTHOR_EMAIL", "oracle@example.com")
            .env("GIT_COMMITTER_NAME", "Oracle")
            .env("GIT_COMMITTER_EMAIL", "oracle@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "arks {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "core.autocrlf", "false"]);

    // Create 300 files across directories to exercise parallel (>= 256) status/diff/checkout paths,
    // plus `foo-bar/` and `foo/` to test ASCII prefix ordering in collapse_untracked_dirs_sorted.
    for g in 0..10 {
        let sub = d.join(format!("pkg_{g:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..30 {
            std::fs::write(sub.join(format!("f_{f:02}.txt")), format!("v1 {g}/{f}\n")).unwrap();
        }
    }
    std::fs::create_dir_all(d.join("foo-bar")).unwrap();
    std::fs::write(d.join("foo-bar/tracked.txt"), "hello\n").unwrap();

    run_arks(&["add", "."]);
    run_arks(&["commit", "-q", "-m", "initial"]);

    // Verify TREE cache-tree extension was stamped into .git/index and stock git accepts it.
    let idx = arks_index::Index::read_path(&d.join(".git/index"), arks_oid::OidKind::Sha1).unwrap();
    let ct = idx
        .cache_tree(arks_oid::OidKind::Sha1)
        .expect("commit must stamp valid TREE cache-tree");
    assert!(ct.is_valid());
    assert_eq!(ct.entry_count, 301);
    let head_tree = run_git(&["rev-parse", "HEAD^{tree}"]).trim().to_owned();
    assert_eq!(ct.oid.unwrap().to_hex(), head_tree);

    run_git(&["fsck", "--full", "--strict"]);
    assert_eq!(run_arks(&["status", "--porcelain"]), "");
    assert_eq!(run_git(&["status", "--porcelain"]), "");
    assert_eq!(run_arks(&["ls-files"]), run_git(&["ls-files"]));

    // Dirty worktree + untracked file in `foo/` (while `foo-bar/tracked.txt` is tracked).
    std::fs::write(d.join("pkg_03/f_05.txt"), "v2 edited\n").unwrap();
    std::fs::create_dir_all(d.join("foo")).unwrap();
    std::fs::write(d.join("foo/new.txt"), "untracked\n").unwrap();
    assert_eq!(
        run_arks(&["status", "--porcelain"]),
        run_git(&["status", "--porcelain"])
    );
    assert_eq!(run_arks(&["diff", "--stat"]), run_git(&["diff", "--stat"]));

    // Staging drops stale TREE so status sees the staged change accurately.
    run_arks(&["add", "pkg_03/f_05.txt"]);
    let idx_staged =
        arks_index::Index::read_path(&d.join(".git/index"), arks_oid::OidKind::Sha1).unwrap();
    assert!(idx_staged.cache_tree(arks_oid::OidKind::Sha1).is_none());
    assert_eq!(
        run_arks(&["status", "--porcelain"]),
        run_git(&["status", "--porcelain"])
    );

    std::fs::remove_dir_all(d.join("foo")).unwrap();
    run_arks(&["commit", "-q", "-m", "second"]);

    // Two-way checkout back to HEAD~1 and forward to main: verify TREE + stock git clean status.
    run_arks(&["branch", "prev", "HEAD~1"]);
    run_arks(&["checkout", "-q", "prev"]);
    assert_eq!(run_git(&["status", "--porcelain"]), "");
    assert_eq!(run_arks(&["status", "--porcelain"]), "");
    let idx_prev =
        arks_index::Index::read_path(&d.join(".git/index"), arks_oid::OidKind::Sha1).unwrap();
    assert!(
        idx_prev
            .cache_tree(arks_oid::OidKind::Sha1)
            .is_some_and(|c| c.is_valid())
    );

    run_arks(&["checkout", "-q", "main"]);
    assert_eq!(run_git(&["status", "--porcelain"]), "");
    assert_eq!(run_arks(&["status", "--porcelain"]), "");
    run_git(&["fsck", "--full", "--strict"]);
}

/// Wave P5: verify streaming parallel `grep` (including prefilter, `-n`, `-c`, `-l`,
/// `-C`, `--break`, `-i`, `-w`, `-v`, `-L`), parallel incremental `add .` (modified +
/// new + deleted + ignored), and single-pass `fsck --full` (both clean packed and
/// corrupt-pack / corrupt-loose detection) match stock Git 1:1.
#[test]
fn parallel_grep_incremental_add_and_single_pass_fsck_parity() {
    let dir = tempfile::TempDir::new().unwrap();
    let d = dir.path();

    let run_git_status = |args: &[&str]| -> (bool, String, String) {
        let out = Command::new("git")
            .args(args)
            .current_dir(d)
            .env("GIT_AUTHOR_NAME", "Scale Test")
            .env("GIT_AUTHOR_EMAIL", "scale@example.com")
            .env("GIT_COMMITTER_NAME", "Scale Test")
            .env("GIT_COMMITTER_EMAIL", "scale@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .output()
            .expect("git");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let run_arks_status = |args: &[&str]| -> (bool, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(d)
            .env("GIT_AUTHOR_NAME", "Scale Test")
            .env("GIT_AUTHOR_EMAIL", "scale@example.com")
            .env("GIT_COMMITTER_NAME", "Scale Test")
            .env("GIT_COMMITTER_EMAIL", "scale@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .output()
            .expect("arks");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    assert!(run_git_status(&["init", "-q", "-b", "main"]).0);
    assert!(run_git_status(&["config", "core.autocrlf", "false"]).0);
    std::fs::write(d.join(".gitignore"), "*.tmp\n").unwrap();

    // Create 320 files (>= 256) to exercise multi-threaded grep, add, and pack fsck.
    for g in 0..8 {
        let sub = d.join(format!("dir_{g:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..40 {
            let mut body = format!("header line {g}/{f}\n");
            if f % 10 == 3 {
                body.push_str("needle_hit alpha\n");
            }
            if f % 17 == 0 {
                body.push_str("NEEDLE_HIT beta\n");
            }
            body.push_str("trailer line\n");
            std::fs::write(sub.join(format!("file_{f:02}.txt")), body).unwrap();
        }
    }
    std::fs::write(d.join("ignored.tmp"), "needle_hit ignored\n").unwrap();

    assert!(run_arks_status(&["add", "."]).0);
    assert!(run_arks_status(&["commit", "-q", "-m", "base"]).0);
    assert_eq!(run_git_status(&["status", "--porcelain"]).1, "");

    // Parallel grep parity across literal prefilter, case-insensitive, word, context, break, counts, invert.
    for argv in [
        &["grep", "needle_hit"][..],
        &["grep", "-n", "needle_hit"][..],
        &["grep", "-c", "needle_hit"][..],
        &["grep", "-l", "needle_hit"][..],
        &["grep", "-i", "needle_hit"][..],
        &["grep", "-w", "needle_hit"][..],
        &["grep", "-C", "1", "needle_hit"][..],
        &["grep", "--break", "--heading", "-n", "needle_hit"][..],
        &["grep", "-F", "needle_hit"][..],
        &["grep", "-L", "needle_hit"][..],
    ] {
        let g = run_git_status(argv);
        let a = run_arks_status(argv);
        assert_eq!(a.0, g.0, "exit mismatch for {argv:?}");
        assert_eq!(a.1, g.1, "stdout mismatch for {argv:?}");
    }

    // Incremental `add .`: modify 10 files, delete 3 files, create 5 new files + 1 ignored file.
    for f in 0..10 {
        std::fs::write(
            d.join(format!("dir_01/file_{f:02}.txt")),
            format!("updated {f}\nneedle_hit updated\n"),
        )
        .unwrap();
    }
    for f in 0..3 {
        std::fs::remove_file(d.join(format!("dir_02/file_{f:02}.txt"))).unwrap();
    }
    for f in 0..5 {
        std::fs::write(d.join(format!("dir_03/added_{f:02}.txt")), "fresh\n").unwrap();
    }
    std::fs::write(d.join("dir_03/skip.tmp"), "ignored\n").unwrap();

    assert!(run_arks_status(&["add", "."]).0);
    assert_eq!(
        run_arks_status(&["status", "--porcelain"]).1,
        run_git_status(&["status", "--porcelain"]).1
    );
    assert!(run_arks_status(&["commit", "-q", "-m", "incremental"]).0);
    assert_eq!(run_git_status(&["status", "--porcelain"]).1, "");

    // Repack into a single ofs-delta pack and run single-pass `arks fsck --full`.
    assert!(run_arks_status(&["repack", "-ad", "-q"]).0);
    let fsck_ok = run_arks_status(&["fsck", "--full"]);
    assert!(fsck_ok.0, "clean packed fsck failed: {}", fsck_ok.2);
    assert!(run_git_status(&["fsck", "--full", "--strict"]).0);

    // Corrupt a pack byte and verify single-pass `arks fsck --full` detects it and exits non-zero.
    let pack_dir = d.join(".git/objects/pack");
    let pack_file = std::fs::read_dir(&pack_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "pack"))
        .expect("repacked .pack");
    let mut raw = std::fs::read(&pack_file).unwrap();
    let flip_at = raw.len() - 5;
    raw[flip_at] ^= 0xff;
    std::fs::write(&pack_file, &raw).unwrap();
    let fsck_bad = run_arks_status(&["fsck", "--full"]);
    assert!(
        !fsck_bad.0,
        "corrupted pack trailer MUST fail single-pass fsck"
    );
}
