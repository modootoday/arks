//! Gate `G70` Cross-OS Native Stock-Git Oracle Suite — macOS APFS.
//!
//! Covers:
//! - Portable cross-OS contracts (Linux, macOS, Windows):
//!   * Unicode NFC/NFD (`caf\u{00e9}.txt` vs `cafe\u{0301}.txt`) and mixed-case path status,
//!     `ls-files`, Unix symlink handling, and stock `git fsck --full --strict` round-trip.
//!   * Copy-on-Write (`arks_vfs::cow::clone_file_cow` / `clone_dir_cow`) fidelity and independent
//!     mutation safety, portable `FsEventsState` reduction, and `arks_vfs::fsmonitor` IPC framing
//!     plus live `arks fsmonitor--daemon` lifecycle.
//! - Native macOS APFS oracle (`#[cfg(target_os = "macos")]` on `macos-15` CI):
//!   * APFS case-insensitive & NFD/NFC Unicode path parity (`core.precomposeunicode=true` &
//!     `core.ignorecase=true`) against stock `git`.
//!   * Native APFS `clonefile(2)` CoW independence for files and directory trees.
//!   * Symlink staging, commit, checkout retargeting, `git diff`, and `git fsck --full --strict`.
//!   * Native `FSEvents` (`DirtyDirWatcher` + `MacosFsEventsWatcher`) and Unix domain socket
//!     `arks fsmonitor--daemon` query/stop cleanup without orphan daemons or stale sockets.

#![forbid(unsafe_code)]

use arks_vfs::cow::{clone_dir_cow, clone_file_cow};
use arks_vfs::fsmonitor::{
    FSMONITOR_TOKEN_PREFIX, FsMonitorRequest, FsMonitorResponse, FsMonitorState, PKT_FLUSH,
    decode_pkt_lines, decode_request, decode_response, encode_pkt_line, encode_request,
    encode_response,
};
use arks_vfs::watcher_macos::{
    FSEVENT_FLAG_ITEM_CREATED, FSEVENT_FLAG_ITEM_IS_DIR, FSEVENT_FLAG_ITEM_MODIFIED,
    FSEVENT_FLAG_MUST_SCAN_SUBDIRS, FsEventRecord, FsEventsState,
};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const NFC_CAFE: &str = "caf\u{00e9}.txt";
const NFD_CAFE: &str = "cafe\u{0301}.txt";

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
    let cfg = root.join(".g70_empty_gitconfig");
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

fn run_arks(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    run_tool(arks_bin(), cwd, global_cfg, Some("arks"), args)
}

fn run_git(cwd: &Path, global_cfg: &Path, args: &[&str]) -> Output {
    run_tool("git", cwd, global_cfg, None, args)
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed (code {:?})\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn arks_ok(cwd: &Path, global_cfg: &Path, args: &[&str]) -> String {
    assert_ok(&run_arks(cwd, global_cfg, args), &format!("arks {args:?}"))
}

fn git_ok(cwd: &Path, global_cfg: &Path, args: &[&str]) -> String {
    assert_ok(&run_git(cwd, global_cfg, args), &format!("git {args:?}"))
}

fn git_status_utf8(cwd: &Path, global_cfg: &Path) -> String {
    git_ok(
        cwd,
        global_cfg,
        &["-c", "core.quotePath=false", "status", "--porcelain"],
    )
}

fn arks_status_utf8(cwd: &Path, global_cfg: &Path) -> String {
    arks_ok(
        cwd,
        global_cfg,
        &["-c", "core.quotePath=false", "status", "--porcelain"],
    )
}

fn assert_git_fsck_strict(repo: &Path, global_cfg: &Path) {
    let _ = git_ok(repo, global_cfg, &["fsck", "--full", "--strict"]);
}

struct FsMonitorGuard<'a> {
    repo: &'a Path,
    global_cfg: &'a Path,
}

impl Drop for FsMonitorGuard<'_> {
    fn drop(&mut self) {
        let _ = run_arks(self.repo, self.global_cfg, &["fsmonitor--daemon", "stop"]);
    }
}

fn deterministic_payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| seed.wrapping_add((i.wrapping_mul(31) ^ (i >> 5)) as u8))
        .collect()
}

#[test]
fn macos_unicode_nfc_nfd_and_case_folding_status_contract() {
    let tmp = TempDir::new().unwrap();
    let cfg = empty_global_config(tmp.path());
    let repo = tmp.path().join("unicode-contract");
    fs::create_dir_all(&repo).unwrap();

    arks_ok(&repo, &cfg, &["init", "-q", "-b", "main"]);
    arks_ok(&repo, &cfg, &["config", "core.autocrlf", "false"]);

    fs::write(repo.join(NFC_CAFE), b"nfc initial body\n").unwrap();
    fs::write(repo.join("ReadmeCase.txt"), b"mixed case initial\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(NFC_CAFE, repo.join("doc_link")).unwrap();

    arks_ok(&repo, &cfg, &["add", "."]);
    arks_ok(
        &repo,
        &cfg,
        &["commit", "-m", "seed unicode and case paths"],
    );

    let arks_clean = arks_ok(&repo, &cfg, &["status", "--porcelain"]);
    assert!(
        arks_clean.is_empty(),
        "expected clean status: {arks_clean:?}"
    );

    let arks_ls_z = run_arks(&repo, &cfg, &["ls-files", "-z"]);
    assert_ok(&arks_ls_z, "arks ls-files -z");
    let listed: Vec<&str> = arks_ls_z
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| std::str::from_utf8(s).expect("utf-8 index path"))
        .collect();
    assert!(listed.contains(&NFC_CAFE));
    assert!(listed.contains(&"ReadmeCase.txt"));
    #[cfg(unix)]
    assert!(listed.contains(&"doc_link"));

    if has_stock_git() {
        assert_eq!(arks_clean, git_status_utf8(&repo, &cfg));
        let git_ls_z = run_git(&repo, &cfg, &["ls-files", "-z"]);
        assert_ok(&git_ls_z, "git ls-files -z");
        assert_eq!(arks_ls_z.stdout, git_ls_z.stdout);

        #[cfg(unix)]
        {
            let arks_stage = arks_ok(&repo, &cfg, &["ls-files", "-s", "doc_link"]);
            let git_stage = git_ok(&repo, &cfg, &["ls-files", "-s", "doc_link"]);
            assert!(arks_stage.starts_with("120000 "));
            assert_eq!(arks_stage, git_stage);
        }
        assert_git_fsck_strict(&repo, &cfg);
    }

    // Exercise NFD path write and case-folded path write:
    // - On APFS (normalization-/case-insensitive), this mutates tracked entries in place.
    // - On byte-exact filesystems, this creates distinct untracked entries.
    // In every host OS mode, `arks` and stock `git` must report identical porcelain status.
    fs::write(repo.join(NFD_CAFE), b"nfd write payload\n").unwrap();
    fs::write(repo.join("readmecase.txt"), b"folded write payload\n").unwrap();

    let arks_mut = arks_status_utf8(&repo, &cfg);
    assert!(
        !arks_mut.trim().is_empty(),
        "expected non-empty mutated status"
    );
    if has_stock_git() {
        assert_eq!(arks_mut, git_status_utf8(&repo, &cfg));
        assert_eq!(
            arks_ok(&repo, &cfg, &["status", "--porcelain"]),
            git_ok(&repo, &cfg, &["status", "--porcelain"])
        );
    }

    arks_ok(&repo, &cfg, &["add", "."]);
    arks_ok(
        &repo,
        &cfg,
        &["commit", "-m", "commit unicode and case mutations"],
    );

    #[cfg(unix)]
    {
        let link = repo.join("doc_link");
        fs::remove_file(&link).unwrap();
        fs::write(&link, b"regular file replacing symlink\n").unwrap();
        let arks_tc = arks_ok(&repo, &cfg, &["status", "--porcelain"]);
        assert!(arks_tc.contains(" T doc_link"), "got: {arks_tc:?}");
        if has_stock_git() {
            assert_eq!(arks_tc, git_status_utf8(&repo, &cfg));
        }
        arks_ok(&repo, &cfg, &["restore", "doc_link"]);
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link).unwrap(), PathBuf::from(NFC_CAFE));
    }

    let arks_final = arks_ok(&repo, &cfg, &["status", "--porcelain"]);
    assert!(
        arks_final.is_empty(),
        "expected clean final status: {arks_final:?}"
    );
    if has_stock_git() {
        assert_eq!(arks_final, git_status_utf8(&repo, &cfg));
        let arks_ls2 = run_arks(&repo, &cfg, &["ls-files", "-z"]);
        let git_ls2 = run_git(&repo, &cfg, &["ls-files", "-z"]);
        assert_ok(&arks_ls2, "arks ls-files -z final");
        assert_ok(&git_ls2, "git ls-files -z final");
        assert_eq!(arks_ls2.stdout, git_ls2.stdout);
        assert_git_fsck_strict(&repo, &cfg);
    }
}

#[test]
fn macos_cow_clonefile_and_fsmonitor_ipc_contract() {
    let tmp = TempDir::new().unwrap();
    let cfg = empty_global_config(tmp.path());

    // 1. CoW file & directory cloning + independent mutation safety.
    let src_file = tmp.path().join("cow_src.bin");
    let dst_file = tmp.path().join("cloned/cow_dst.bin");
    let payload = deterministic_payload(64 * 1024, 0x3A);
    fs::write(&src_file, &payload).unwrap();

    let outcome = clone_file_cow(&src_file, &dst_file).unwrap();
    assert_eq!(outcome.bytes, payload.len() as u64);
    assert_eq!(fs::read(&dst_file).unwrap(), payload);

    let mut mutated = payload.clone();
    mutated[0] ^= 0xFF;
    mutated[4096] ^= 0xAA;
    mutated.extend_from_slice(b"cow-mutated-tail");
    fs::write(&dst_file, &mutated).unwrap();
    assert_eq!(
        fs::read(&src_file).unwrap(),
        payload,
        "mutating CoW clone destination must never mutate source"
    );
    assert_eq!(fs::read(&dst_file).unwrap(), mutated);

    let src_dir = tmp.path().join("cow_tree_src");
    fs::create_dir_all(src_dir.join("nested")).unwrap();
    fs::write(src_dir.join("nested/item.txt"), b"tree payload\n").unwrap();
    let dst_dir = tmp.path().join("cow_tree_dst");
    let dir_out = clone_dir_cow(&src_dir, &dst_dir).unwrap();
    assert_eq!(dir_out.files, 1);
    assert_eq!(dir_out.bytes, b"tree payload\n".len() as u64);
    fs::write(dst_dir.join("nested/item.txt"), b"diverged tree copy\n").unwrap();
    assert_eq!(
        fs::read(src_dir.join("nested/item.txt")).unwrap(),
        b"tree payload\n"
    );

    // 2. Portable FSEvents state reducer contract (Linux, macOS, Windows).
    let mut fsev = FsEventsState::new("/apfs-repo");
    fsev.push_events(&[
        FsEventRecord {
            path: "/apfs-repo/src/lib.rs".into(),
            flags: FSEVENT_FLAG_ITEM_MODIFIED,
            event_id: 100,
        },
        FsEventRecord {
            path: "/apfs-repo/docs/newdir".into(),
            flags: FSEVENT_FLAG_ITEM_CREATED | FSEVENT_FLAG_ITEM_IS_DIR,
            event_id: 101,
        },
        FsEventRecord {
            path: "/apfs-repo/.git/index.lock".into(),
            flags: FSEVENT_FLAG_ITEM_CREATED,
            event_id: 102,
        },
    ]);
    let (dirty_dirs, overflow) = fsev.drain();
    assert!(!overflow);
    assert_eq!(dirty_dirs, ["docs", "docs/newdir", "src"]);

    fsev.push_event(&FsEventRecord {
        path: "/apfs-repo/src".into(),
        flags: FSEVENT_FLAG_MUST_SCAN_SUBDIRS,
        event_id: 103,
    });
    assert!(fsev.drain().1);

    // 3. Cross-OS fsmonitor simple-IPC pkt-line framing + FsMonitorState journal contract.
    let q_req = FsMonitorRequest::Query {
        token: format!("{FSMONITOR_TOKEN_PREFIX}42:7"),
    };
    let q_wire = encode_request(&q_req);
    assert!(q_wire.ends_with(PKT_FLUSH));
    let q_lines = decode_pkt_lines(&q_wire).unwrap();
    assert_eq!(q_lines.len(), 1);
    assert_eq!(decode_request(&q_lines[0]), q_req);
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

    let mut fsm = FsMonitorState::with_epoch_and_capacity(42, 8);
    let tok0 = fsm.current_token();
    assert_eq!(FsMonitorState::parse_token(&tok0), Some((42, 0)));
    fsm.record_paths(vec!["src/".into(), "README.md".into()], false);
    let delta = fsm.query_since(&tok0);
    assert!(!delta.trivial_full_rescan);
    assert_eq!(delta.dirty_paths, ["README.md", "src/"]);
    assert_eq!(decode_response(&encode_response(&delta)).unwrap(), delta);

    let full_resp = FsMonitorResponse {
        token: fsm.current_token(),
        dirty_paths: Vec::new(),
        trivial_full_rescan: true,
    };
    assert_eq!(
        decode_response(&encode_response(&full_resp)).unwrap(),
        full_resp
    );

    // 4. Live `arks fsmonitor--daemon` status/start/query/stop CLI contract.
    let repo = tmp.path().join("fsm-cli-repo");
    fs::create_dir_all(repo.join("pkg")).unwrap();
    arks_ok(&repo, &cfg, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("pkg/base.txt"), b"seed\n").unwrap();
    arks_ok(&repo, &cfg, &["add", "."]);
    arks_ok(&repo, &cfg, &["commit", "-m", "seed"]);

    let status_before = run_arks(&repo, &cfg, &["fsmonitor--daemon", "status", "--json"]);
    assert_eq!(status_before.status.code(), Some(1));

    let _guard = FsMonitorGuard {
        repo: &repo,
        global_cfg: &cfg,
    };
    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "start"]);
    let sv: Value = serde_json::from_str(&arks_ok(
        &repo,
        &cfg,
        &["fsmonitor--daemon", "status", "--json"],
    ))
    .unwrap();
    assert_eq!(sv["running"].as_bool(), Some(true));

    let qv: Value = serde_json::from_str(&arks_ok(
        &repo,
        &cfg,
        &["fsmonitor--daemon", "query", "--json"],
    ))
    .unwrap();
    assert!(
        qv["token"]
            .as_str()
            .is_some_and(|t| t.starts_with(FSMONITOR_TOKEN_PREFIX))
    );

    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "stop"]);
    let status_after = run_arks(&repo, &cfg, &["fsmonitor--daemon", "status"]);
    assert_eq!(status_after.status.code(), Some(1));
}

#[cfg(target_os = "macos")]
#[test]
fn g70_macos_apfs_native_stock_git_oracle() {
    use arks_vfs::cow::CowMethod;
    use arks_vfs::fsmonitor::{
        FsMonitorEndpoint, FsMonitorStatus, ipc_endpoint_for_repo, probe_fsmonitor_status,
        state_file_path,
    };
    use arks_vfs::watcher::{DirtyDirWatcher, WatchBackend};
    use arks_vfs::watcher_macos::MacosFsEventsWatcher;
    use std::time::{Duration, Instant};

    assert!(
        has_stock_git(),
        "stock git must be installed on macOS CI for G70 APFS native oracle"
    );

    let tmp = TempDir::new().unwrap();
    let cfg = empty_global_config(tmp.path());
    let repo = tmp.path().join("apfs-oracle");
    fs::create_dir_all(repo.join("Docs")).unwrap();

    // 1. APFS case-insensitive & NFD/NFC Unicode normalization parity with stock git.
    arks_ok(&repo, &cfg, &["init", "-q", "-b", "main"]);
    arks_ok(&repo, &cfg, &["config", "core.precomposeunicode", "true"]);
    arks_ok(&repo, &cfg, &["config", "core.ignorecase", "true"]);
    arks_ok(&repo, &cfg, &["config", "core.autocrlf", "false"]);

    fs::write(repo.join(NFC_CAFE), b"apfs nfc v1\n").unwrap();
    fs::write(repo.join("Docs/ReadMe.md"), b"apfs mixed-case v1\n").unwrap();
    arks_ok(&repo, &cfg, &["add", "."]);
    arks_ok(&repo, &cfg, &["commit", "-m", "apfs unicode seed"]);
    assert_eq!(
        arks_ok(&repo, &cfg, &["status", "--porcelain"]),
        git_status_utf8(&repo, &cfg)
    );

    // Mutate via NFD Unicode form and lowercased path on APFS; both tools must agree 1:1.
    fs::write(repo.join(NFD_CAFE), b"apfs nfd write v2\n").unwrap();
    fs::write(repo.join("docs/readme.md"), b"apfs lowercased write v2\n").unwrap();
    let arks_st = arks_status_utf8(&repo, &cfg);
    let git_st = git_status_utf8(&repo, &cfg);
    assert_eq!(arks_st, git_st);
    assert_eq!(
        arks_ok(&repo, &cfg, &["status", "--porcelain"]),
        git_ok(&repo, &cfg, &["status", "--porcelain"])
    );
    assert!(!arks_st.trim().is_empty());

    arks_ok(&repo, &cfg, &["add", "."]);
    arks_ok(&repo, &cfg, &["commit", "-m", "apfs nfd and case update"]);
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(git_status_utf8(&repo, &cfg).is_empty());

    // Reverse direction: commit with stock git, verify arks matches HEAD and diff 1:1.
    fs::write(repo.join(NFC_CAFE), b"stock git edit v3 payload\n").unwrap();
    git_ok(&repo, &cfg, &["add", "."]);
    git_ok(&repo, &cfg, &["commit", "-m", "stock git edit"]);
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert_eq!(
        arks_ok(&repo, &cfg, &["rev-parse", "HEAD"]),
        git_ok(&repo, &cfg, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        arks_ok(&repo, &cfg, &["diff", "HEAD~1", "HEAD"]),
        git_ok(&repo, &cfg, &["diff", "HEAD~1", "HEAD"])
    );

    // 2. Native APFS clonefile(2) CoW independence.
    let cow_src = tmp.path().join("apfs_cow_src.bin");
    let cow_dst = tmp.path().join("apfs_cow_dst.bin");
    let payload = deterministic_payload(64 * 1024, 0x5C);
    fs::write(&cow_src, &payload).unwrap();
    let cow_out = clone_file_cow(&cow_src, &cow_dst).unwrap();
    assert_eq!(cow_out.method, CowMethod::MacosClonefile);
    assert_eq!(cow_out.bytes, payload.len() as u64);
    assert_eq!(fs::read(&cow_dst).unwrap(), payload);

    let mut cow_mut = payload.clone();
    cow_mut[17] ^= 0x55;
    fs::write(&cow_dst, &cow_mut).unwrap();
    assert_eq!(
        fs::read(&cow_src).unwrap(),
        payload,
        "APFS CoW clone mutation must not alter source"
    );

    // 3. Symlink staging, commit, checkout retargeting, stock git diff & fsck round-trip.
    let sym = repo.join("current_doc");
    std::os::unix::fs::symlink("Docs/ReadMe.md", &sym).unwrap();
    arks_ok(&repo, &cfg, &["add", "current_doc"]);
    arks_ok(&repo, &cfg, &["commit", "-m", "add apfs symlink"]);
    assert_eq!(
        arks_ok(&repo, &cfg, &["ls-files", "-s", "current_doc"]),
        git_ok(&repo, &cfg, &["ls-files", "-s", "current_doc"])
    );

    arks_ok(&repo, &cfg, &["checkout", "-b", "sym-retarget"]);
    fs::remove_file(&sym).unwrap();
    std::os::unix::fs::symlink(NFC_CAFE, &sym).unwrap();
    arks_ok(&repo, &cfg, &["add", "current_doc"]);
    arks_ok(&repo, &cfg, &["commit", "-m", "retarget symlink"]);
    assert_eq!(
        arks_ok(&repo, &cfg, &["diff", "main", "sym-retarget"]),
        git_ok(&repo, &cfg, &["diff", "main", "sym-retarget"])
    );

    arks_ok(&repo, &cfg, &["checkout", "main"]);
    assert_eq!(
        fs::read_link(&sym).unwrap(),
        PathBuf::from("Docs/ReadMe.md")
    );
    arks_ok(&repo, &cfg, &["checkout", "sym-retarget"]);
    assert_eq!(fs::read_link(&sym).unwrap(), PathBuf::from(NFC_CAFE));
    assert!(arks_ok(&repo, &cfg, &["status", "--porcelain"]).is_empty());
    assert!(git_status_utf8(&repo, &cfg).is_empty());
    assert_git_fsck_strict(&repo, &cfg);

    // 4. Native macOS FSEvents watcher (DirtyDirWatcher + MacosFsEventsWatcher).
    let watch_root = tmp.path().join("fsevents-watch");
    fs::create_dir_all(watch_root.join("src")).unwrap();
    let mut dir_watcher = DirtyDirWatcher::watch(&watch_root).unwrap();
    assert_eq!(dir_watcher.backend(), WatchBackend::MacosFsEvents);
    let direct_watcher = MacosFsEventsWatcher::watch(&watch_root).unwrap();

    fs::write(watch_root.join("src/created.txt"), b"fsevents create\n").unwrap();
    fs::write(
        watch_root.join("src/created.txt"),
        b"fsevents modified payload\n",
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_dir = false;
    let mut saw_direct = false;
    while Instant::now() < deadline && (!saw_dir || !saw_direct) {
        if !saw_dir {
            let drained = dir_watcher.drain_dirty_dirs_detailed().unwrap();
            if drained.overflow_full_rescan
                || drained
                    .dirty_dirs
                    .iter()
                    .any(|d| d == "src" || d.is_empty())
            {
                saw_dir = true;
            }
        }
        if !saw_direct {
            let (dirs, overflow) = direct_watcher.drain_dirty_dirs_flushed();
            if overflow || dirs.iter().any(|d| d == "src" || d.is_empty()) {
                saw_direct = true;
            }
        }
        if !saw_dir || !saw_direct {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    assert!(
        saw_dir,
        "DirtyDirWatcher (MacosFsEvents) must observe src/ mutations"
    );
    assert!(
        saw_direct,
        "MacosFsEventsWatcher must observe src/ mutations"
    );

    // 5. Native `arks fsmonitor--daemon` Unix domain socket IPC + clean stop & socket cleanup.
    let git_dir = repo.join(".git");
    let sock_path = match ipc_endpoint_for_repo(&git_dir) {
        FsMonitorEndpoint::UnixSocket(p) => p,
        other => panic!("expected UnixSocket endpoint on macOS, got {other:?}"),
    };

    let _guard = FsMonitorGuard {
        repo: &repo,
        global_cfg: &cfg,
    };
    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "start"]);
    match probe_fsmonitor_status(&git_dir) {
        FsMonitorStatus::Running {
            endpoint: FsMonitorEndpoint::UnixSocket(_),
            token,
        } => assert!(token.starts_with(FSMONITOR_TOKEN_PREFIX)),
        other => panic!("expected Running UnixSocket fsmonitor status, got {other:?}"),
    }

    let q0: Value = serde_json::from_str(&arks_ok(
        &repo,
        &cfg,
        &["fsmonitor--daemon", "query", "--json"],
    ))
    .unwrap();
    let mut cur_token = q0["token"].as_str().unwrap().to_string();

    fs::write(repo.join("Docs/live_fsevents.txt"), b"live event\n").unwrap();
    let ipc_deadline = Instant::now() + Duration::from_secs(4);
    let mut saw_docs = false;
    while Instant::now() < ipc_deadline && !saw_docs {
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
                    .any(|v| v.as_str().is_some_and(|s| s.contains("Docs")))
            })
        {
            saw_docs = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        saw_docs,
        "macOS fsmonitor--daemon Unix socket IPC must report Docs/ change"
    );

    arks_ok(&repo, &cfg, &["fsmonitor--daemon", "stop"]);
    assert_eq!(
        run_arks(&repo, &cfg, &["fsmonitor--daemon", "status"])
            .status
            .code(),
        Some(1)
    );

    let cleanup_deadline = Instant::now() + Duration::from_secs(2);
    let state_file = state_file_path(&git_dir);
    while Instant::now() < cleanup_deadline && (sock_path.exists() || state_file.exists()) {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !sock_path.exists(),
        "stale socket remained: {}",
        sock_path.display()
    );
    assert!(
        !state_file.exists(),
        "stale state file remained: {}",
        state_file.display()
    );
}
