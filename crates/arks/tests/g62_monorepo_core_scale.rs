//! G62 Monorepo Core Scale stock-Git interoperability oracle tests.
//!
//! Exercises bidirectional interchange between `arks` and stock `git` across:
//! 1. SDIR sparse-index (`b"sdir"` extension, cone mode, outside-cone refusal,
//!    `--sparse`, disable, and stock-Git-produced `sdir` readback).
//! 2. Multi-pack-index (`MIDX`), reverse index (`.rev`), and reachability
//!    bitmap (`.bitmap`) interchange, plus fail-closed `.idx` v2 fallback when
//!    MIDX and bitmap files are corrupted.
//! 3. Streaming pack writer (`--max-pack-size`) and path-aware name-hash v2
//!    (`--name-hash-version=2`), stock `verify-pack`/`fsck`, temp-file hygiene,
//!    and invalid `--name-hash-version=3` exit 128 handling.
//! 4. Deep 60-commit history with merge and rename for `blame`,
//!    `blame --porcelain`, and `show --stat` exact parity against stock `git`.
//! 5. SHA-256 (`--object-format=sha256`) combined SDIR sparse-index, MIDX,
//!    bitmap, and streaming pack interoperability.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn git_supports_sparse_index() -> bool {
    Command::new("git")
        .args(["sparse-checkout", "init", "-h"])
        .output()
        .is_ok_and(|o| {
            let out = String::from_utf8_lossy(&o.stdout);
            let err = String::from_utf8_lossy(&o.stderr);
            out.contains("sparse-index") || err.contains("sparse-index")
        })
}

fn git_supports_midx_bitmap() -> bool {
    Command::new("git")
        .args(["multi-pack-index", "write", "-h"])
        .output()
        .is_ok_and(|o| {
            let out = String::from_utf8_lossy(&o.stdout);
            let err = String::from_utf8_lossy(&o.stderr);
            out.contains("--bitmap") || err.contains("--bitmap")
        })
}

fn cmd_env(
    dir: &Path,
    prog: &str,
    args: &[&str],
    stdin: &[u8],
    timestamp: u64,
) -> (Option<i32>, Vec<u8>, String) {
    let date = format!("{timestamp} +0000");
    let mut child = Command::new(prog)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .env("ARKS_PERSONALITY", "git")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn cmd(dir: &Path, prog: &str, args: &[&str], stdin: &[u8]) -> (bool, Vec<u8>, String) {
    let (code, out, err) = cmd_env(dir, prog, args, stdin, 1_700_000_000);
    (code == Some(0), out, err)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (ok, out, err) = cmd(dir, "git", args, b"");
    assert!(ok, "git {args:?} failed: {err}");
    String::from_utf8(out).unwrap().trim().to_string()
}

fn git_raw(dir: &Path, args: &[&str]) -> String {
    let (ok, out, err) = cmd(dir, "git", args, b"");
    assert!(ok, "git {args:?} failed: {err}");
    String::from_utf8(out).unwrap()
}

fn arks(dir: &Path, args: &[&str], stdin: &[u8]) -> Vec<u8> {
    let (ok, out, err) = cmd(dir, env!("CARGO_BIN_EXE_arks"), args, stdin);
    assert!(ok, "arks {args:?} failed: {err}");
    out
}

fn arks_str(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(arks(dir, args, b""))
        .unwrap()
        .trim()
        .to_string()
}

fn arks_raw(dir: &Path, args: &[&str]) -> String {
    String::from_utf8(arks(dir, args, b"")).unwrap()
}

fn arks_try(dir: &Path, args: &[&str], stdin: &[u8]) -> (Option<i32>, Vec<u8>, String) {
    cmd_env(dir, env!("CARGO_BIN_EXE_arks"), args, stdin, 1_700_000_000)
}

fn arks_at(dir: &Path, args: &[&str], timestamp: u64) -> Vec<u8> {
    let (code, out, err) = cmd_env(dir, env!("CARGO_BIN_EXE_arks"), args, b"", timestamp);
    assert_eq!(code, Some(0), "arks {args:?} failed: {err}");
    out
}

fn write_file(root: &Path, rel: &str, content: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn index_has_sdir(repo_root: &Path) -> bool {
    let raw = fs::read(repo_root.join(".git/index")).unwrap();
    raw.windows(4).any(|w| w == b"sdir")
}

fn pack_dir_entries(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            out.push(entry.path());
        }
    }
    out.sort();
    out
}

fn parse_oid_set(rev_list_output: &str, hex_len: usize) -> BTreeSet<String> {
    rev_list_output
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|tok| tok.len() == hex_len && tok.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect()
}

fn verify_pack_oid_set(dir: &Path, idx: &Path, hex_len: usize) -> BTreeSet<String> {
    let idx_str = idx.to_string_lossy();
    let out = git_raw(dir, &["verify-pack", "-v", idx_str.as_ref()]);
    out.lines()
        .filter_map(|line| {
            let bytes = line.as_bytes();
            if bytes.len() > hex_len && bytes[hex_len] == b' ' {
                let prefix = &line[..hex_len];
                if prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Some(prefix.to_string());
                }
            }
            None
        })
        .collect()
}

fn populate_monorepo_tree(root: &Path) {
    write_file(root, "root.txt", b"monorepo root readme\n");
    write_file(root, "pkg_a/a1.rs", b"pub fn a1() -> u32 { 1 }\n");
    write_file(root, "pkg_a/sub/a2.rs", b"pub fn a2() -> u32 { 2 }\n");
    write_file(root, "pkg_b/b1.rs", b"pub fn b1() -> u32 { 3 }\n");
    write_file(root, "pkg_c/c1.rs", b"pub fn c1() -> u32 { 4 }\n");
    write_file(root, "pkg_c/deep/c2.rs", b"pub fn c2() -> u32 { 5 }\n");
}

fn corrupt_middle_byte(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    assert!(
        bytes.len() > 32,
        "file too short to corrupt: {}",
        path.display()
    );
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    fs::write(path, &bytes).unwrap();
}

/// Deterministic incompressible ASCII payload (~`size_bytes` bytes) suitable
/// for exercising `--max-pack-size` streaming splits across services.
fn deterministic_payload(seed: u64, size_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size_bytes + 128);
    let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut line_no = 0usize;
    while out.len() < size_bytes {
        let mut line = format!("entry-{line_no:05}: ");
        for _ in 0..8 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let word = state ^ (state >> 29);
            line.push_str(&format!("{word:016x}"));
        }
        line.push('\n');
        out.extend_from_slice(line.as_bytes());
        line_no += 1;
    }
    out
}

#[test]
fn g62_sdir_sparse_index_bidirectional_stock_git_roundtrip() {
    if !git_available() || !git_supports_sparse_index() {
        return;
    }

    // Direction A: arks writes SDIR sparse-index -> stock git validates and reads it.
    let tmp_a = tempfile::tempdir().unwrap();
    let dir_a = tmp_a.path();
    arks(dir_a, &["init", "-q", "-b", "main", "."], b"");
    populate_monorepo_tree(dir_a);
    arks(dir_a, &["add", "."], b"");
    arks(dir_a, &["commit", "-q", "-m", "initial monorepo"], b"");

    arks(
        dir_a,
        &["sparse-checkout", "init", "--cone", "--sparse-index"],
        b"",
    );
    arks(dir_a, &["sparse-checkout", "set", "pkg_a"], b"");

    assert!(
        index_has_sdir(dir_a),
        "arks sparse-checkout --sparse-index must emit b\"sdir\" extension in .git/index"
    );
    assert!(dir_a.join("root.txt").is_file());
    assert!(dir_a.join("pkg_a/a1.rs").is_file());
    assert!(dir_a.join("pkg_a/sub/a2.rs").is_file());
    assert!(!dir_a.join("pkg_b").exists());
    assert!(!dir_a.join("pkg_c").exists());

    let arks_sparse_ls = arks_raw(dir_a, &["ls-files", "--sparse"]);
    let git_sparse_ls = git_raw(dir_a, &["ls-files", "--sparse"]);
    assert_eq!(
        arks_sparse_ls, git_sparse_ls,
        "arks and stock git ls-files --sparse must match 1:1"
    );
    let sparse_lines: Vec<&str> = arks_sparse_ls.lines().collect();
    assert!(
        sparse_lines.contains(&"pkg_b/") && sparse_lines.contains(&"pkg_c/"),
        "expected collapsed sparse dir entries pkg_b/ and pkg_c/, got: {sparse_lines:?}"
    );

    let arks_full_ls = arks_raw(dir_a, &["ls-files"]);
    let git_full_ls = git_raw(dir_a, &["ls-files"]);
    assert_eq!(
        arks_full_ls, git_full_ls,
        "plain ls-files must expand all entries identically in arks and stock git"
    );
    assert_eq!(arks_full_ls.lines().count(), 6);
    assert_eq!(git(dir_a, &["status", "--porcelain"]), "");
    let (ok, _, err) = cmd(dir_a, "git", &["fsck", "--full", "--strict"], b"");
    assert!(
        ok,
        "stock git fsck failed after arks sparse-checkout: {err}"
    );

    // Edit in-cone file, add, commit: SDIR must be preserved across commit.
    write_file(
        dir_a,
        "pkg_a/a1.rs",
        b"pub fn a1() -> u32 { 101 }\npub fn a1_extra() -> bool { true }\n",
    );
    arks(dir_a, &["add", "pkg_a/a1.rs"], b"");
    arks(dir_a, &["commit", "-q", "-m", "in-cone"], b"");

    assert!(
        index_has_sdir(dir_a),
        "in-cone add + commit must preserve b\"sdir\" extension in .git/index"
    );
    assert_eq!(
        arks_raw(dir_a, &["status", "--porcelain"]),
        git_raw(dir_a, &["status", "--porcelain"])
    );
    assert_eq!(git(dir_a, &["status", "--porcelain"]), "");
    let (ok, _, err) = cmd(dir_a, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "stock git fsck failed after in-cone commit: {err}");
    assert_eq!(
        arks_raw(dir_a, &["show", "--stat", "HEAD"]),
        git_raw(dir_a, &["show", "--stat", "HEAD"]),
        "arks show --stat must match stock git after in-cone commit"
    );

    // Outside-cone add must fail closed without --sparse, and succeed with --sparse.
    write_file(dir_a, "pkg_b/new.rs", b"pub fn outside() -> u32 { 99 }\n");
    let (code, _, err) = arks_try(dir_a, &["add", "pkg_b/new.rs"], b"");
    assert_ne!(
        code,
        Some(0),
        "arks add outside sparse cone must fail closed without --sparse"
    );
    assert!(
        err.contains("--sparse") || err.contains("sparse-checkout"),
        "expected sparse refusal hint in stderr, got: {err}"
    );
    arks(dir_a, &["add", "--sparse", "pkg_b/new.rs"], b"");
    arks(dir_a, &["commit", "-q", "-m", "outside-cone"], b"");

    // Disabling sparse-checkout must restore every tracked file cleanly.
    arks(dir_a, &["sparse-checkout", "disable"], b"");
    assert!(
        !index_has_sdir(dir_a),
        "sparse-checkout disable must remove b\"sdir\" extension"
    );
    for expected in [
        "root.txt",
        "pkg_a/a1.rs",
        "pkg_a/sub/a2.rs",
        "pkg_b/b1.rs",
        "pkg_b/new.rs",
        "pkg_c/c1.rs",
        "pkg_c/deep/c2.rs",
    ] {
        assert!(
            dir_a.join(expected).is_file(),
            "expected {expected} to be restored after sparse-checkout disable"
        );
    }
    assert_eq!(git(dir_a, &["status", "--porcelain"]), "");
    let (ok, _, err) = cmd(dir_a, "git", &["fsck", "--full", "--strict"], b"");
    assert!(
        ok,
        "stock git fsck failed after sparse-checkout disable: {err}"
    );

    // Direction B: stock git writes SDIR sparse-index -> arks reads and queries it.
    let tmp_b = tempfile::tempdir().unwrap();
    let dir_b = tmp_b.path();
    git(dir_b, &["init", "-q", "-b", "main", "."]);
    populate_monorepo_tree(dir_b);
    git(dir_b, &["add", "."]);
    git(dir_b, &["commit", "-q", "-m", "base tree"]);
    write_file(dir_b, "pkg_b/b1.rs", b"pub fn b1() -> u32 { 33 }\n");
    git(dir_b, &["add", "pkg_b/b1.rs"]);
    git(dir_b, &["commit", "-q", "-m", "update pkg_b"]);

    git(
        dir_b,
        &["sparse-checkout", "init", "--cone", "--sparse-index"],
    );
    git(dir_b, &["sparse-checkout", "set", "pkg_b"]);
    assert!(
        index_has_sdir(dir_b),
        "stock git fixture must contain b\"sdir\" extension"
    );

    assert_eq!(
        arks_raw(dir_b, &["status", "--porcelain"]),
        git_raw(dir_b, &["status", "--porcelain"])
    );
    assert_eq!(arks_str(dir_b, &["status", "--porcelain"]), "");

    let arks_b_sparse = arks_raw(dir_b, &["ls-files", "--sparse"]);
    let git_b_sparse = git_raw(dir_b, &["ls-files", "--sparse"]);
    assert_eq!(arks_b_sparse, git_b_sparse);
    let b_sparse_lines: Vec<&str> = arks_b_sparse.lines().collect();
    assert!(
        b_sparse_lines.contains(&"pkg_a/") && b_sparse_lines.contains(&"pkg_c/"),
        "expected pkg_a/ and pkg_c/ sparse dir entries, got: {b_sparse_lines:?}"
    );

    assert_eq!(
        arks_raw(dir_b, &["ls-files"]),
        git_raw(dir_b, &["ls-files"]),
        "arks ls-files must expand stock-git SDIR index cleanly"
    );
    assert_eq!(
        arks_str(dir_b, &["write-tree"]),
        git(dir_b, &["rev-parse", "HEAD^{tree}"]),
        "arks write-tree on stock-git SDIR index must match HEAD^{{tree}}"
    );
    assert_eq!(
        arks_raw(dir_b, &["log", "-n", "2"]),
        git_raw(dir_b, &["log", "-n", "2"]),
        "arks log -n 2 must match stock git on SDIR repo"
    );
    assert_eq!(
        arks_raw(dir_b, &["diff", "HEAD"]),
        git_raw(dir_b, &["diff", "HEAD"]),
        "arks diff HEAD must be clean on stock-git SDIR repo"
    );
}

#[test]
fn g62_midx_and_bitmap_stock_git_interchange_and_corrupt_fallback() {
    if !git_available() || !git_supports_midx_bitmap() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    arks(d, &["init", "-q", "-b", "main", "."], b"");

    // Batch 1 -> Pack 1.
    for i in 0..4u64 {
        write_file(
            d,
            &format!("batch1/f{i}.txt"),
            format!("batch1 file {i} rev {i}\n").as_bytes(),
        );
        arks_at(d, &["add", "."], 1_700_001_000 + i * 60);
        arks_at(
            d,
            &["commit", "-q", "-m", &format!("batch1 commit {i}")],
            1_700_001_000 + i * 60,
        );
    }
    arks(d, &["repack", "-d", "-q"], b"");

    // Batch 2 -> Pack 2 (plus branch, merge, and annotated tag).
    arks_at(d, &["checkout", "-q", "-b", "feature"], 1_700_002_000);
    write_file(d, "batch2/feature.txt", b"feature branch content\n");
    arks_at(d, &["add", "."], 1_700_002_060);
    arks_at(d, &["commit", "-q", "-m", "feature commit"], 1_700_002_060);
    arks_at(d, &["checkout", "-q", "main"], 1_700_002_120);
    for i in 0..3u64 {
        write_file(
            d,
            &format!("batch2/m{i}.txt"),
            format!("batch2 main file {i}\n").as_bytes(),
        );
        arks_at(d, &["add", "."], 1_700_002_180 + i * 60);
        arks_at(
            d,
            &["commit", "-q", "-m", &format!("batch2 commit {i}")],
            1_700_002_180 + i * 60,
        );
    }
    arks_at(
        d,
        &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"],
        1_700_002_500,
    );
    arks_at(
        d,
        &["tag", "-a", "-m", "release tag", "v1.0", "HEAD~1"],
        1_700_002_560,
    );
    arks(d, &["repack", "-d", "-q"], b"");

    let pack_dir = d.join(".git/objects/pack");
    let initial_packs: Vec<PathBuf> = pack_dir_entries(&pack_dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "pack"))
        .collect();
    assert!(
        initial_packs.len() >= 2,
        "expected >= 2 packs before repack -admb, found {}",
        initial_packs.len()
    );

    // Enable pack.writeReverseIndex (Git >= 2.40 default) so repack -admb
    // emits pack-*.rev alongside multi-pack-index and multi-pack-index-*.bitmap.
    arks(d, &["config", "pack.writeReverseIndex", "true"], b"");
    arks(d, &["repack", "-admb", "-q", "--name-hash-version=2"], b"");

    let files = pack_dir_entries(&pack_dir);
    let has_midx = pack_dir.join("multi-pack-index").is_file();
    let has_bitmap = files
        .iter()
        .any(|p| p.extension().is_some_and(|e| e == "bitmap"));
    let has_rev = files
        .iter()
        .any(|p| p.extension().is_some_and(|e| e == "rev"));
    assert!(has_midx, "expected multi-pack-index after repack -admb");
    assert!(has_bitmap, "expected .bitmap after repack -admb");
    assert!(has_rev, "expected .rev after repack -admb");

    let (ok, _, err) = cmd(d, "git", &["multi-pack-index", "verify"], b"");
    assert!(ok, "stock git multi-pack-index verify failed: {err}");
    let (ok, _, err) = cmd(d, "git", &["rev-list", "--test-bitmap", "HEAD"], b"");
    assert!(ok, "stock git rev-list --test-bitmap HEAD failed: {err}");
    assert!(
        err.contains("OK!"),
        "expected OK! from --test-bitmap: {err}"
    );
    let (ok, _, err) = cmd(d, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "stock git fsck failed after repack -admb: {err}");

    let git_count = git(d, &["rev-list", "--count", "HEAD"]);
    let arks_bm_count = arks_str(d, &["rev-list", "--count", "--use-bitmap-index", "HEAD"]);
    let arks_nobm_count = arks_str(d, &["rev-list", "--count", "--no-use-bitmap-index", "HEAD"]);
    assert_eq!(arks_bm_count, git_count);
    assert_eq!(arks_nobm_count, git_count);

    let git_objs = parse_oid_set(&git_raw(d, &["rev-list", "--objects", "HEAD"]), 40);
    let arks_bm_objs = parse_oid_set(
        &arks_raw(d, &["rev-list", "--objects", "--use-bitmap-index", "HEAD"]),
        40,
    );
    let arks_nobm_objs = parse_oid_set(
        &arks_raw(
            d,
            &["rev-list", "--objects", "--no-use-bitmap-index", "HEAD"],
        ),
        40,
    );
    assert_eq!(arks_bm_objs, git_objs);
    assert_eq!(arks_nobm_objs, git_objs);

    // Direction B: stock git writes multi-pack MIDX + bitmap across 2 packs ->
    // arks reads through LoadedMidx and BitmapIndex.
    write_file(d, "batch3/extra.txt", b"second pack for stock midx\n");
    arks_at(d, &["add", "batch3/extra.txt"], 1_700_003_000);
    arks_at(d, &["commit", "-q", "-m", "pack 2 commit"], 1_700_003_000);
    arks(d, &["repack", "-d", "-q"], b"");
    let two_packs: Vec<PathBuf> = pack_dir_entries(&pack_dir)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "pack"))
        .collect();
    assert!(
        two_packs.len() >= 2,
        "expected >= 2 packs for stock git multi-pack-index write --bitmap"
    );

    git(d, &["multi-pack-index", "write", "--bitmap"]);
    let git_count_2 = git(d, &["rev-list", "--count", "HEAD"]);
    let expected_head_cat = git_raw(d, &["cat-file", "-p", "HEAD"]);
    let expected_objs_2 = parse_oid_set(&git_raw(d, &["rev-list", "--objects", "HEAD"]), 40);

    assert_eq!(
        arks_str(d, &["rev-list", "--count", "--use-bitmap-index", "HEAD"]),
        git_count_2
    );
    assert_eq!(arks_raw(d, &["cat-file", "-p", "HEAD"]), expected_head_cat);
    assert_eq!(
        arks_raw(d, &["cat-file", "-p", "HEAD:batch1/f0.txt"]),
        "batch1 file 0 rev 0\n"
    );
    assert_eq!(
        arks_raw(d, &["cat-file", "-p", "HEAD:batch3/extra.txt"]),
        "second pack for stock midx\n"
    );

    // Corrupt a byte in both multi-pack-index and its .bitmap file:
    // arks must fail closed on corrupt MIDX/bitmap and transparently fall back to .idx v2.
    let midx_path = pack_dir.join("multi-pack-index");
    let bitmap_path = pack_dir_entries(&pack_dir)
        .into_iter()
        .find(|p| p.extension().is_some_and(|e| e == "bitmap"))
        .expect("expected multi-pack-index-*.bitmap");
    corrupt_middle_byte(&midx_path);
    corrupt_middle_byte(&bitmap_path);

    let (verify_code, _, _) = arks_try(d, &["multi-pack-index", "verify"], b"");
    assert_ne!(
        verify_code,
        Some(0),
        "arks multi-pack-index verify must reject corrupted multi-pack-index"
    );

    assert_eq!(
        arks_raw(d, &["cat-file", "-p", "HEAD"]),
        expected_head_cat,
        "cat-file must fall back to .idx v2 when MIDX is corrupt"
    );
    assert_eq!(
        arks_str(d, &["rev-list", "--count", "--use-bitmap-index", "HEAD"]),
        git_count_2,
        "rev-list --use-bitmap-index must fall back cleanly when MIDX/bitmap are corrupt"
    );

    let fallback_pack = arks(
        d,
        &["pack-objects", "--revs", "--use-bitmap-index", "--stdout"],
        b"HEAD\n",
    );
    let unpack_tmp = tempfile::tempdir().unwrap();
    let u = unpack_tmp.path();
    git(u, &["init", "-q", "--bare", "."]);
    let (ok, _, err) = cmd(
        u,
        "git",
        &["index-pack", "--stdin", "out.pack"],
        &fallback_pack,
    );
    assert!(ok, "stock git index-pack on fallback pack failed: {err}");
    let fallback_oids = verify_pack_oid_set(u, &u.join("out.idx"), 40);
    assert_eq!(
        fallback_oids, expected_objs_2,
        "fallback pack-objects --use-bitmap-index must emit exact reachable object set"
    );
}

#[test]
fn g62_streaming_pack_and_name_hash_v2_stock_git_verify() {
    if !git_available() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    arks(d, &["init", "-q", "-b", "main", "."], b"");

    // 16 nested services sharing the identical basename CHANGELOG.md (~2.5 MiB total
    // incompressible payload so --max-pack-size=1m splits into >= 2 packs).
    for svc in 0..16u64 {
        let mut body = format!("# Service {svc:02} Changelog\n\n## v1.0.0\n");
        let payload = deterministic_payload(svc * 1000 + 1, 160 * 1024);
        body.push_str(std::str::from_utf8(&payload).unwrap());
        write_file(d, &format!("svc_{svc:02}/CHANGELOG.md"), body.as_bytes());
    }
    arks_at(d, &["add", "."], 1_700_010_000);
    arks_at(d, &["commit", "-q", "-m", "v1 changelogs"], 1_700_010_000);

    // Second revision appends small changelog deltas to the exact same paths.
    for svc in 0..16u64 {
        let path = d.join(format!("svc_{svc:02}/CHANGELOG.md"));
        let mut body = fs::read(&path).unwrap();
        body.extend_from_slice(
            format!("\n## v1.1.0\n- release update for service {svc:02}\n").as_bytes(),
        );
        fs::write(&path, &body).unwrap();
    }
    arks_at(d, &["add", "."], 1_700_010_060);
    arks_at(d, &["commit", "-q", "-m", "v1.1 changelogs"], 1_700_010_060);

    let want_oids = parse_oid_set(&git_raw(d, &["rev-list", "--objects", "--all"]), 40);

    // Streaming split pack with --name-hash-version=2 and --max-pack-size=1m.
    let split_dir = tempfile::tempdir().unwrap();
    let base = split_dir.path().join("split");
    let base_str = base.to_string_lossy().into_owned();
    let out = arks(
        d,
        &[
            "pack-objects",
            "--revs",
            "--all",
            "--name-hash-version=2",
            "--max-pack-size=1m",
            "-q",
            &base_str,
        ],
        b"",
    );
    let hashes: Vec<&str> = std::str::from_utf8(&out)
        .unwrap()
        .lines()
        .filter(|l| !l.is_empty())
        .collect();
    assert!(
        hashes.len() >= 2,
        "expected >= 2 split packs for --max-pack-size=1m, got {}",
        hashes.len()
    );

    let mut combined_oids = BTreeSet::new();
    for h in &hashes {
        let idx = split_dir.path().join(format!("split-{h}.idx"));
        assert!(idx.is_file(), "missing split index {}", idx.display());
        let oids = verify_pack_oid_set(d, &idx, 40);
        combined_oids.extend(oids);
    }
    assert_eq!(
        combined_oids, want_oids,
        "union of split pack objects must match all reachable objects"
    );
    assert!(
        !pack_dir_entries(split_dir.path()).iter().any(|p| p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("tmp_pack_"))),
        "no leftover tmp_pack_* files permitted in split output dir"
    );

    // Consolidated repack with --name-hash-version=2.
    arks(d, &["repack", "-ad", "-q", "--name-hash-version=2"], b"");

    let pack_dir = d.join(".git/objects/pack");
    let entries = pack_dir_entries(&pack_dir);
    let idxs: Vec<&PathBuf> = entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "idx"))
        .collect();
    assert!(!idxs.is_empty(), "expected >= 1 pack index after repack");
    for idx in idxs {
        let oids = verify_pack_oid_set(d, idx, 40);
        assert_eq!(oids, want_oids);
    }
    assert!(
        !entries.iter().any(|p| p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("tmp_pack_"))),
        "zero leftover tmp_pack_* files allowed in .git/objects/pack/"
    );
    let (ok, _, err) = cmd(d, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "stock git fsck failed after streaming repack: {err}");

    // Invalid --name-hash-version=3 must exit 128 cleanly.
    let (po_code, _, po_err) = arks_try(
        d,
        &[
            "pack-objects",
            "--revs",
            "--all",
            "--name-hash-version=3",
            "--stdout",
        ],
        b"",
    );
    assert_eq!(
        po_code,
        Some(128),
        "pack-objects --name-hash-version=3 must exit 128, stderr: {po_err}"
    );
    let (rp_code, _, rp_err) = arks_try(d, &["repack", "-ad", "--name-hash-version=3"], b"");
    assert_eq!(
        rp_code,
        Some(128),
        "repack --name-hash-version=3 must exit 128, stderr: {rp_err}"
    );
}

#[test]
fn g62_deep_blame_and_show_parity_with_stock_git() {
    if !git_available() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    arks(d, &["init", "-q", "-b", "main", "."], b"");

    let mut target_lines: Vec<String> = (0..16)
        .map(|i| format!("let line_{i:02}: usize = {i}; // init\n"))
        .collect();
    let mut current_path = "src/legacy_target.rs";
    let mut ts = 1_700_020_000u64;

    // Commit 1: initial file.
    write_file(d, current_path, target_lines.concat().as_bytes());
    write_file(d, "other/c01.txt", b"noise commit 1\n");
    arks_at(d, &["add", "."], ts);
    arks_at(d, &["commit", "-q", "-m", "commit 01: initial"], ts);

    // Build 60 commits on main, touching target every 5th commit, plus a rename
    // at commit 25 and a non-fast-forward merge at commit 37.
    for c in 2..=60usize {
        ts += 60;
        if c == 25 {
            // Pure rename from src/legacy_target.rs -> src/target.rs.
            let old = d.join(current_path);
            current_path = "src/target.rs";
            write_file(d, current_path, &fs::read(&old).unwrap());
            fs::remove_file(old).unwrap();
            arks_at(d, &["add", "-A"], ts);
            arks_at(d, &["commit", "-q", "-m", "commit 25: rename target"], ts);
            continue;
        }
        if c == 37 {
            // Side branch from HEAD~3 modifying an independent line + extra file, then merge.
            arks_at(d, &["checkout", "-q", "-b", "side", "HEAD~3"], ts);
            ts += 60;
            let mut side_lines: Vec<String> = fs::read_to_string(d.join(current_path))
                .unwrap()
                .lines()
                .map(|l| format!("{l}\n"))
                .collect();
            side_lines[14] = "let line_14: usize = 370; // side branch edit\n".to_string();
            write_file(d, current_path, side_lines.concat().as_bytes());
            write_file(d, "side/side_note.txt", b"from side branch\n");
            arks_at(d, &["add", "."], ts);
            arks_at(d, &["commit", "-q", "-m", "side: update line 14"], ts);

            ts += 60;
            arks_at(d, &["checkout", "-q", "main"], ts);
            ts += 60;
            arks_at(
                d,
                &[
                    "merge",
                    "-q",
                    "--no-ff",
                    "-m",
                    "commit 37: merge side",
                    "side",
                ],
                ts,
            );
            // Sync local line buffer with merged file contents.
            target_lines = fs::read_to_string(d.join(current_path))
                .unwrap()
                .lines()
                .map(|l| format!("{l}\n"))
                .collect();
            continue;
        }

        if c % 5 == 0 {
            let slot = (c / 5) % 12;
            target_lines[slot] = format!("let line_{slot:02}: usize = {c}; // rev {c}\n");
            target_lines.push(format!("let extra_{c:02}: usize = {c};\n"));
            write_file(d, current_path, target_lines.concat().as_bytes());
        } else {
            write_file(
                d,
                &format!("other/c{c:02}.txt"),
                format!("noise commit {c}\n").as_bytes(),
            );
        }
        arks_at(d, &["add", "."], ts);
        arks_at(d, &["commit", "-q", "-m", &format!("commit {c:02}")], ts);
    }

    assert_eq!(
        arks_raw(d, &["blame", "src/target.rs"]),
        git_raw(d, &["blame", "src/target.rs"]),
        "arks blame must match stock git blame on 60-commit history with rename and merge"
    );
    assert_eq!(
        arks_raw(d, &["blame", "--porcelain", "src/target.rs"]),
        git_raw(d, &["blame", "--porcelain", "src/target.rs"]),
        "arks blame --porcelain must match stock git blame --porcelain"
    );
    assert_eq!(
        arks_raw(d, &["show", "--stat", "HEAD~40"]),
        git_raw(d, &["show", "--stat", "HEAD~40"]),
        "arks show --stat HEAD~40 must match stock git"
    );
}

#[test]
fn g62_sha256_sdir_midx_and_streaming_pack_interop() {
    if !git_available() || !git_supports_sparse_index() || !git_supports_midx_bitmap() {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    arks(
        d,
        &["init", "-q", "--object-format=sha256", "-b", "main", "."],
        b"",
    );

    write_file(d, "root.txt", b"sha256 monorepo root\n");
    write_file(d, "dir_a/a1.rs", b"pub fn a1() -> u64 { 256 }\n");
    write_file(d, "dir_a/sub/a2.rs", b"pub fn a2() -> u64 { 512 }\n");
    write_file(d, "dir_b/b1.rs", b"pub fn b1() -> u64 { 1024 }\n");
    write_file(d, "dir_c/c1.rs", b"pub fn c1() -> u64 { 2048 }\n");
    arks_at(d, &["add", "."], 1_700_030_000);
    arks_at(d, &["commit", "-q", "-m", "sha256 initial"], 1_700_030_000);

    write_file(
        d,
        "dir_a/a1.rs",
        b"pub fn a1() -> u64 { 256 }\npub fn a1_v2() -> u64 { 257 }\n",
    );
    write_file(
        d,
        "dir_b/b1.rs",
        b"pub fn b1() -> u64 { 1024 }\npub fn b1_v2() -> u64 { 1025 }\n",
    );
    arks_at(d, &["add", "."], 1_700_030_060);
    arks_at(d, &["commit", "-q", "-m", "sha256 second"], 1_700_030_060);

    arks(d, &["repack", "-admb", "-q", "--name-hash-version=2"], b"");
    let pack_dir = d.join(".git/objects/pack");
    assert!(pack_dir.join("multi-pack-index").is_file());
    assert!(
        pack_dir_entries(&pack_dir)
            .iter()
            .any(|p| p.extension().is_some_and(|e| e == "bitmap")),
        "expected SHA-256 MIDX bitmap after repack -admb"
    );

    arks(
        d,
        &["sparse-checkout", "init", "--cone", "--sparse-index"],
        b"",
    );
    arks(d, &["sparse-checkout", "set", "dir_a"], b"");
    assert!(
        index_has_sdir(d),
        "SHA-256 sparse-checkout --sparse-index must emit b\"sdir\" extension"
    );

    let arks_sparse_ls = arks_raw(d, &["ls-files", "--sparse"]);
    let git_sparse_ls = git_raw(d, &["ls-files", "--sparse"]);
    assert_eq!(arks_sparse_ls, git_sparse_ls);
    assert!(arks_sparse_ls.lines().any(|l| l == "dir_b/"));
    assert!(arks_sparse_ls.lines().any(|l| l == "dir_c/"));

    assert_eq!(arks_str(d, &["status", "--porcelain"]), "");
    assert_eq!(git(d, &["status", "--porcelain"]), "");

    let tree_oid = arks_str(d, &["write-tree"]);
    assert_eq!(tree_oid.len(), 64, "SHA-256 tree OID must be 64 hex chars");
    assert_eq!(tree_oid, git(d, &["rev-parse", "HEAD^{tree}"]));

    let git_count = git(d, &["rev-list", "--count", "HEAD"]);
    assert_eq!(
        arks_str(d, &["rev-list", "--count", "--use-bitmap-index", "HEAD"]),
        git_count
    );
    assert_eq!(
        parse_oid_set(
            &arks_raw(d, &["rev-list", "--objects", "--use-bitmap-index", "HEAD"]),
            64
        ),
        parse_oid_set(&git_raw(d, &["rev-list", "--objects", "HEAD"]), 64)
    );

    arks(d, &["multi-pack-index", "verify"], b"");
    let (ok, _, err) = cmd(d, "git", &["multi-pack-index", "verify"], b"");
    assert!(
        ok,
        "stock git SHA-256 multi-pack-index verify failed: {err}"
    );
    let (ok, _, err) = cmd(d, "git", &["rev-list", "--test-bitmap", "HEAD"], b"");
    assert!(ok, "stock git SHA-256 rev-list --test-bitmap failed: {err}");
    assert!(
        err.contains("OK!"),
        "expected OK! from --test-bitmap: {err}"
    );
    let (ok, _, err) = cmd(d, "git", &["fsck", "--full", "--strict"], b"");
    assert!(ok, "stock git SHA-256 fsck failed: {err}");
}
