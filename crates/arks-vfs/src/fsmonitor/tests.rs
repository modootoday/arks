use super::*;
use crate::watcher::changes::Drained;
use crate::watcher::{INOTIFY_IN_CREATE, INOTIFY_IN_MODIFY, encode_raw_inotify_event};
use crate::watcher_macos::{
    FSEVENT_FLAG_ITEM_CREATED, FSEVENT_FLAG_ITEM_IS_DIR, FSEVENT_FLAG_ITEM_MODIFIED, FsEventRecord,
    FsEventsState,
};
use crate::watcher_windows::{
    FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_OLD_NAME,
    WindowsRdcwState, encode_file_notify_information,
};
use std::sync::mpsc;

#[test]
fn windows_command_line_quoting_and_env_block_preserve_escaping_and_overrides() {
    let mut quoted = Vec::new();
    let arg1: Vec<u16> = r"C:\Workspaces\My Repo\.git\".encode_utf16().collect();
    append_windows_quoted_arg_utf16(&arg1, &mut quoted);
    assert_eq!(
        String::from_utf16(&quoted).unwrap(),
        r#""C:\Workspaces\My Repo\.git\\""#
    );

    let mut plain = Vec::new();
    let arg2: Vec<u16> = "fsmonitor--daemon".encode_utf16().collect();
    append_windows_quoted_arg_utf16(&arg2, &mut plain);
    assert_eq!(String::from_utf16(&plain).unwrap(), "fsmonitor--daemon");

    let mut with_quote = Vec::new();
    let arg3: Vec<u16> = r#"a\"b"#.encode_utf16().collect();
    append_windows_quoted_arg_utf16(&arg3, &mut with_quote);
    assert_eq!(String::from_utf16(&with_quote).unwrap(), r#""a\\\"b""#);

    let env = vec![
        (
            "arks_personality".encode_utf16().collect(),
            "git".encode_utf16().collect(),
        ),
        (
            "PATH".encode_utf16().collect(),
            "C:\\bin".encode_utf16().collect(),
        ),
    ];
    let block = build_windows_env_block_utf16(
        env,
        &"ARKS_PERSONALITY".encode_utf16().collect::<Vec<_>>(),
        &"arks".encode_utf16().collect::<Vec<_>>(),
    );
    assert!(block.ends_with(&[0, 0]));
    let entries: Vec<String> = block[..block.len() - 2]
        .split(|&c| c == 0)
        .map(|slice| String::from_utf16(slice).unwrap())
        .collect();
    assert_eq!(entries, vec!["ARKS_PERSONALITY=arks", "PATH=C:\\bin"]);
}

#[test]
fn pkt_line_framing_round_trips_small_empty_and_multichunk_payloads() {
    // Empty data pkt-line is `0004`.
    let empty = encode_pkt_line(b"");
    assert_eq!(empty, b"0004");
    assert_eq!(decode_pkt_lines(&empty).unwrap(), vec![Vec::<u8>::new()]);

    // Small payload + flush.
    let mut framed = encode_pkt_line(b"builtin:42:7");
    framed.extend_from_slice(PKT_FLUSH);
    assert_eq!(
        decode_pkt_lines(&framed).unwrap(),
        vec![b"builtin:42:7".to_vec()]
    );

    // Multi-chunk payload exceeding MAX_PKT_DATA (65,516 bytes).
    let huge: Vec<u8> = (0..(MAX_PKT_DATA + 512)).map(|i| (i % 251) as u8).collect();
    let mut wire = encode_pkt_line(&huge);
    wire.extend_from_slice(PKT_FLUSH);
    let chunks = decode_pkt_lines(&wire).unwrap();
    assert_eq!(chunks.len(), 2);
    let mut reassembled = Vec::new();
    for c in chunks {
        reassembled.extend_from_slice(&c);
    }
    assert_eq!(reassembled, huge);

    // Malformed inputs fail closed with VfsError::Protocol.
    assert!(decode_pkt_lines(b"00").is_err());
    assert!(decode_pkt_lines(b"zzzz").is_err());
    assert!(decode_pkt_lines(b"0003").is_err());
    assert!(decode_pkt_lines(b"000aabc").is_err());
}

#[test]
fn request_and_response_wire_codecs_round_trip() {
    // Query, Health, Quit.
    for req in [
        FsMonitorRequest::Query {
            token: "builtin:100:5".into(),
        },
        FsMonitorRequest::Query {
            token: String::new(),
        },
        FsMonitorRequest::Health,
        FsMonitorRequest::Quit,
    ] {
        let wire = encode_request(&req);
        let lines = decode_pkt_lines(&wire).unwrap();
        let mut body = Vec::new();
        for line in lines {
            body.extend_from_slice(&line);
        }
        assert_eq!(decode_request(&body), req);
    }

    // Normal response with dirty paths.
    let resp = FsMonitorResponse {
        token: "builtin:99:3".into(),
        dirty_paths: vec!["README.md".into(), "src/".into()],
        trivial_full_rescan: false,
    };
    let raw_payload = encode_response_payload(&resp);
    assert_eq!(raw_payload, b"builtin:99:3\0README.md\0src/\0");
    let wire = encode_response(&resp);
    assert_eq!(decode_response(&wire).unwrap(), resp);

    // Trivial full-rescan response encodes `<token>\0/\0`.
    let full = FsMonitorResponse {
        token: "builtin:99:4".into(),
        dirty_paths: Vec::new(),
        trivial_full_rescan: true,
    };
    assert_eq!(encode_response_payload(&full), b"builtin:99:4\0/\0");
    assert_eq!(decode_response(&encode_response(&full)).unwrap(), full);
}

#[test]
fn endpoint_hashing_respects_unix_sun_path_limit_and_windows_pipe_format() {
    let short = Path::new("/tmp/r/.git");
    assert_eq!(
        unix_socket_path_for_dir(short, Path::new("/tmp")),
        PathBuf::from("/tmp/r/.git/fsmonitor--daemon.ipc")
    );

    let long_path = PathBuf::from(format!("/{}", "very_long_segment/".repeat(8))).join(".git");
    let hashed = unix_socket_path_for_dir(&long_path, Path::new("/tmp"));
    let hashed_str = hashed.to_string_lossy();
    assert!(hashed_str.len() < UNIX_SUN_PATH_SAFE_LIMIT);
    let expected_user_dir = format!("arks-{}", unix_euid());
    let hashed_norm = hashed_str.replace('\\', "/");
    assert!(
        hashed_norm.contains(&format!("{expected_user_dir}/arks-fsm-")),
        "expected per-user runtime dir `{expected_user_dir}/arks-fsm-` in `{hashed_norm}`"
    );
    assert!(hashed_str.ends_with(".ipc"));

    // Windows pipe name is deterministic and case/slash-normalized.
    let p1 = windows_pipe_name_for_key(r"\\?\C:\Workspaces\Repo\.git");
    let p2 = windows_pipe_name_for_key("c:/workspaces/repo/.git");
    assert_eq!(p1, p2);
    assert!(p1.starts_with(r"\\.\pipe\arks-fsmonitor-"));
    assert_eq!(p1.len(), r"\\.\pipe\arks-fsmonitor-".len() + 32);
}

#[test]
fn state_journal_handles_incremental_stale_unknown_and_overflow_tokens() {
    let mut state = FsMonitorState::with_epoch_and_capacity(777, 2);
    let t0 = state.current_token();
    assert_eq!(t0, "builtin:777:0");

    // Empty or unknown token forces trivial full rescan.
    let init = state.query_since("");
    assert!(init.trivial_full_rescan);
    assert_eq!(init.token, t0);

    let wrong_epoch = state.query_since("builtin:999:0");
    assert!(wrong_epoch.trivial_full_rescan);

    let future_seq = state.query_since("builtin:777:5");
    assert!(future_seq.trivial_full_rescan);

    // Idle query with current token returns empty delta without full rescan.
    let idle = state.query_since(&t0);
    assert!(!idle.trivial_full_rescan);
    assert!(idle.dirty_paths.is_empty());

    // Record event 1 (`src`) and event 2 (`tests`).
    state.record_drain(&WatcherDrainResult {
        dirty_dirs: vec!["src".into()],
        overflow_full_rescan: false,
    });
    let t1 = state.current_token();
    assert_eq!(t1, "builtin:777:1");

    state.record_drain(&WatcherDrainResult {
        dirty_dirs: vec!["tests".into()],
        overflow_full_rescan: false,
    });
    let t2 = state.current_token();
    assert_eq!(t2, "builtin:777:2");

    let from_t0 = state.query_since(&t0);
    assert!(!from_t0.trivial_full_rescan);
    assert_eq!(from_t0.dirty_paths, vec!["src/", "tests/"]);
    assert_eq!(from_t0.token, t2);

    // Event 3 evicts event 1 (capacity = 2): `t0` is now stale, `t1` is still valid!
    state.record_drain(&WatcherDrainResult {
        dirty_dirs: vec!["docs".into()],
        overflow_full_rescan: false,
    });
    let t3 = state.current_token();

    let stale = state.query_since(&t0);
    assert!(stale.trivial_full_rescan);
    assert_eq!(stale.token, t3);

    let valid = state.query_since(&t1);
    assert!(!valid.trivial_full_rescan);
    assert_eq!(valid.dirty_paths, vec!["docs/", "tests/"]);

    // Event 4 is an overflow: clients at `t3` must full-rescan, while a client
    // querying from `t4` after event 5 gets only event 5 incrementally.
    state.record_drain(&WatcherDrainResult {
        dirty_dirs: Vec::new(),
        overflow_full_rescan: true,
    });
    let t4 = state.current_token();
    assert!(state.query_since(&t3).trivial_full_rescan);

    state.record_drain(&WatcherDrainResult {
        dirty_dirs: vec!["crates".into()],
        overflow_full_rescan: false,
    });
    let post_overflow = state.query_since(&t4);
    assert!(!post_overflow.trivial_full_rescan);
    assert_eq!(post_overflow.dirty_paths, vec!["crates/"]);
}

/// Asks from `token` on until no record has come for a while: the token then, and whether a
/// record ordered a rescan. The records of one change can come in more than one drain.
fn until_quiet(
    mut token: String,
    mut ask: impl FnMut(&str) -> FsMonitorResponse,
) -> (String, bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last_change = Instant::now();
    let mut has_rescan = false;
    while last_change.elapsed() < Duration::from_millis(200) {
        assert!(Instant::now() < deadline, "records come without an end");
        let resp = ask(&token);
        has_rescan |= resp.trivial_full_rescan;
        if resp.token != token {
            token = resp.token;
            last_change = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    (token, has_rescan)
}

#[test]
fn live_daemon_round_trip_status_mutation_query_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join("repo");
    let git_dir = wt.join(".git");
    fs::create_dir_all(wt.join("src")).unwrap();
    fs::create_dir_all(&git_dir).unwrap();
    fs::write(wt.join("src/lib.rs"), b"pub fn a() {}\n").unwrap();
    fs::write(wt.join("README.md"), b"initial\n").unwrap();

    assert!(matches!(
        probe_fsmonitor_status(&git_dir),
        FsMonitorStatus::NotRunning { .. }
    ));

    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let cfg = FsMonitorDaemonConfig {
        git_dir: git_dir.clone(),
        work_tree: wt.clone(),
        poll_interval_ms: 25,
    };
    let stop_bg = Arc::clone(&stop);
    let handle = std::thread::spawn(move || run_fsmonitor_daemon(cfg, stop_bg, Some(tx)));

    rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();

    // Status probe must report Running and diagnostic state file must exist.
    let status = probe_fsmonitor_status(&git_dir);
    assert!(matches!(status, FsMonitorStatus::Running { .. }));
    assert!(state_file_path(&git_dir).is_file());

    // Records of the files made above can still come.
    let quiet = |token: String| {
        until_quiet(token, |token| {
            query_fsmonitor_daemon(&git_dir, token).unwrap()
        })
    };
    quiet(String::new());

    // Initial query with empty token returns trivial full rescan and a valid token.
    let q0 = query_fsmonitor_daemon(&git_dir, "").unwrap();
    assert!(q0.trivial_full_rescan);
    assert!(q0.token.starts_with(FSMONITOR_TOKEN_PREFIX));

    // Idle query with current token returns empty delta.
    let q_idle = query_fsmonitor_daemon(&git_dir, &q0.token).unwrap();
    assert!(!q_idle.trivial_full_rescan);
    assert!(q_idle.dirty_paths.is_empty());

    let wait_for_dirty = |since_token: &str, expected: &str| -> FsMonitorResponse {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last = FsMonitorResponse {
            token: since_token.to_string(),
            dirty_paths: Vec::new(),
            trivial_full_rescan: false,
        };
        while Instant::now() < deadline {
            let resp = query_fsmonitor_daemon(&git_dir, since_token).unwrap();
            if resp.trivial_full_rescan || resp.dirty_paths.iter().any(|p| p == expected) {
                return resp;
            }
            last = resp;
            std::thread::sleep(Duration::from_millis(20));
        }
        last
    };

    // Mutate a file inside `src/` and verify incremental dirty path reporting.
    fs::write(wt.join("src/new_file.rs"), b"pub fn b() {}\n").unwrap();
    let q1 = wait_for_dirty(&q0.token, "src/");
    assert!(!q1.trivial_full_rescan);
    assert!(
        q1.dirty_paths.iter().any(|p| p == "src/"),
        "expected src/ in dirty_paths, got {:?}",
        q1.dirty_paths
    );

    let (token, has_rescan) = quiet(q1.token);
    assert!(!has_rescan, "a late record orders a rescan");

    // Mutate a file at worktree root and verify exact root file reporting.
    fs::write(wt.join("root_added.txt"), b"hello root\n").unwrap();
    let q2 = wait_for_dirty(&token, "root_added.txt");
    assert!(!q2.trivial_full_rescan);
    assert!(
        q2.dirty_paths.iter().any(|p| p == "root_added.txt"),
        "expected root_added.txt in dirty_paths, got {:?}",
        q2.dirty_paths
    );

    let (_, has_rescan) = quiet(q2.token);
    assert!(!has_rescan, "a late record orders a rescan");

    // Stop daemon via IPC and confirm clean shutdown & idempotent second stop.
    assert!(stop_fsmonitor_daemon(&git_dir).unwrap());
    handle.join().unwrap().unwrap();

    assert!(matches!(
        probe_fsmonitor_status(&git_dir),
        FsMonitorStatus::NotRunning { .. }
    ));
    assert!(!state_file_path(&git_dir).exists());
    assert!(!stop_fsmonitor_daemon(&git_dir).unwrap());
}

/// A daemon's state on a work tree with `src/lib.rs` and `README.md`.
fn context() -> (tempfile::TempDir, DaemonContext) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/lib.rs"), b"pub fn a() {}\n").unwrap();
    fs::write(dir.path().join("README.md"), b"initial\n").unwrap();
    let ctx = DaemonContext::new(dir.path().to_path_buf()).unwrap();
    (dir, ctx)
}

fn windows_drain(records: &[(u32, &str)]) -> Drained {
    let mut state = WindowsRdcwState::new();
    state.push_raw_buffer(&encode_file_notify_information(records));
    state.drain_with_root_names()
}

fn macos_drain(root: &Path, name: &str, flags: u32) -> Drained {
    let mut state = FsEventsState::new(root);
    state.push_event(&FsEventRecord {
        path: root.join(name).to_string_lossy().into_owned(),
        flags,
        event_id: 1,
    });
    state.drain_with_root_names()
}

/// What a client gets that asks after `drained` with the token from before it.
fn answer(ctx: &mut DaemonContext, (dirty_dirs, overflow, names): Drained) -> FsMonitorResponse {
    let token = ctx.state.current_token();
    let drain = WatcherDrainResult {
        dirty_dirs,
        overflow_full_rescan: overflow,
    };
    ctx.record_changes(&drain, &names);
    ctx.state.query_since(&token)
}

#[track_caller]
fn assert_paths(answer: &FsMonitorResponse, paths: &[&str]) {
    assert!(!answer.trivial_full_rescan, "a rescan of the whole tree");
    assert_eq!(answer.dirty_paths, paths);
}

#[test]
fn a_late_record_of_a_new_file_in_a_directory_names_the_directory() {
    let (dir, mut ctx) = context();
    fs::write(dir.path().join("src/new.rs"), b"pub fn b() {}\n").unwrap();
    // Windows tells of the new file and then of the directory, whose time changed.
    let first = windows_drain(&[(FILE_ACTION_ADDED, r"src\new.rs")]);
    assert_paths(&answer(&mut ctx, first), &["src/"]);
    let second = windows_drain(&[(FILE_ACTION_MODIFIED, "src")]);
    assert_paths(&answer(&mut ctx, second), &["src/"]);
    let is_dir = FSEVENT_FLAG_ITEM_MODIFIED | FSEVENT_FLAG_ITEM_IS_DIR;
    let second = macos_drain(dir.path(), "src", is_dir);
    assert_paths(&answer(&mut ctx, second), &["src/"]);
}

#[test]
fn a_late_record_of_a_file_in_the_root_names_the_file() {
    let (dir, mut ctx) = context();
    fs::write(dir.path().join("new.txt"), b"hello\n").unwrap();
    for action in [FILE_ACTION_ADDED, FILE_ACTION_MODIFIED] {
        let drained = windows_drain(&[(action, "new.txt")]);
        assert_paths(&answer(&mut ctx, drained), &["new.txt"]);
    }
    for flags in [FSEVENT_FLAG_ITEM_CREATED, FSEVENT_FLAG_ITEM_MODIFIED] {
        let drained = macos_drain(dir.path(), "new.txt", flags);
        assert_paths(&answer(&mut ctx, drained), &["new.txt"]);
    }
    // Beside another change it is not lost either: size and time of the file are as before.
    let both = windows_drain(&[
        (FILE_ACTION_MODIFIED, "new.txt"),
        (FILE_ACTION_MODIFIED, r"src\lib.rs"),
    ]);
    assert_paths(&answer(&mut ctx, both), &["new.txt", "src/"]);
}

#[test]
fn a_record_of_an_entry_that_is_gone_names_what_it_was() {
    let (dir, mut ctx) = context();
    fs::remove_file(dir.path().join("README.md")).unwrap();
    fs::rename(dir.path().join("src"), dir.path().join(".git")).unwrap();
    let gone = windows_drain(&[
        (FILE_ACTION_REMOVED, "README.md"),
        (FILE_ACTION_RENAMED_OLD_NAME, "src"),
        (FILE_ACTION_REMOVED, "came-and-went"),
    ]);
    let paths = ["README.md", "came-and-went", "src/"];
    assert_paths(&answer(&mut ctx, gone), &paths);

    // A file in the place of a directory: both names, or what was in the directory is missed.
    fs::create_dir(dir.path().join("place")).unwrap();
    let made = windows_drain(&[(FILE_ACTION_ADDED, "place")]);
    assert_paths(&answer(&mut ctx, made), &["place/"]);
    fs::remove_dir(dir.path().join("place")).unwrap();
    fs::write(dir.path().join("place"), b"a file\n").unwrap();
    let replaced = windows_drain(&[(FILE_ACTION_ADDED, "place")]);
    assert_paths(&answer(&mut ctx, replaced), &["place", "place/"]);
}

#[test]
fn a_change_of_the_root_that_cannot_be_named_orders_a_rescan() {
    let (_dir, mut ctx) = context();
    let unnamed = (vec![String::new()], false, BTreeSet::new());
    assert!(answer(&mut ctx, unnamed).trivial_full_rescan);
    // A name that leads to a file and is not the one that the root lists.
    let other = BTreeSet::from(["./README.md".to_string()]);
    let spelling = (vec![String::new()], false, other);
    assert!(answer(&mut ctx, spelling).trivial_full_rescan);
    let overflow = (vec![String::new()], true, BTreeSet::new());
    assert!(answer(&mut ctx, overflow).trivial_full_rescan);
}

#[test]
fn inotify_records_name_the_entries_of_the_root() {
    let (_dir, mut ctx) = context();
    // Any number is the root where the watcher has no inotify; on Linux it is the first one.
    let mut raw = encode_raw_inotify_event(1, INOTIFY_IN_CREATE, 0, Some("new.txt"));
    raw.extend(encode_raw_inotify_event(1, INOTIFY_IN_MODIFY, 0, None));
    raw.extend(encode_raw_inotify_event(
        1,
        INOTIFY_IN_MODIFY,
        0,
        Some(".git"),
    ));
    let drain = ctx.watcher.process_raw_inotify_bytes(&raw).unwrap();
    assert_eq!(drain.dirty_dirs, [""]);
    assert_eq!(ctx.watcher.root_names().len(), 1);
    assert!(ctx.watcher.root_names().contains("new.txt"));
    ctx.watcher.process_raw_inotify_bytes(&[]).unwrap();
    assert!(ctx.watcher.root_names().is_empty());
}

#[test]
fn a_file_that_is_written_across_two_drains_orders_no_rescan() {
    let (dir, mut ctx) = context();
    let ask = |ctx: &mut DaemonContext, token: &str| {
        ctx.drain_watcher();
        ctx.state.query_since(token)
    };
    let (start, _) = until_quiet(String::new(), |token| ask(&mut ctx, token));
    let mut file = fs::File::create(dir.path().join("new.txt")).unwrap();
    file.write_all(b"hello\n").unwrap();
    ctx.drain_watcher();
    // On Linux closing the file is a record of its own.
    drop(file);
    let deadline = Instant::now() + Duration::from_secs(20);
    while ctx.state.current_token() == start {
        assert!(Instant::now() < deadline, "no record comes");
        std::thread::sleep(Duration::from_millis(20));
        ctx.drain_watcher();
    }
    let (_, has_rescan) = until_quiet(start.clone(), |token| ask(&mut ctx, token));
    assert!(!has_rescan);
    assert_paths(&ctx.state.query_since(&start), &["new.txt"]);
}
