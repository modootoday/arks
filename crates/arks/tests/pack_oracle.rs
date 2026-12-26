//! Packs, bitmaps, fast-export streams, commit-graphs and multi-pack-indexes
//! written by arks, read back by stock git.
//!
//! Stock git is the oracle only: it builds the fixture repositories and
//! checks what arks wrote (`index-pack`, `verify-pack`, `rev-list
//! --test-bitmap`, `fast-import`, `commit-graph verify`, `multi-pack-index
//! verify`). The tests are skipped when `git` is not on PATH.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn cmd(dir: &Path, prog: &str, args: &[&str], stdin: &[u8]) -> (bool, Vec<u8>, String) {
    let mut child = Command::new(prog)
        .args(args)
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
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("ARKS_PERSONALITY", "git")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (ok, out, err) = cmd(dir, "git", args, b"");
    assert!(ok, "git {args:?} failed: {err}");
    String::from_utf8(out).unwrap().trim().to_string()
}

fn arks(dir: &Path, args: &[&str], stdin: &[u8]) -> Vec<u8> {
    let (ok, out, err) = cmd(dir, env!("CARGO_BIN_EXE_arks"), args, stdin);
    assert!(ok, "arks {args:?} failed: {err}");
    out
}

/// A small history with similar file versions (deltas), a merge and tags.
fn fixture() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    git(d, &["init", "-q", "-b", "main", "."]);
    let mut text = String::new();
    for i in 0..200 {
        text.push_str(&format!("line {i} of a file that changes a little\n"));
    }
    for round in 0..4 {
        text.push_str(&format!("round {round}\n"));
        std::fs::write(d.join("big.txt"), &text).unwrap();
        std::fs::write(d.join(format!("f{round}.txt")), format!("{round}\n")).unwrap();
        git(d, &["add", "."]);
        git(d, &["commit", "-q", "-m", &format!("round {round}")]);
    }
    git(d, &["tag", "-a", "-m", "tag", "v1", "HEAD~1"]);
    git(d, &["checkout", "-q", "-b", "side", "HEAD~2"]);
    std::fs::write(d.join("side.txt"), "side\n").unwrap();
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "side"]);
    git(d, &["checkout", "-q", "main"]);
    git(d, &["merge", "-q", "--no-ff", "-m", "merge", "side"]);
    tmp
}

fn object_set(dir: &Path, idx: &str) -> Vec<String> {
    let out = git(dir, &["verify-pack", "-v", idx]);
    let mut v: Vec<String> = out
        .lines()
        .filter(|l| l.len() > 40 && l.as_bytes()[40] == b' ')
        .map(|l| l[..40].to_string())
        .collect();
    v.sort();
    v
}

#[test]
fn packs_read_back_by_stock_git() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    let want = {
        let out = git(d, &["rev-list", "--objects", "--all"]);
        let mut v: Vec<String> = out.lines().map(|l| l[..40].to_string()).collect();
        v.sort();
        v
    };
    for (i, opts) in [
        vec!["--revs", "--all"],
        vec!["--revs", "--all", "--delta-base-offset"],
        vec!["--revs", "--all", "--window=0"],
        vec!["--revs", "--all", "--depth=1", "--compression=0"],
        vec!["--revs", "--all", "--index-version=1"],
        vec![
            "--all",
            "--include-tag",
            "--threads=1",
            "--window-memory=1m",
        ],
    ]
    .into_iter()
    .enumerate()
    {
        let base = format!("out{i}");
        let mut args = vec!["pack-objects"];
        args.extend(opts.iter().copied());
        args.push(&base);
        let hex = String::from_utf8(arks(d, &args, b"")).unwrap();
        let idx = format!("{base}-{}.idx", hex.trim());
        assert_eq!(object_set(d, &idx), want, "{opts:?}");
    }
    // --stdout packs go through index-pack.
    let pack = arks(d, &["pack-objects", "--revs", "--stdout"], b"main\n^v1\n");
    let (ok, out, err) = cmd(d, "git", &["index-pack", "--stdin"], &pack);
    assert!(ok, "index-pack: {err}");
    assert!(String::from_utf8_lossy(&out).starts_with("pack\t"));
    // An object-list pack holds exactly the listed objects.
    let head = git(d, &["rev-parse", "HEAD"]);
    let tree = git(d, &["rev-parse", "HEAD^{tree}"]);
    let pack = arks(
        d,
        &["pack-objects", "--stdout"],
        format!("{head}\n{tree} name\n").as_bytes(),
    );
    let (ok, _, err) = cmd(d, "git", &["index-pack", "--stdin"], &pack);
    assert!(ok, "index-pack: {err}");
}

#[test]
fn bitmaps_pass_stock_test_bitmap() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    arks(
        d,
        &[
            "pack-objects",
            "--revs",
            "--all",
            "--write-bitmap-index",
            ".git/objects/pack/pack",
        ],
        b"",
    );
    let (ok, _, err) = cmd(d, "git", &["rev-list", "--test-bitmap", "main"], b"");
    assert!(ok, "test-bitmap: {err}");
    assert!(err.contains("OK!"), "{err}");
}

#[test]
fn fast_export_streams_import_into_stock_git() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    let stream = arks(d, &["fast-export", "--all", "--signed-tags=strip"], b"");
    let target = tempfile::tempdir().unwrap();
    let t = target.path();
    git(t, &["init", "-q", "--bare", "."]);
    let (ok, _, err) = cmd(t, "git", &["fast-import", "--quiet"], &stream);
    assert!(ok, "fast-import: {err}");
    for r in ["refs/heads/main", "refs/heads/side", "refs/tags/v1"] {
        assert_eq!(git(d, &["rev-parse", r]), git(t, &["rev-parse", r]), "{r}");
    }
}

#[test]
fn fast_export_streams_import_into_arks_fast_import() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    let stream = arks(d, &["fast-export", "--all", "--signed-tags=strip"], b"");
    let target = tempfile::tempdir().unwrap();
    let t = target.path();
    arks(t, &["init", "-q", "--bare", "-b", "main", "."], b"");
    arks(t, &["fast-import", "--quiet"], &stream);
    for r in ["refs/heads/main", "refs/heads/side", "refs/tags/v1"] {
        assert_eq!(
            git(d, &["rev-parse", &format!("{r}^{{tree}}")]),
            git(t, &["rev-parse", &format!("{r}^{{tree}}")]),
            "{r} tree mismatch"
        );
    }
    let (ok, _, err) = cmd(t, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "fsck after arks fast-import: {err}");
    assert!(
        !err.contains("dangling"),
        "unexpected dangling objects after arks fast-import:\n{err}"
    );
}

#[test]
fn fast_import_handles_trailing_newlines_inline_and_nested_paths() {
    if !git_available() {
        return;
    }
    let target = tempfile::tempdir().unwrap();
    let t = target.path();
    arks(t, &["init", "-q", "--bare", "-b", "fi-br", "."], b"");
    let stream = b"blob\nmark :1\ndata 6\nhello\ncommit refs/heads/fi-br\nmark :2\ncommitter Test <t@example.com> 1700000000 +0000\ndata 3\nfi\nM 100644 :1 a.txt\nM 100644 inline dir/sub.txt\ndata 7\nnested\ndone\n";
    arks(t, &["fast-import", "--quiet"], stream);
    assert_eq!(git(t, &["show", "fi-br:a.txt"]), "hello");
    assert_eq!(git(t, &["show", "fi-br:dir/sub.txt"]), "nested");
    let (ok, _, err) = cmd(t, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "fsck: {err}");
    assert!(
        !err.contains("dangling"),
        "unexpected dangling objects:\n{err}"
    );
}

#[test]
fn commit_graph_and_midx_verify_with_stock_git() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    arks(d, &["commit-graph", "write", "--reachable"], b"");
    let (ok, _, err) = cmd(d, "git", &["commit-graph", "verify"], b"");
    assert!(ok, "commit-graph verify: {err}");
    arks(d, &["commit-graph", "write", "--reachable", "--split"], b"");
    let (ok, _, err) = cmd(d, "git", &["commit-graph", "verify"], b"");
    assert!(ok, "split commit-graph verify: {err}");
    git(d, &["repack", "-adq"]);
    arks(d, &["multi-pack-index", "write"], b"");
    let (ok, _, err) = cmd(d, "git", &["multi-pack-index", "verify"], b"");
    assert!(ok, "multi-pack-index verify: {err}");
}

/// `repack -ad` removes the packs a multi-pack-index names, so the index goes
/// too; stock git then finds a sound repository.
#[test]
fn repack_all_removes_the_multi_pack_index_of_deleted_packs() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    git(d, &["repack", "-dq"]);
    std::fs::write(d.join("late.txt"), "late\n").unwrap();
    git(d, &["add", "late.txt"]);
    git(d, &["commit", "-q", "-m", "late"]);
    git(d, &["repack", "-dq"]);
    git(d, &["multi-pack-index", "write", "--bitmap"]);
    let midx = d.join(".git/objects/pack/multi-pack-index");
    assert!(midx.is_file());

    arks(d, &["repack", "-adq"], b"");

    let (ok, _, err) = cmd(d, "git", &["fsck", "--full"], b"");
    assert!(ok, "fsck after repack -ad: {err}");
    assert!(!midx.exists());
    let left: Vec<String> = std::fs::read_dir(d.join(".git/objects/pack"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("multi-pack-index"))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

/// When the multi-pack-index cannot be removed, the packs it names stay.
#[test]
fn repack_all_keeps_the_packs_when_the_multi_pack_index_stays() {
    if !git_available() {
        return;
    }
    let repo = fixture();
    let d = repo.path();
    arks(d, &["repack", "-dq"], b"");
    let pack_dir = d.join(".git/objects/pack");
    // A directory in its place cannot be removed as a file.
    std::fs::create_dir_all(pack_dir.join("multi-pack-index/x")).unwrap();
    let packs = || -> Vec<String> {
        std::fs::read_dir(&pack_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".pack"))
            .collect()
    };
    let before = packs();
    assert!(!before.is_empty());
    std::fs::write(d.join("late.txt"), "late\n").unwrap();
    arks(d, &["add", "late.txt"], b"");
    arks(d, &["commit", "-q", "-m", "late"], b"");

    let (ok, _, _) = cmd(d, env!("CARGO_BIN_EXE_arks"), &["repack", "-adq"], b"");

    assert!(!ok, "repack must report the failure");
    let after = packs();
    assert!(before.iter().all(|p| after.contains(p)), "{after:?}");
}

#[test]
fn repack_deltifies_and_passes_stock_verify_pack_and_fsck() {
    if !git_available() {
        return;
    }
    let dir_a = tempfile::tempdir().unwrap();
    let dir_g = tempfile::tempdir().unwrap();
    let mut stream = String::from(
        "commit refs/heads/main\nmark :1\n\
         author Oracle <oracle@example.com> 1700000000 +0000\n\
         committer Oracle <oracle@example.com> 1700000000 +0000\n\
         data 4\ninit\n",
    );
    for f in 0..30 {
        let body = (0..40)
            .map(|l| format!("line {l:02}: rev 0 file {f:02}\n"))
            .collect::<String>();
        stream.push_str(&format!(
            "M 100644 inline src/f{f:02}.txt\ndata {}\n{body}",
            body.len()
        ));
    }
    for c in 2..=60 {
        let f = c % 10;
        let body = (0..40)
            .map(|l| {
                format!(
                    "line {l:02}: rev {} file {f:02}\n",
                    if l == c % 40 { c } else { 0 }
                )
            })
            .collect::<String>();
        let msg = format!("rev {c}");
        stream.push_str(&format!(
            "commit refs/heads/main\nmark :{c}\n\
             author Oracle <oracle@example.com> {} +0000\n\
             committer Oracle <oracle@example.com> {} +0000\n\
             data {}\n{msg}\nfrom :{}\n\
             M 100644 inline src/f{f:02}.txt\ndata {}\n{body}",
            1700000000 + c * 60,
            1700000000 + c * 60,
            msg.len(),
            c - 1,
            body.len()
        ));
    }
    for d in [dir_a.path(), dir_g.path()] {
        git(d, &["init", "-q", "-b", "main"]);
        let (ok, _, err) = cmd(d, "git", &["fast-import", "--quiet"], stream.as_bytes());
        assert!(ok, "fast-import: {err}");
        git(d, &["checkout", "-q", "main"]);
    }

    arks(dir_a.path(), &["repack", "-ad", "-q"], b"");
    git(dir_g.path(), &["repack", "-ad", "-q"]);

    let pack_size = |root: &std::path::Path| -> (u64, Vec<std::path::PathBuf>) {
        let mut total = 0u64;
        let mut idxs = Vec::new();
        for e in std::fs::read_dir(root.join(".git/objects/pack"))
            .unwrap()
            .flatten()
        {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "pack") {
                total += e.metadata().unwrap().len();
            } else if p.extension().is_some_and(|x| x == "idx") {
                idxs.push(p);
            }
        }
        (total, idxs)
    };
    let (arks_bytes, arks_idxs) = pack_size(dir_a.path());
    let (git_bytes, _) = pack_size(dir_g.path());
    assert_eq!(arks_idxs.len(), 1, "repack -ad should yield one pack");
    let ratio = arks_bytes as f64 / git_bytes.max(1) as f64;
    assert!(
        ratio <= 1.25,
        "arks deltified pack {arks_bytes}B vs git {git_bytes}B (ratio {ratio:.2}x > 1.25x)"
    );

    let idx_str = arks_idxs[0].to_string_lossy().into_owned();
    let (ok, out_bytes, err) = cmd(dir_a.path(), "git", &["verify-pack", "-v", &idx_str], b"");
    assert!(ok, "verify-pack: {err}");
    let out = String::from_utf8_lossy(&out_bytes);
    assert!(
        out.contains("chain length = 1"),
        "expected delta chains in verify-pack output:\n{out}"
    );
    let (ok, _, err) = cmd(dir_a.path(), "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "fsck: {err}");

    // Second repack without -f exercises zero-inflate/zero-deflate pack reuse.
    arks(dir_a.path(), &["repack", "-ad", "-q"], b"");
    let (reused_bytes, reused_idxs) = pack_size(dir_a.path());
    assert_eq!(reused_idxs.len(), 1);
    assert!(
        reused_bytes as f64 / git_bytes.max(1) as f64 <= 1.25,
        "reused pack {reused_bytes}B vs git {git_bytes}B"
    );
    let reused_idx_str = reused_idxs[0].to_string_lossy().into_owned();
    let (ok, _, err) = cmd(
        dir_a.path(),
        "git",
        &["verify-pack", "-v", &reused_idx_str],
        b"",
    );
    assert!(ok, "verify-pack (reused): {err}");
    let (ok, _, err) = cmd(dir_a.path(), "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "fsck (reused): {err}");
}
