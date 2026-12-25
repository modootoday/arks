//! Packs of repositories with `extensions.objectFormat = sha256`, written by stock git and
//! read by arks, and the other way round.
//!
//! The pack layouts are made with an odd and an even number of objects: an index read with
//! the wrong id length has a plausible size for every second number.
//! Primary: <https://git-scm.com/docs/gitformat-pack>.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run_in(program: &str, cwd: &Path, args: &[&str], input: &[u8]) -> (bool, Vec<u8>, String) {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let bytes = input.to_vec();
    let feed = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let out = child.wait_with_output().unwrap();
    feed.join().unwrap();
    (
        out.status.success(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run(program: &str, cwd: &Path, args: &[&str]) -> String {
    let (ok, out, err) = run_in(program, cwd, args, b"");
    assert!(ok, "{program} {args:?}: {err}");
    String::from_utf8(out).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    run("git", cwd, args)
}

fn arks(cwd: &Path, args: &[&str]) -> String {
    run(ARKS, cwd, args)
}

/// Commits with nested trees, a file that deltas well, a small one, and an annotated tag
/// when `tag` is set, which makes the number of objects differ by one.
fn repo(root: &Path, commits: usize, tag: bool) -> PathBuf {
    let dir = root.join("repo");
    std::fs::create_dir_all(dir.join("d/e")).unwrap();
    git(
        &dir,
        &["init", "-q", "-b", "main", "--object-format=sha256"],
    );
    // The maintenance that git starts after a commit works in the background and can hold
    // `multi-pack-index.lock` when the test has git write that file.
    git(&dir, &["config", "maintenance.auto", "false"]);
    for n in 0..commits {
        commit(&dir, n);
    }
    if tag {
        git(&dir, &["tag", "-a", "-m", "tag", "v1"]);
    }
    dir
}

fn commit(dir: &Path, n: usize) {
    let mut big = String::new();
    for line in 0..400 {
        big.push_str(&format!("line {line} of the large file\n"));
    }
    big.push_str(&format!("changed in {n}\n"));
    std::fs::write(dir.join("big"), big).unwrap();
    std::fs::write(dir.join("d/e/small"), format!("{n}\n")).unwrap();
    git(dir, &["add", "big", "d/e/small"]);
    git(dir, &["commit", "-qm", &format!("commit {n}")]);
}

/// Every object git finds, by name.
fn objects(dir: &Path) -> BTreeMap<String, String> {
    git(
        dir,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname) %(objecttype) %(objectsize)",
        ],
    )
    .lines()
    .map(|l| {
        let (name, rest) = l.split_once(' ').unwrap();
        (name.to_string(), rest.to_string())
    })
    .collect()
}

/// arks reads every object as git does, and walks the same history.
fn reads_like_git(dir: &Path, what: &str) {
    let all = objects(dir);
    assert!(!all.is_empty(), "{what}");
    let names: String = all.keys().map(|n| format!("{n}\n")).collect();
    let args = ["cat-file", "--batch"];
    let (_, want, _) = run_in("git", dir, &args, names.as_bytes());
    let (ok, got, err) = run_in(ARKS, dir, &args, names.as_bytes());
    assert!(ok, "{what}: {err}");
    assert!(got == want, "{what}: {} objects differ from git", all.len());
    for args in [
        &["log", "--format=%H %T %P %s", "--all"][..],
        &["ls-tree", "-r", "HEAD"],
        &["rev-list", "--all", "--count"],
        &["diff", "--stat", "HEAD~1", "HEAD"],
    ] {
        assert_eq!(arks(dir, args), git(dir, args), "{what}: {args:?}");
    }
    let sorted = |s: String| {
        let mut v: Vec<String> = s.lines().map(|l| l[..64].to_string()).collect();
        v.sort();
        v
    };
    let walk = ["rev-list", "HEAD", "--objects"];
    assert_eq!(sorted(arks(dir, &walk)), sorted(git(dir, &walk)), "{what}");
    if !dir.join(".git/objects/info/alternates").exists() {
        let (ok, out, err) = run_in(ARKS, dir, &["fsck"], b"");
        let out = String::from_utf8_lossy(&out);
        assert!(ok, "{what}: arks fsck: {out}{err}");
    }
}

/// git accepts everything arks wrote, and nothing was lost.
fn git_accepts(dir: &Path, before: &BTreeMap<String, String>, what: &str) {
    git(dir, &["fsck", "--full", "--strict"]);
    let now = objects(dir);
    for (name, rest) in before {
        assert_eq!(now.get(name), Some(rest), "{what}: {name} is lost");
    }
    let packs = dir.join(".git/objects/pack");
    for entry in std::fs::read_dir(&packs).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "pack") {
            git(dir, &["verify-pack", path.to_str().unwrap()]);
            std::fs::copy(&path, dir.join("strict.pack")).unwrap();
            git(
                dir,
                &["index-pack", "--strict", "-o", "strict.idx", "strict.pack"],
            );
            for name in ["strict.pack", "strict.idx", "strict.rev"] {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
    }
    reads_like_git(dir, what);
}

const PARITY: [(usize, bool); 4] = [(2, false), (2, true), (5, false), (5, true)];

#[test]
fn a_pack_with_an_odd_or_even_number_of_objects_is_read() {
    let mut parities = [false; 2];
    for (commits, tag) in PARITY {
        let tmp = TempDir::new().unwrap();
        let dir = repo(tmp.path(), commits, tag);
        let n = objects(&dir).len();
        parities[n % 2] = true;
        reads_like_git(&dir, &format!("{n} loose"));
        git(&dir, &["repack", "-adq"]);
        reads_like_git(&dir, &format!("{n} packed, deltas by offset"));
        git(
            &dir,
            &["-c", "repack.useDeltaBaseOffset=false", "repack", "-adfq"],
        );
        reads_like_git(&dir, &format!("{n} packed, deltas by name"));
    }
    assert_eq!(parities, [true, true], "both parities are covered");
}

#[test]
fn several_packs_and_the_files_beside_them_are_read() {
    for tag in [false, true] {
        let tmp = TempDir::new().unwrap();
        let dir = repo(tmp.path(), 2, tag);
        git(&dir, &["repack", "-dq"]);
        for n in 2..5 {
            commit(&dir, n);
            git(&dir, &["repack", "-dq"]);
        }
        reads_like_git(&dir, "several packs");
        git(&dir, &["multi-pack-index", "write"]);
        reads_like_git(&dir, "multi-pack-index");
        commit(&dir, 5);
        git(&dir, &["repack", "-dq"]);
        reads_like_git(&dir, "multi-pack-index and a newer pack");
        git(&dir, &["commit-graph", "write", "--reachable"]);
        reads_like_git(&dir, "commit-graph");
        git(&dir, &["repack", "-adbq"]);
        reads_like_git(&dir, "bitmap");
        let packs = dir.join(".git/objects/pack");
        let pack = std::fs::read_dir(&packs)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "pack"))
            .unwrap();
        std::fs::write(pack.with_extension("keep"), "").unwrap();
        commit(&dir, 6);
        reads_like_git(&dir, "kept pack and loose objects");
        git(tmp.path(), &["clone", "-q", "--shared", "repo", "shared"]);
        let shared = tmp.path().join("shared");
        commit(&shared, 7);
        git(&shared, &["repack", "-dlq"]);
        reads_like_git(&shared, "alternates");
    }
}

#[test]
fn packs_arks_writes_keep_every_object_and_pass_git() {
    for (commits, tag) in PARITY {
        for command in [
            &["gc"][..],
            &["gc", "--prune=now"],
            &["repack", "-a", "-d"],
            &["repack", "-d"],
        ] {
            for packed in [false, true] {
                let tmp = TempDir::new().unwrap();
                let dir = repo(tmp.path(), commits, tag);
                if packed {
                    git(&dir, &["repack", "-adq"]);
                    commit(&dir, commits);
                }
                let before = objects(&dir);
                arks(&dir, command);
                let what = format!("{command:?}, {} objects, packed {packed}", before.len());
                git_accepts(&dir, &before, &what);
            }
        }
    }
}

#[test]
fn index_files_arks_writes_pass_git() {
    for tag in [false, true] {
        let tmp = TempDir::new().unwrap();
        let dir = repo(tmp.path(), 3, tag);
        git(&dir, &["repack", "-dq"]);
        commit(&dir, 3);
        git(&dir, &["repack", "-dq"]);
        let before = objects(&dir);
        arks(&dir, &["multi-pack-index", "write"]);
        git(&dir, &["multi-pack-index", "verify"]);
        git_accepts(&dir, &before, "multi-pack-index by arks");
        arks(&dir, &["commit-graph", "write", "--reachable"]);
        git(&dir, &["commit-graph", "verify"]);
        git_accepts(&dir, &before, "commit-graph by arks");
    }
}
