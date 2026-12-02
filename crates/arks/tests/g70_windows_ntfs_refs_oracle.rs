//! Gate `G70` Cross-OS Native Stock-Git Oracle Suite — Windows NTFS/ReFS.
//!
//! Covers:
//! - Portable cross-OS contracts (Linux, macOS, Windows):
//!   * `core.autocrlf=true`, `input`, and `false` CRLF<->LF normalization parity between `arks`
//!     and stock `git` (`add`, `commit`, `status --porcelain`, `diff`, `cat-file`,
//!     `git fsck --full --strict`).
//!   * Reserved Windows device names (`CON`, `NUL`, `AUX`, `PRN`, `COM1`, `LPT1`) and traversal
//!     path safety in CLI, tree, index, and `ReadDirectoryChangesW` validators with zero panics.
//!   * Copy-on-Write (`arks_vfs::cow::clone_file_cow` / `clone_dir_cow`) ReFS/fallback fidelity
//!     and independent mutation safety, USN journal probe honesty, and `arks_vfs::fsmonitor`
//!     query/flush protocol round-trip.
//! - Native Windows NTFS/ReFS oracle (`#[cfg(target_os = "windows")]` on `windows-2025` CI):
//!   * Bidirectional NTFS `core.autocrlf=true` 1:1 stock `git` parity + `git fsck --full --strict`.
//!   * Deep nested long paths (`> 200` chars).
//!   * NTFS directory junction (`mklink /J`), deterministic `core.symlinks=false` mode, and
//!     opportunistic native symlink handling (degrading cleanly when Developer Mode is absent).
//!   * Native `ReadDirectoryChangesW` watcher (`DirtyDirWatcher` + `WindowsRdcwWatcher`),
//!     NTFS/ReFS `clone_file_cow`, and Windows named-pipe `arks fsmonitor--daemon` IPC lifecycle.

#![forbid(unsafe_code)]

use arks_index::{Index, IndexEntry, IndexError};
use arks_object::{Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_vfs::cow::{clone_dir_cow, clone_file_cow};
use arks_vfs::fsmonitor::{
    FSMONITOR_TOKEN_PREFIX, FsMonitorRequest, FsMonitorResponse, FsMonitorState, PKT_FLUSH,
    decode_pkt_lines, decode_request, decode_response, encode_pkt_line, encode_request,
    encode_response,
};
use arks_vfs::watcher_windows::{
    FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FileNotifyAction, WindowsRdcwState,
    encode_file_notify_information, parse_file_notify_information, probe_usn_journal_capability,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn has_stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success())
}

fn empty_global_config(root: &Path) -> PathBuf {
    let cfg = root.join(".g70_win_empty_gitconfig");
    if !cfg.exists() {
        fs::write(&cfg, b"").expect("create isolated global gitconfig");
    }
    cfg
}

fn run_tool(
    bin: &str,
    cwd: &Path,
    global_cfg: &Path,
    personality: Option<&str>,
    args: &[&str],
) -> Output {
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd)
        .args(args)
        .stdin(Stdio::null())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "G70 Oracle")
        .env("GIT_AUTHOR_EMAIL", "g70-oracle@localhost")
        .env("GIT_COMMITTER_NAME", "G70 Oracle")
        .env("GIT_COMMITTER_EMAIL", "g70-oracle@localhost")
        .env("GIT_AUTHOR_DATE", "1735689600 +0000")
        .env("GIT_COMMITTER_DATE", "1735689600 +0000");
    if let Some(mode) = personality {
        cmd.env("ARKS_PERSONALITY", mode);
    }
    cmd.output().expect("spawn vcs command")
}

fn run_arks(cwd: &Path, cfg: &Path, args: &[&str]) -> Output {
    run_tool(arks_bin(), cwd, cfg, Some("arks"), args)
}

fn run_git(cwd: &Path, cfg: &Path, args: &[&str]) -> Output {
    run_tool("git", cwd, cfg, None, args)
}

fn assert_ok_bytes(out: Output, label: &str) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{label} failed (code {:?})\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn arks_bytes(cwd: &Path, cfg: &Path, args: &[&str]) -> Vec<u8> {
    assert_ok_bytes(run_arks(cwd, cfg, args), &format!("arks {args:?}"))
}

fn git_bytes(cwd: &Path, cfg: &Path, args: &[&str]) -> Vec<u8> {
    assert_ok_bytes(run_git(cwd, cfg, args), &format!("git {args:?}"))
}

fn arks_ok(cwd: &Path, cfg: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&arks_bytes(cwd, cfg, args)).into_owned()
}

fn git_ok(cwd: &Path, cfg: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&git_bytes(cwd, cfg, args)).into_owned()
}

fn init_repo_autocrlf(parent: &Path, name: &str, cfg: &Path, mode: &str) -> PathBuf {
    let repo = parent.join(name);
    fs::create_dir_all(&repo).unwrap();
    arks_ok(&repo, cfg, &["init", "-q", "-b", "main"]);
    arks_ok(&repo, cfg, &["config", "core.autocrlf", mode]);
    repo
}

fn assert_git_fsck_strict(repo: &Path, cfg: &Path) {
    let _ = git_ok(repo, cfg, &["fsck", "--full", "--strict"]);
}

fn deterministic_payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i.wrapping_mul(29) ^ (i >> 4)) as u8))
        .collect()
}

fn synthetic_index_entry(path: &str, oid: Oid) -> IndexEntry {
    IndexEntry {
        ctime_sec: 0,
        ctime_nsec: 0,
        mtime_sec: 0,
        mtime_nsec: 0,
        dev: 0,
        ino: 0,
        mode: 0o100644,
        uid: 0,
        gid: 0,
        size: 0,
        oid,
        flags: path.len().min(0x0fff) as u16,
        flags_extended: None,
        path: path.to_string(),
    }
}

#[cfg(target_os = "windows")]
fn run_arks_stdin(cwd: &Path, cfg: &Path, args: &[&str], stdin_bytes: &[u8]) -> Output {
    use std::io::Write;
    let mut child = Command::new(arks_bin())
        .current_dir(cwd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cfg)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "G70 Oracle")
        .env("GIT_AUTHOR_EMAIL", "g70-oracle@localhost")
        .env("GIT_COMMITTER_NAME", "G70 Oracle")
        .env("GIT_COMMITTER_EMAIL", "g70-oracle@localhost")
        .spawn()
        .expect("spawn arks with stdin");
    if let Some(mut handle) = child.stdin.take() {
        handle.write_all(stdin_bytes).expect("write stdin bytes");
    }
    child.wait_with_output().expect("wait arks stdin command")
}

#[cfg(target_os = "windows")]
struct FsMonitorGuard<'a> {
    repo: &'a Path,
    cfg: &'a Path,
}

#[cfg(target_os = "windows")]
impl Drop for FsMonitorGuard<'_> {
    fn drop(&mut self) {
        let _ = run_arks(self.repo, self.cfg, &["fsmonitor--daemon", "stop"]);
    }
}

#[test]
fn windows_crlf_autocrlf_and_reserved_name_safety_contract() {
    let tmp = TempDir::new().unwrap();
    let cfg = empty_global_config(tmp.path());

    // 1. `core.autocrlf = true`: CRLF -> LF on checkin, LF -> CRLF on checkout; binary untouched.
    let repo_true = init_repo_autocrlf(tmp.path(), "autocrlf-true", &cfg, "true");
    let bin_bytes: &[u8] = b"\x00\x01\r\n\x02\x00";
    fs::write(repo_true.join("notes.txt"), b"alpha\r\nbeta\r\n").unwrap();
    fs::write(repo_true.join("blob.bin"), bin_bytes).unwrap();
    arks_ok(&repo_true, &cfg, &["add", "notes.txt", "blob.bin"]);
    arks_ok(&repo_true, &cfg, &["commit", "-m", "seed autocrlf true"]);
    let notes_blob = arks_bytes(&repo_true, &cfg, &["cat-file", "-p", "HEAD:notes.txt"]);
    assert_eq!(notes_blob, b"alpha\nbeta\n");
    assert_eq!(
        arks_bytes(&repo_true, &cfg, &["cat-file", "-p", "HEAD:blob.bin"]),
        bin_bytes
    );

    arks_ok(&repo_true, &cfg, &["reset", "--hard", "HEAD"]);
    assert_eq!(
        fs::read(repo_true.join("notes.txt")).unwrap(),
        b"alpha\r\nbeta\r\n"
    );
    assert_eq!(fs::read(repo_true.join("blob.bin")).unwrap(), bin_bytes);
    assert!(arks_ok(&repo_true, &cfg, &["status", "--porcelain"]).is_empty());

    fs::write(repo_true.join("notes.txt"), b"alpha\r\nbeta\r\ngamma\r\n").unwrap();
    arks_ok(&repo_true, &cfg, &["add", "notes.txt"]);
    let cached_diff = arks_ok(&repo_true, &cfg, &["diff", "--cached"]);
    if has_stock_git() {
        assert_eq!(cached_diff, git_ok(&repo_true, &cfg, &["diff", "--cached"]));
    }
    arks_ok(&repo_true, &cfg, &["commit", "-m", "append gamma"]);
    if has_stock_git() {
        assert!(git_ok(&repo_true, &cfg, &["status", "--porcelain"]).is_empty());
        assert_eq!(
            arks_ok(&repo_true, &cfg, &["diff", "HEAD~1", "HEAD"]),
            git_ok(&repo_true, &cfg, &["diff", "HEAD~1", "HEAD"])
        );
        assert_eq!(
            git_bytes(&repo_true, &cfg, &["cat-file", "-p", "HEAD:notes.txt"]),
            b"alpha\nbeta\ngamma\n"
        );
        assert_git_fsck_strict(&repo_true, &cfg);
    }

    // 2. `core.autocrlf = input`: CRLF -> LF on checkin, stays LF on checkout.
    let repo_input = init_repo_autocrlf(tmp.path(), "autocrlf-input", &cfg, "input");
    fs::write(repo_input.join("input_eol.txt"), b"line1\r\nline2\r\n").unwrap();
    arks_ok(&repo_input, &cfg, &["add", "input_eol.txt"]);
    arks_ok(&repo_input, &cfg, &["commit", "-m", "seed autocrlf input"]);
    assert_eq!(
        arks_bytes(&repo_input, &cfg, &["cat-file", "-p", "HEAD:input_eol.txt"]),
        b"line1\nline2\n"
    );
    arks_ok(&repo_input, &cfg, &["reset", "--hard", "HEAD"]);
    assert_eq!(
        fs::read(repo_input.join("input_eol.txt")).unwrap(),
        b"line1\nline2\n"
    );
    assert!(arks_ok(&repo_input, &cfg, &["status", "--porcelain"]).is_empty());
    if has_stock_git() {
        assert!(git_ok(&repo_input, &cfg, &["status", "--porcelain"]).is_empty());
        assert_git_fsck_strict(&repo_input, &cfg);
    }

    // 3. `core.autocrlf = false`: CRLF preserved verbatim in blobs and worktree diffs.
    let repo_false = init_repo_autocrlf(tmp.path(), "autocrlf-false", &cfg, "false");
    fs::write(repo_false.join("raw_crlf.txt"), b"keep\r\ncrlf\r\n").unwrap();
    arks_ok(&repo_false, &cfg, &["add", "raw_crlf.txt"]);
    arks_ok(&repo_false, &cfg, &["commit", "-m", "seed autocrlf false"]);
    assert_eq!(
        arks_bytes(&repo_false, &cfg, &["cat-file", "-p", "HEAD:raw_crlf.txt"]),
        b"keep\r\ncrlf\r\n"
    );
    fs::write(repo_false.join("raw_crlf.txt"), b"keep\r\ncrlf\r\nmore\r\n").unwrap();
    let arks_diff_wt = arks_ok(&repo_false, &cfg, &["diff"]);
    let arks_st_wt = arks_ok(&repo_false, &cfg, &["status", "--porcelain"]);
    if has_stock_git() {
        assert_eq!(arks_diff_wt, git_ok(&repo_false, &cfg, &["diff"]));
        assert_eq!(
            arks_st_wt,
            git_ok(&repo_false, &cfg, &["status", "--porcelain"])
        );
    }
    arks_ok(&repo_false, &cfg, &["add", "raw_crlf.txt"]);
    arks_ok(&repo_false, &cfg, &["commit", "-m", "update raw crlf"]);
    if has_stock_git() {
        assert_git_fsck_strict(&repo_false, &cfg);
    }

    // 4. Reserved Windows device names & traversal path safety without panicking.
    let before_files = arks_ok(&repo_false, &cfg, &["ls-files"]);
    assert!(
        !run_arks(&repo_false, &cfg, &["add", "../outside_escape.txt"])
            .status
            .success()
    );
    assert!(
        !run_arks(&repo_false, &cfg, &["add", ".git/config"])
            .status
            .success()
    );
    let ui_dotgit = run_arks(&repo_false, &cfg, &["update-index", "--add", ".git/config"]);
    assert!(!ui_dotgit.status.success());
    for reserved in [
        "CON", "NUL", "AUX", "PRN", "COM1", "LPT1", "con.txt", "nul.log",
    ] {
        let out = run_arks(&repo_false, &cfg, &["add", reserved]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("panicked at"),
            "arks panicked on {reserved}: {stderr}"
        );
    }
    assert_eq!(arks_ok(&repo_false, &cfg, &["ls-files"]), before_files);

    // Tree and index validators fail closed on forbidden/traversal/NUL entries and never panic.
    let oid = Oid::from_bytes(OidKind::Sha1, &[0x22u8; 20]).unwrap();
    for bad in ["", ".", "..", ".git", ".GIT", "sub/escape", "bad\0name"] {
        let entry = TreeEntry {
            mode: TreeMode::File,
            name: bad.to_string(),
            oid,
        };
        assert!(
            Tree::new(vec![entry]).is_err(),
            "reject unsafe name {bad:?}"
        );
    }
    let nul_idx = Index {
        version: 2,
        entries: vec![synthetic_index_entry("bad\0path", oid)],
        extensions: Vec::new(),
    };
    assert!(matches!(
        nul_idx.write(OidKind::Sha1),
        Err(IndexError::PathNul)
    ));

    let reserved_idx = Index {
        version: 2,
        entries: ["AUX", "COM1", "CON", "LPT1", "NUL", "PRN"]
            .into_iter()
            .map(|name| synthetic_index_entry(name, oid))
            .collect(),
        extensions: Vec::new(),
    };
    let encoded_idx = reserved_idx.write(OidKind::Sha1).unwrap();
    assert_eq!(
        Index::read(&encoded_idx, OidKind::Sha1)
            .unwrap()
            .entries
            .len(),
        6
    );

    // Portable ReadDirectoryChangesW parser normalizes backslashes and skips `.git`.
    let raw_fni = encode_file_notify_information(&[
        (FILE_ACTION_ADDED, r"src\win\mod.rs"),
        (FILE_ACTION_MODIFIED, r".git\index.lock"),
        (FILE_ACTION_MODIFIED, r"..\escape_probe"),
        (FILE_ACTION_ADDED, "CON"),
    ]);
    let parsed = parse_file_notify_information(&raw_fni);
    assert_eq!(parsed.len(), 4);
    assert_eq!(parsed[0].action, FileNotifyAction::Added);
    assert_eq!(parsed[0].rel_path, "src/win/mod.rs");

    let mut rdcw = WindowsRdcwState::new();
    rdcw.push_raw_buffer(&raw_fni);
    let (dirty, overflow) = rdcw.drain();
    assert!(!overflow);
    assert!(dirty.contains(&"src/win".to_string()));
    assert!(!dirty.iter().any(|d| d.contains(".git")));
}

#[test]
fn windows_cow_fallback_and_fsmonitor_protocol_contract() {
    let tmp = TempDir::new().unwrap();

    // 1. CoW file & directory cloning (ReFS CoW / NTFS copy fallback on Windows) + isolation.
    let src_file = tmp.path().join("refs_src.bin");
    let dst_file = tmp.path().join("cloned/refs_dst.bin");
    let payload = deterministic_payload(64 * 1024, 0x71);
    fs::write(&src_file, &payload).unwrap();

    let outcome = clone_file_cow(&src_file, &dst_file).unwrap();
    assert_eq!(outcome.bytes, payload.len() as u64);
    assert_eq!(fs::read(&dst_file).unwrap(), payload);
    #[cfg(target_os = "windows")]
    assert!(matches!(
        outcome.method,
        arks_vfs::cow::CowMethod::WindowsRefsDuplicateExtents
            | arks_vfs::cow::CowMethod::StandardCopy
    ));

    let mut mutated = payload.clone();
    mutated[0] ^= 0xFF;
    mutated[8192] ^= 0x33;
    mutated.extend_from_slice(b"ntfs-mutated");
    fs::write(&dst_file, &mutated).unwrap();
    assert_eq!(fs::read(&src_file).unwrap(), payload);

    let src_dir = tmp.path().join("tree_src");
    fs::create_dir_all(src_dir.join("sub")).unwrap();
    fs::write(src_dir.join("sub/data.txt"), b"dir-cow\r\n").unwrap();
    let dst_dir = tmp.path().join("tree_dst");
    assert_eq!(clone_dir_cow(&src_dir, &dst_dir).unwrap().files, 1);
    fs::write(dst_dir.join("sub/data.txt"), b"dir-mutated\r\n").unwrap();
    assert_eq!(
        fs::read(src_dir.join("sub/data.txt")).unwrap(),
        b"dir-cow\r\n"
    );

    // 2. Honest host-gated NTFS USN Change Journal capability probe.
    let usn = probe_usn_journal_capability(tmp.path());
    assert_eq!(usn.windows_host, cfg!(target_os = "windows"));
    assert!(!usn.detail.is_empty());

    // 3. Cross-OS fsmonitor query/flush pkt-line protocol & FsMonitorState journal round-trip.
    let query_req = FsMonitorRequest::Query {
        token: format!("{FSMONITOR_TOKEN_PREFIX}77:0"),
    };
    let wire_q = encode_request(&query_req);
    assert!(wire_q.ends_with(PKT_FLUSH));
    assert_eq!(
        decode_request(&decode_pkt_lines(&wire_q).unwrap()[0]),
        query_req
    );
    assert_eq!(
        decode_request(&decode_pkt_lines(&encode_request(&FsMonitorRequest::Health)).unwrap()[0]),
        FsMonitorRequest::Health
    );
    assert_eq!(
        decode_request(&decode_pkt_lines(&encode_request(&FsMonitorRequest::Quit)).unwrap()[0]),
        FsMonitorRequest::Quit
    );

    let mut flush_wire = encode_pkt_line(b"flush");
    flush_wire.extend_from_slice(PKT_FLUSH);
    assert_eq!(
        decode_request(&decode_pkt_lines(&flush_wire).unwrap()[0]),
        FsMonitorRequest::Query {
            token: String::new(),
        }
    );

    let mut state = FsMonitorState::with_epoch_and_capacity(77, 4);
    let t0 = state.current_token();
    assert_eq!(FsMonitorState::parse_token(&t0), Some((77, 0)));
    assert!(state.query_since("").trivial_full_rescan);

    state.record_paths(vec![r"crates\arks\src\".into(), "Cargo.toml".into()], false);
    let delta = state.query_since(&t0);
    assert!(!delta.trivial_full_rescan);
    assert_eq!(delta.dirty_paths, ["Cargo.toml", "crates/arks/src/"]);
    assert_eq!(decode_response(&encode_response(&delta)).unwrap(), delta);

    for i in 0..6 {
        state.record_paths(vec![format!("dir{i}/")], false);
    }
    assert!(state.query_since(&t0).trivial_full_rescan);
    let flush_resp = FsMonitorResponse {
        token: state.current_token(),
        dirty_paths: Vec::new(),
        trivial_full_rescan: true,
    };
    assert_eq!(
        decode_response(&encode_response(&flush_resp)).unwrap(),
        flush_resp
    );
}

#[cfg(target_os = "windows")]
#[test]
fn g70_windows_ntfs_refs_native_stock_git_oracle() {
    use arks_vfs::cow::CowMethod;
    use arks_vfs::fsmonitor::{
        FsMonitorEndpoint, FsMonitorStatus, ipc_endpoint_for_repo, probe_fsmonitor_status,
    };
    use arks_vfs::watcher::{DirtyDirWatcher, WatchBackend};
    use arks_vfs::watcher_windows::WindowsRdcwWatcher;
    use serde_json::Value;
    use std::time::{Duration, Instant};

    assert!(
        has_stock_git(),
        "stock git must be installed on Windows CI for G70 NTFS/ReFS native oracle"
    );

    let tmp = TempDir::new().unwrap();
    let cfg = empty_global_config(tmp.path());
    let repo = init_repo_autocrlf(tmp.path(), "ntfs-oracle", &cfg, "true");
    arks_ok(&repo, &cfg, &["config", "core.longpaths", "true"]);

    // 1. Bidirectional NTFS CRLF / `core.autocrlf=true` 1:1 stock git parity.
    fs::write(repo.join("win_crlf.txt"), b"first\r\nsecond\r\n").unwrap();
    arks_ok(&repo, &cfg, &["add", "win_crlf.txt"]);
    arks_ok(&repo, &cfg, &["commit", "-m", "arks crlf commit"]);
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(git_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert_eq!(
        git_bytes(&repo, &cfg, &["cat-file", "-p", "HEAD:win_crlf.txt"]),
        b"first\nsecond\n"
    );
    assert_git_fsck_strict(&repo, &cfg);

    fs::write(repo.join("from_git.txt"), b"git1\r\ngit2\r\n").unwrap();
    git_ok(&repo, &cfg, &["add", "from_git.txt"]);
    git_ok(&repo, &cfg, &["commit", "-m", "git crlf commit"]);
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert_eq!(
        arks_ok(&repo, &cfg, &["rev-parse", "HEAD"]),
        git_ok(&repo, &cfg, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        arks_bytes(&repo, &cfg, &["cat-file", "-p", "HEAD:from_git.txt"]),
        b"git1\ngit2\n"
    );
    assert_git_fsck_strict(&repo, &cfg);

    // 2. Deep nested long paths (> 200 chars) cleanly across arks and stock git.
    let mut deep_rel = String::from(
        "d01_ntfs_longpath_seg/d02_ntfs_longpath_seg/d03_ntfs_longpath_seg/\
         d04_ntfs_longpath_seg/d05_ntfs_longpath_seg/d06_ntfs_longpath_seg/deep_payload",
    );
    while repo.join(&deep_rel).to_string_lossy().len() + 4 <= 205 {
        deep_rel.push('x');
    }
    deep_rel.push_str(".txt");
    let deep_abs = repo.join(&deep_rel);
    assert!(deep_abs.to_string_lossy().len() > 200);
    fs::create_dir_all(deep_abs.parent().unwrap()).unwrap();
    fs::write(&deep_abs, b"deep path payload\r\n").unwrap();
    arks_ok(&repo, &cfg, &["add", &deep_rel]);
    arks_ok(&repo, &cfg, &["commit", "-m", "add deep long path"]);
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(git_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(arks_ok(&repo, &cfg, &["ls-files"]).contains(&deep_rel));
    assert_git_fsck_strict(&repo, &cfg);

    // 3. Deterministic `core.symlinks=false` mode + NTFS directory junction + optional symlink.
    arks_ok(&repo, &cfg, &["config", "core.symlinks", "false"]);
    let link_oid = String::from_utf8_lossy(&assert_ok_bytes(
        run_arks_stdin(
            &repo,
            &cfg,
            &["hash-object", "-w", "--stdin"],
            b"win_crlf.txt",
        ),
        "hash-object symlink target",
    ))
    .trim()
    .to_string();
    let cache_spec = format!("120000,{link_oid},portable_link");
    arks_ok(
        &repo,
        &cfg,
        &["update-index", "--add", "--cacheinfo", &cache_spec],
    );
    arks_ok(
        &repo,
        &cfg,
        &["commit", "-m", "commit 120000 under symlinks=false"],
    );
    arks_ok(&repo, &cfg, &["reset", "--hard", "HEAD"]);
    assert_eq!(
        fs::read(repo.join("portable_link")).unwrap(),
        b"win_crlf.txt"
    );
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(git_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());

    let junc_target = tmp.path().join("junc_target");
    fs::create_dir_all(&junc_target).unwrap();
    fs::write(junc_target.join("inside.txt"), b"junction content\r\n").unwrap();
    let junc_path = repo.join("ntfs_junc");
    let mklink = Command::new("cmd")
        .arg("/C")
        .arg("mklink")
        .arg("/J")
        .arg(&junc_path)
        .arg(&junc_target)
        .stdin(Stdio::null())
        .output()
        .expect("run cmd mklink /J");
    assert_ok_bytes(mklink, "cmd mklink /J");
    assert_eq!(
        fs::read(junc_path.join("inside.txt")).unwrap(),
        b"junction content\r\n"
    );
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).contains("ntfs_junc"));
    fs::write(repo.join(".gitignore"), b"ntfs_junc\r\n").unwrap();
    assert!(!arks_ok(&repo, &cfg, &["status", "--porcelain"]).contains("ntfs_junc"));
    assert!(!git_ok(&repo, &cfg, &["status", "--porcelain"]).contains("ntfs_junc"));
    fs::remove_dir(&junc_path).unwrap();
    assert_eq!(
        fs::read(junc_target.join("inside.txt")).unwrap(),
        b"junction content\r\n"
    );
    fs::remove_file(repo.join(".gitignore")).unwrap();

    let native_sym = repo.join("native_win_link");
    match std::os::windows::fs::symlink_file("win_crlf.txt", &native_sym) {
        Ok(()) => {
            arks_ok(&repo, &cfg, &["config", "core.symlinks", "true"]);
            arks_ok(&repo, &cfg, &["add", "native_win_link"]);
            arks_ok(&repo, &cfg, &["commit", "-m", "add native win symlink"]);
            fs::remove_file(&native_sym).unwrap();
            fs::write(&native_sym, b"clobbered\r\n").unwrap();
            arks_ok(&repo, &cfg, &["restore", "native_win_link"]);
            assert!(
                fs::symlink_metadata(&native_sym)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            arks_ok(&repo, &cfg, &["config", "core.symlinks", "false"]);
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::PermissionDenied
                || e.raw_os_error() == Some(1314) => {}
        Err(e) => panic!("unexpected Windows symlink_file error: {e}"),
    }
    assert_git_fsck_strict(&repo, &cfg);

    // 4. Native Windows ReadDirectoryChangesW watcher (DirtyDirWatcher + WindowsRdcwWatcher).
    let watch_root = tmp.path().join("rdcw-watch");
    fs::create_dir_all(watch_root.join("pkg")).unwrap();
    let mut dir_watcher = DirtyDirWatcher::watch(&watch_root).unwrap();
    assert_eq!(
        dir_watcher.backend(),
        WatchBackend::WindowsReadDirectoryChanges
    );
    let direct_watcher = WindowsRdcwWatcher::watch(&watch_root).unwrap();

    fs::write(watch_root.join("pkg/rdcw_probe.txt"), b"rdcw create\r\n").unwrap();
    fs::write(watch_root.join("pkg/rdcw_probe.txt"), b"rdcw edit\r\n").unwrap();

    let watch_deadline = Instant::now() + Duration::from_secs(4);
    let (mut saw_dir, mut saw_direct) = (false, false);
    while Instant::now() < watch_deadline && (!saw_dir || !saw_direct) {
        if !saw_dir {
            let drained = dir_watcher.drain_dirty_dirs_detailed().unwrap();
            if drained.overflow_full_rescan
                || drained
                    .dirty_dirs
                    .iter()
                    .any(|d| d == "pkg" || d.is_empty())
            {
                saw_dir = true;
            }
        }
        if !saw_direct {
            let (dirs, overflow) = direct_watcher.drain_dirty_dirs();
            if overflow || dirs.iter().any(|d| d == "pkg" || d.is_empty()) {
                saw_direct = true;
            }
        }
        if !saw_dir || !saw_direct {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    assert!(saw_dir, "DirtyDirWatcher (RDCW) must observe pkg/ edits");
    assert!(saw_direct, "WindowsRdcwWatcher must observe pkg/ edits");

    // 5. Native NTFS/ReFS CoW clone_file_cow fidelity & independence.
    let cow_src = tmp.path().join("ntfs_cow_src.bin");
    let cow_dst = tmp.path().join("ntfs_cow_dst.bin");
    let payload = deterministic_payload(64 * 1024, 0x9E);
    fs::write(&cow_src, &payload).unwrap();
    let cow_out = clone_file_cow(&cow_src, &cow_dst).unwrap();
    assert!(matches!(
        cow_out.method,
        CowMethod::WindowsRefsDuplicateExtents | CowMethod::StandardCopy
    ));
    assert_eq!(cow_out.bytes, payload.len() as u64);
    assert_eq!(fs::read(&cow_dst).unwrap(), payload);
    let mut cow_mut = payload.clone();
    cow_mut[9] ^= 0xAA;
    fs::write(&cow_dst, &cow_mut).unwrap();
    assert_eq!(fs::read(&cow_src).unwrap(), payload);

    // 6. Native `arks fsmonitor--daemon` Windows named-pipe IPC start/query/stop lifecycle.
    let git_dir = repo.join(".git");
    match ipc_endpoint_for_repo(&git_dir) {
        FsMonitorEndpoint::WindowsNamedPipe(pipe) => {
            assert!(pipe.starts_with(r"\\.\pipe\arks-fsmonitor-"), "got: {pipe}");
        }
        other => panic!("expected WindowsNamedPipe endpoint on Windows, got {other:?}"),
    }

    let _guard = FsMonitorGuard {
        repo: &repo,
        cfg: &cfg,
    };
    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "start"]);
    match probe_fsmonitor_status(&git_dir) {
        FsMonitorStatus::Running {
            endpoint: FsMonitorEndpoint::WindowsNamedPipe(_),
            token,
        } => assert!(token.starts_with(FSMONITOR_TOKEN_PREFIX)),
        other => panic!("expected Running WindowsNamedPipe fsmonitor status, got {other:?}"),
    }

    let q0: Value = serde_json::from_str(&arks_ok(
        &repo,
        &cfg,
        &["fsmonitor--daemon", "query", "--json"],
    ))
    .unwrap();
    let mut cur_token = q0["token"].as_str().unwrap().to_string();

    fs::create_dir_all(repo.join("sub_pipe")).unwrap();
    fs::write(repo.join("sub_pipe/changed.txt"), b"named pipe event\r\n").unwrap();
    let pipe_deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_pipe = false;
    while Instant::now() < pipe_deadline && !saw_pipe {
        let qv: Value = serde_json::from_str(&arks_ok(
            &repo,
            &cfg,
            &["fsmonitor--daemon", "query", &cur_token, "--json"],
        ))
        .unwrap();
        cur_token = qv["token"].as_str().unwrap().to_string();
        if qv["trivial_full_rescan"].as_bool() == Some(true)
            || qv["dirty_paths"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains("sub_pipe")))
            })
        {
            saw_pipe = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        saw_pipe,
        "Windows named-pipe fsmonitor--daemon IPC must report sub_pipe/ change"
    );

    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "stop"]);
    assert_eq!(
        run_arks(&repo, &cfg, &["fsmonitor--daemon", "status"])
            .status
            .code(),
        Some(1)
    );
}
