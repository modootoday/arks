//! Pure in-memory Miri undefined-behavior and alignment harnesses for `arks-vfs` (Gate G69).
//!
//! Exercises FUSE v7 wire framing, ONC-RPC XDR framing, Git `fsmonitor--daemon` pkt-line
//! and token-journal helpers, UTF-16LE `FILE_NOTIFY_INFORMATION` decoding, and native
//! `inotify` / `fanotify` / Windows RDCW event parsers strictly in memory (zero host
//! syscalls, zero `SystemTime::now()`, zero filesystem access) so `cargo miri test`
//! executes cleanly under full Miri isolation across Linux, macOS, and Windows.

use crate::fsmonitor::{
    FSMONITOR_TOKEN_PREFIX, FsMonitorRequest, FsMonitorResponse, FsMonitorState, PKT_FLUSH,
    decode_pkt_lines, decode_request, decode_response, decode_response_payload, encode_pkt_line,
    encode_request, encode_response, encode_response_payload,
};
use crate::watcher::{
    INOTIFY_IN_ATTRIB, INOTIFY_IN_CLOSE_WRITE, INOTIFY_IN_CREATE, INOTIFY_IN_DELETE,
    INOTIFY_IN_DELETE_SELF, INOTIFY_IN_IGNORED, INOTIFY_IN_ISDIR, INOTIFY_IN_MODIFY,
    INOTIFY_IN_MOVE_SELF, INOTIFY_IN_MOVED_FROM, INOTIFY_IN_MOVED_TO, INOTIFY_IN_Q_OVERFLOW,
    WatcherDrainResult, encode_raw_inotify_event, parse_inotify_events,
};
use crate::watcher_fanotify::{
    FAN_CLOSE_WRITE, FAN_CREATE, FAN_DELETE, FAN_EVENT_INFO_TYPE_DFID_NAME, FAN_EVENT_METADATA_LEN,
    FAN_MODIFY, FAN_MOVED_FROM, FAN_MOVED_TO, FAN_ONDIR, FAN_Q_OVERFLOW, FANOTIFY_METADATA_VERSION,
    encode_raw_fanotify_event, parse_fanotify_events, summarize_fanotify_events,
};
use crate::watcher_windows::{
    FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_ACTION_RENAMED_OLD_NAME, FileNotifyAction, WindowsRdcwState,
    encode_file_notify_information, parse_file_notify_information,
};
use std::collections::BTreeSet;

/// Copy `payload` into a scratch buffer shifted by `misalign` bytes to verify unaligned
/// slice parsing never triggers alignment UB or out-of-bounds reads under Miri.
fn with_unaligned_slice<F>(payload: &[u8], misalign: usize, f: F)
where
    F: FnOnce(&[u8]),
{
    let mut backing = vec![0xA5u8; misalign + payload.len() + 8];
    backing[misalign..misalign + payload.len()].copy_from_slice(payload);
    f(&backing[misalign..misalign + payload.len()]);
}

#[cfg(feature = "vfs")]
#[test]
fn miri_ub_fuse_v7_frame_marshaling_and_alignment() {
    use crate::error::VfsError;
    use crate::fuse_proto::{
        FUSE_ACCESS, FUSE_CREATE, FUSE_DO_READDIRPLUS, FUSE_EACCES, FUSE_EEXIST, FUSE_EINVAL,
        FUSE_EIO, FUSE_EISDIR, FUSE_ENODATA, FUSE_ENOENT, FUSE_ENOSYS, FUSE_ENOTDIR,
        FUSE_ENOTEMPTY, FUSE_ENXIO, FUSE_EOPNOTSUPP, FUSE_ERANGE, FUSE_FALLOCATE, FUSE_FLUSH,
        FUSE_FORGET, FUSE_FSYNC, FUSE_GETATTR, FUSE_GETXATTR, FUSE_INIT, FUSE_INIT_EXT,
        FUSE_KERNEL_MINOR_VERSION, FUSE_KERNEL_VERSION, FUSE_LISTXATTR, FUSE_LOOKUP, FUSE_LSEEK,
        FUSE_MKDIR, FUSE_OPEN, FUSE_PASSTHROUGH_FLAG2, FUSE_READ, FUSE_READDIR, FUSE_READDIRPLUS,
        FUSE_READLINK, FUSE_RELEASE, FUSE_RENAME, FUSE_RMDIR, FUSE_SETATTR, FUSE_STATFS,
        FUSE_SYMLINK, FUSE_UNLINK, FUSE_WRITE, FuseInHeader, FuseInitNegotiation, FuseOutHeader,
        MAX_FUSE_FRAME_BYTES, PassthroughBackingTable, ioctl_backing_close, ioctl_backing_open,
    };
    use crate::nfs_v3::{MAX_RPC_RECORD_BYTES, XdrDecoder, XdrEncoder};

    let all_opcodes = [
        FUSE_LOOKUP,
        FUSE_FORGET,
        FUSE_GETATTR,
        FUSE_SETATTR,
        FUSE_READLINK,
        FUSE_SYMLINK,
        FUSE_MKDIR,
        FUSE_UNLINK,
        FUSE_RMDIR,
        FUSE_RENAME,
        FUSE_OPEN,
        FUSE_READ,
        FUSE_WRITE,
        FUSE_STATFS,
        FUSE_RELEASE,
        FUSE_FSYNC,
        FUSE_GETXATTR,
        FUSE_LISTXATTR,
        FUSE_FLUSH,
        FUSE_INIT,
        FUSE_READDIR,
        FUSE_ACCESS,
        FUSE_CREATE,
        FUSE_FALLOCATE,
        FUSE_READDIRPLUS,
        FUSE_LSEEK,
        0,
        u32::MAX,
    ];

    for (idx, &opcode) in all_opcodes.iter().enumerate() {
        let len_boundary = match idx % 3 {
            0 => FuseInHeader::SIZE as u32,
            1 => MAX_FUSE_FRAME_BYTES as u32,
            _ => u32::MAX,
        };
        let hdr = FuseInHeader {
            len: len_boundary,
            opcode,
            unique: 0x0102_0304_0506_0708u64.wrapping_add(idx as u64),
            nodeid: (idx as u64).wrapping_mul(17).wrapping_add(1),
            uid: 1000 + idx as u32,
            gid: 2000 + idx as u32,
            pid: 3000 + idx as u32,
            padding: 0xDEAD_BEEF,
        };
        let encoded = hdr.encode();
        for misalign in 0..8usize {
            with_unaligned_slice(&encoded, misalign, |slice| {
                let decoded = FuseInHeader::decode(slice);
                assert_eq!(decoded.ok(), Some(hdr));
            });
        }
    }

    // Truncated FuseInHeader slices of every length 0..40 must fail closed.
    let full_in = [0x42u8; FuseInHeader::SIZE];
    for trunc in 0..FuseInHeader::SIZE {
        assert!(FuseInHeader::decode(&full_in[..trunc]).is_err());
    }

    // Exercise all Linux errno encodings + extreme error bounds across misaligned slices.
    let errnos = [
        0,
        FUSE_ENOENT,
        FUSE_EIO,
        FUSE_ENXIO,
        FUSE_EACCES,
        FUSE_EEXIST,
        FUSE_ENOTDIR,
        FUSE_EISDIR,
        FUSE_EINVAL,
        FUSE_ERANGE,
        FUSE_ENOSYS,
        FUSE_ENOTEMPTY,
        FUSE_ENODATA,
        FUSE_EOPNOTSUPP,
        i32::MIN,
        i32::MAX,
    ];
    for (idx, &error) in errnos.iter().enumerate() {
        let out_hdr = FuseOutHeader {
            len: (FuseOutHeader::SIZE + idx * 8) as u32,
            error,
            unique: u64::MAX - idx as u64,
        };
        let encoded = out_hdr.encode();
        for misalign in 0..8usize {
            with_unaligned_slice(&encoded, misalign, |slice| {
                let decoded = FuseOutHeader::decode(slice);
                assert_eq!(decoded.ok(), Some(out_hdr));
            });
        }
    }
    let full_out = [0x11u8; FuseOutHeader::SIZE];
    for trunc in 0..FuseOutHeader::SIZE {
        assert!(FuseOutHeader::decode(&full_out[..trunc]).is_err());
    }

    // Exercise FUSE_INIT negotiation across truncated inputs and capability flag combinations.
    for body_len in 0..=24usize {
        let mut init_in = vec![0u8; body_len];
        if body_len >= 4 {
            init_in[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
        }
        if body_len >= 8 {
            init_in[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
        }
        if body_len >= 12 {
            init_in[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        }
        if body_len >= 16 {
            let flags = FUSE_DO_READDIRPLUS | FUSE_INIT_EXT;
            init_in[12..16].copy_from_slice(&flags.to_le_bytes());
        }
        if body_len >= 20 {
            init_in[16..20].copy_from_slice(&FUSE_PASSTHROUGH_FLAG2.to_le_bytes());
        }
        let negotiated = FuseInitNegotiation::negotiate(&init_in);
        assert_eq!(negotiated.major, FUSE_KERNEL_VERSION);
        assert_eq!(negotiated.minor, FUSE_KERNEL_MINOR_VERSION);
        assert!(negotiated.max_readahead <= 131_072);
        let wire = negotiated.encode();
        for misalign in 0..8usize {
            with_unaligned_slice(&wire, misalign, |slice| {
                let decoded = FuseInitNegotiation::decode(slice);
                assert_eq!(decoded.ok(), Some(negotiated));
            });
        }
    }
    let short_init = [0u8; FuseInitNegotiation::WIRE_SIZE];
    for trunc in 0..FuseInitNegotiation::WIRE_SIZE {
        assert!(FuseInitNegotiation::decode(&short_init[..trunc]).is_err());
    }

    // Exercise PassthroughBackingTable pure in-memory bookkeeping and invalid-arg guards.
    let mut table = PassthroughBackingTable::new();
    assert!(table.is_empty());
    let id1 = table.register_backing("alpha/blob.bin");
    let id2 = table.register_backing("beta/blob.bin");
    assert_ne!(id1, id2);
    assert_eq!(table.len(), 2);
    assert!(table.lookup_backing(id1).is_some());
    assert!(table.register_backing_with_id(0, "bad").is_err());
    assert!(table.register_backing_with_id(99, "explicit").is_ok());
    assert!(table.unregister_backing(99).is_some());
    assert!(table.unregister_backing(id1).is_some());
    assert!(table.unregister_backing(id2).is_some());
    assert!(table.is_empty());

    // Negative fd / zero backing_id fail closed before any OS ioctl syscall.
    assert!(matches!(
        ioctl_backing_open(-1, 0),
        Err(VfsError::InvalidArgument(_))
    ));
    assert!(matches!(
        ioctl_backing_open(0, -1),
        Err(VfsError::InvalidArgument(_))
    ));
    assert!(matches!(
        ioctl_backing_close(-1, 1),
        Err(VfsError::InvalidArgument(_))
    ));
    assert!(matches!(
        ioctl_backing_close(0, 0),
        Err(VfsError::InvalidArgument(_))
    ));

    // Exercise RFC 4506 XDR encoder/decoder padding and alignment across 0..=7 byte payloads.
    for payload_len in 0..=7usize {
        let sample: Vec<u8> = (0..payload_len)
            .map(|b| (b as u8).wrapping_mul(37))
            .collect();
        let mut enc = XdrEncoder::new();
        enc.push_u32(0x1234_5678);
        enc.push_u64(0x0102_0304_0506_0708);
        enc.push_bool(payload_len % 2 == 1);
        enc.push_opaque(&sample);
        enc.push_string("arks/vfs");
        enc.push_fh(42);
        let wire = enc.into_bytes();
        assert_eq!(wire.len() % 4, 0);

        for misalign in 0..4usize {
            with_unaligned_slice(&wire, misalign, |slice| {
                let mut dec = XdrDecoder::new(slice);
                assert_eq!(dec.read_u32().ok(), Some(0x1234_5678));
                assert_eq!(dec.read_u64().ok(), Some(0x0102_0304_0506_0708));
                assert_eq!(dec.read_bool().ok(), Some(payload_len % 2 == 1));
                assert_eq!(dec.read_opaque().ok(), Some(sample.as_slice()));
                assert_eq!(dec.read_string().ok().as_deref(), Some("arks/vfs"));
                assert_eq!(dec.read_fh().ok(), Some(Some(42)));
                assert_eq!(dec.remaining(), 0);
            });
        }
    }

    // Oversized XDR opaque length must fail closed without OOB allocation.
    let mut bad_xdr = XdrEncoder::new();
    bad_xdr.push_u32((MAX_RPC_RECORD_BYTES as u32).saturating_add(4));
    let bad_bytes = bad_xdr.into_bytes();
    let mut bad_dec = XdrDecoder::new(&bad_bytes);
    assert!(bad_dec.read_opaque().is_err());
}

#[test]
fn miri_ub_fsmonitor_pktline_and_utf16_path_helpers() {
    // 1. Pkt-line framing round-trips, special control packets, misalignment, and truncation.
    let empty_pkt = encode_pkt_line(&[]);
    assert_eq!(empty_pkt, b"0004");
    assert_eq!(decode_pkt_lines(&empty_pkt).ok(), Some(vec![Vec::new()]));

    let mut multi = Vec::new();
    multi.extend_from_slice(&encode_pkt_line(b"builtin:7:1\0src/lib.rs\0"));
    multi.extend_from_slice(b"0001"); // delim-pkt
    multi.extend_from_slice(&encode_pkt_line(b"docs/guide.md\0"));
    multi.extend_from_slice(b"0002"); // response-end-pkt
    multi.extend_from_slice(PKT_FLUSH);
    for misalign in 0..8usize {
        with_unaligned_slice(&multi, misalign, |slice| {
            let decoded = decode_pkt_lines(slice);
            assert_eq!(
                decoded.ok(),
                Some(vec![
                    b"builtin:7:1\0src/lib.rs\0".to_vec(),
                    b"docs/guide.md\0".to_vec(),
                ])
            );
        });
    }

    // Invalid hex, invalid lengths (0003, fff1, ffff), and truncated pkt-line prefixes.
    for bad in [
        &b"000"[..],
        &b"zzzz"[..],
        &b"0003"[..],
        &b"fff1"[..],
        &b"ffff"[..],
        &b"0008abc"[..],
    ] {
        assert!(decode_pkt_lines(bad).is_err());
    }

    // 2. Request & response IPC codecs (including malformed UTF-8 and trivial full rescan).
    let requests = [
        FsMonitorRequest::Query {
            token: format!("{FSMONITOR_TOKEN_PREFIX}7:0"),
        },
        FsMonitorRequest::Quit,
        FsMonitorRequest::Health,
    ];
    for req in &requests {
        let wire = encode_request(req);
        let lines = decode_pkt_lines(&wire);
        assert!(lines.is_ok());
        if let Ok(chunks) = lines {
            let joined: Vec<u8> = chunks.into_iter().flatten().collect();
            assert_eq!(decode_request(&joined), *req);
        }
    }
    assert_eq!(
        decode_request(b"command=quit\r\n\0"),
        FsMonitorRequest::Quit
    );
    assert_eq!(
        decode_request(b"command=health\n"),
        FsMonitorRequest::Health
    );
    assert_eq!(
        decode_request(b"flush\0"),
        FsMonitorRequest::Query {
            token: String::new()
        }
    );
    assert_eq!(
        decode_request(&[0xFF, 0xFE, 0x00]),
        FsMonitorRequest::Query {
            token: String::new()
        }
    );

    let resp = FsMonitorResponse {
        token: format!("{FSMONITOR_TOKEN_PREFIX}7:2"),
        dirty_paths: vec!["src/a.rs".to_string(), "crates/arks/".to_string()],
        trivial_full_rescan: false,
    };
    let resp_wire = encode_response(&resp);
    for misalign in 0..4usize {
        with_unaligned_slice(&resp_wire, misalign, |slice| {
            assert_eq!(decode_response(slice).ok(), Some(resp.clone()));
        });
    }
    let trivial = FsMonitorResponse {
        token: format!("{FSMONITOR_TOKEN_PREFIX}7:3"),
        dirty_paths: Vec::new(),
        trivial_full_rescan: true,
    };
    let trivial_payload = encode_response_payload(&trivial);
    assert_eq!(
        decode_response_payload(&trivial_payload).ok(),
        Some(trivial)
    );
    assert!(decode_response_payload(b"missing-nul-terminator").is_err());
    assert!(decode_response_payload(&[0xFF, 0xFE, 0x00, b'a', 0x00]).is_err());

    // 3. Deterministic FsMonitorState with explicit epoch (zero SystemTime syscalls).
    let mut state = FsMonitorState::with_epoch_and_capacity(7, 2);
    let t0 = state.current_token();
    assert_eq!(FsMonitorState::parse_token(&t0), Some((7, 0)));
    state.record_paths(vec![r"\src\one.rs".to_string()], false);
    let t1 = state.current_token();
    state.record_drain(&WatcherDrainResult {
        dirty_dirs: vec!["crates/arks-vfs".to_string()],
        overflow_full_rescan: false,
    });
    let q_inc = state.query_since(&t0);
    assert!(!q_inc.trivial_full_rescan);
    assert_eq!(
        q_inc.dirty_paths,
        vec!["crates/arks-vfs/".to_string(), "src/one.rs".to_string()]
    );
    // Evict seq 1 by pushing seq 3; querying t0 must fall back to full rescan.
    state.record_paths(vec!["README.md".to_string()], false);
    assert!(state.query_since(&t0).trivial_full_rescan);
    assert!(!state.query_since(&t1).trivial_full_rescan);
    assert!(state.query_since("builtin:999:0").trivial_full_rescan);
    assert!(state.query_since("invalid").trivial_full_rescan);

    // 4. UTF-16LE path normalization, supplementary codepoints, odd byte lengths, and surrogates.
    let utf16_records = [
        (FILE_ACTION_ADDED, r"src\nested\alpha.rs"),
        (FILE_ACTION_MODIFIED, "dir\\rocket_\u{1F680}.txt"),
        (FILE_ACTION_RENAMED_OLD_NAME, r".\keep\old.rs"),
        (FILE_ACTION_RENAMED_NEW_NAME, r"keep\\new.rs"),
    ];
    let encoded_notify = encode_file_notify_information(&utf16_records);
    for misalign in 0..8usize {
        with_unaligned_slice(&encoded_notify, misalign, |slice| {
            let parsed = parse_file_notify_information(slice);
            assert_eq!(parsed.len(), 4);
            assert_eq!(parsed[0].action, FileNotifyAction::Added);
            assert_eq!(parsed[0].rel_path, "src/nested/alpha.rs");
            assert_eq!(parsed[1].rel_path, "dir/rocket_\u{1F680}.txt");
            assert_eq!(parsed[2].rel_path, "keep/old.rs");
            assert_eq!(parsed[3].rel_path, "keep/new.rs");
        });
    }

    // Craft an odd-byte-length UTF-16LE record containing an unpaired high surrogate (0xD800)
    // followed by a trailing stray byte so `as_chunks::<2>()` remainder handling is audited.
    let mut odd_surrogate = Vec::new();
    odd_surrogate.extend_from_slice(&0u32.to_le_bytes()); // NextEntryOffset = 0
    odd_surrogate.extend_from_slice(&FILE_ACTION_MODIFIED.to_le_bytes());
    odd_surrogate.extend_from_slice(&5u32.to_le_bytes()); // odd FileNameLength = 5 bytes
    odd_surrogate.extend_from_slice(&0xD800u16.to_le_bytes()); // unpaired surrogate
    odd_surrogate.extend_from_slice(&u16::from(b'x').to_le_bytes());
    odd_surrogate.push(0xFF); // stray odd byte
    for misalign in 0..4usize {
        with_unaligned_slice(&odd_surrogate, misalign, |slice| {
            let parsed = parse_file_notify_information(slice);
            assert_eq!(parsed.len(), 1);
            assert_eq!(parsed[0].action, FileNotifyAction::Modified);
            assert!(parsed[0].rel_path.contains('\u{FFFD}'));
            assert!(parsed[0].rel_path.ends_with('x'));
        });
    }
}

#[test]
fn miri_ub_watcher_event_record_parsing() {
    // 1. Linux inotify raw record encoding/parsing across misaligned slices and truncations.
    let mut inotify_buf = Vec::new();
    let masks = [
        INOTIFY_IN_MODIFY,
        INOTIFY_IN_ATTRIB,
        INOTIFY_IN_CLOSE_WRITE,
        INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR,
        INOTIFY_IN_DELETE,
        INOTIFY_IN_MOVED_FROM,
        INOTIFY_IN_MOVED_TO,
        INOTIFY_IN_DELETE_SELF,
        INOTIFY_IN_MOVE_SELF,
        INOTIFY_IN_IGNORED,
        INOTIFY_IN_Q_OVERFLOW,
    ];
    for (idx, &mask) in masks.iter().enumerate() {
        let name = if idx % 2 == 0 {
            Some("sub_dir_entry")
        } else {
            None
        };
        inotify_buf.extend_from_slice(&encode_raw_inotify_event(
            idx as i32 + 1,
            mask,
            idx as u32 * 7,
            name,
        ));
    }
    for misalign in 0..8usize {
        with_unaligned_slice(&inotify_buf, misalign, |slice| {
            let parsed = parse_inotify_events(slice);
            assert_eq!(parsed.len(), masks.len());
            assert_eq!(parsed[0].name, "sub_dir_entry");
            assert_eq!(parsed[1].name, "");
        });
    }
    for trunc in 0..inotify_buf.len().min(48) {
        let _ = parse_inotify_events(&inotify_buf[..trunc]);
    }
    // Overflowing `name_len = u32::MAX` must terminate safely with 0 events.
    let mut oob_inotify = Vec::new();
    oob_inotify.extend_from_slice(&1i32.to_ne_bytes());
    oob_inotify.extend_from_slice(&INOTIFY_IN_CREATE.to_ne_bytes());
    oob_inotify.extend_from_slice(&0u32.to_ne_bytes());
    oob_inotify.extend_from_slice(&u32::MAX.to_ne_bytes());
    assert!(parse_inotify_events(&oob_inotify).is_empty());

    // 2. Linux fanotify raw record parsing + summary across misaligned slices & corrupt headers.
    let mut fan_buf = Vec::new();
    fan_buf.extend_from_slice(&encode_raw_fanotify_event(
        FAN_CREATE | FAN_ONDIR,
        101,
        Some("new_subdir"),
    ));
    fan_buf.extend_from_slice(&encode_raw_fanotify_event(
        FAN_MODIFY | FAN_CLOSE_WRITE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO,
        102,
        Some("changed.rs"),
    ));
    fan_buf.extend_from_slice(&encode_raw_fanotify_event(FAN_Q_OVERFLOW, 0, None));
    for misalign in 0..8usize {
        with_unaligned_slice(&fan_buf, misalign, |slice| {
            let parsed = parse_fanotify_events(slice);
            assert_eq!(parsed.len(), 3);
            assert_eq!(parsed[0].file_name.as_deref(), Some("new_subdir"));
            assert_eq!(parsed[1].file_name.as_deref(), Some("changed.rs"));
            assert!(parsed[2].is_overflow);

            let mut watched = BTreeSet::new();
            watched.insert("src".to_string());
            let drain = summarize_fanotify_events(&parsed[..2], &watched);
            assert!(!drain.overflow_full_rescan);
            assert!(drain.dirty_dirs.iter().any(|d| d == "new_subdir"));
            let drain_ovf = summarize_fanotify_events(&parsed, &watched);
            assert!(drain_ovf.overflow_full_rescan);
        });
    }
    for trunc in 0..fan_buf.len().min(64) {
        let _ = parse_fanotify_events(&fan_buf[..trunc]);
    }

    // Corrupt fanotify headers: wrong version, undersized metadata_len, event_len < metadata_len,
    // undersized info_len, and overflowing DFID_NAME `handle_bytes = u32::MAX`.
    let mut bad_vers = encode_raw_fanotify_event(FAN_MODIFY, 1, None);
    bad_vers[4] = FANOTIFY_METADATA_VERSION.wrapping_add(1);
    assert!(parse_fanotify_events(&bad_vers).is_empty());

    let mut bad_meta = encode_raw_fanotify_event(FAN_MODIFY, 1, None);
    bad_meta[6..8].copy_from_slice(&((FAN_EVENT_METADATA_LEN - 4) as u16).to_ne_bytes());
    assert!(parse_fanotify_events(&bad_meta).is_empty());

    let mut bad_handle = encode_raw_fanotify_event(FAN_CREATE, 2, Some("x"));
    // Patch `handle_bytes` at offset FAN_EVENT_METADATA_LEN + 12 to u32::MAX.
    let hb_off = FAN_EVENT_METADATA_LEN + 12;
    assert_eq!(
        bad_handle[FAN_EVENT_METADATA_LEN],
        FAN_EVENT_INFO_TYPE_DFID_NAME
    );
    bad_handle[hb_off..hb_off + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
    let parsed_bad_handle = parse_fanotify_events(&bad_handle);
    assert_eq!(parsed_bad_handle.len(), 1);
    assert_eq!(parsed_bad_handle[0].file_name, None);

    // 3. Windows FILE_NOTIFY_INFORMATION record parser & WindowsRdcwState overflow/filtering.
    let win_buf = encode_file_notify_information(&[
        (FILE_ACTION_ADDED, r"src\lib.rs"),
        (FILE_ACTION_REMOVED, r".git\index.lock"),
        (FILE_ACTION_MODIFIED, r"crates\arks\main.rs"),
        (999, r"ignored\unknown_action.rs"),
    ]);
    for misalign in 0..8usize {
        with_unaligned_slice(&win_buf, misalign, |slice| {
            let mut rdcw = WindowsRdcwState::new();
            rdcw.push_raw_buffer(slice);
            let (dirty, overflow) = rdcw.drain();
            assert!(!overflow);
            assert_eq!(dirty, vec!["crates/arks".to_string(), "src".to_string()]);

            rdcw.mark_overflow();
            let (ovf_dirty, ovf) = rdcw.drain();
            assert!(ovf);
            assert_eq!(ovf_dirty, vec![String::new()]);
        });
    }
    for trunc in 0..win_buf.len() {
        let _ = parse_file_notify_information(&win_buf[..trunc]);
    }
    // Overflowing `name_byte_len = u32::MAX` and `next_entry_offset = u32::MAX` fail closed.
    let mut oob_win = Vec::new();
    oob_win.extend_from_slice(&u32::MAX.to_le_bytes());
    oob_win.extend_from_slice(&FILE_ACTION_ADDED.to_le_bytes());
    oob_win.extend_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_file_notify_information(&oob_win).is_empty());
}
