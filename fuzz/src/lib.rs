//! Isolated panic-free, OOM-bounded fuzz harnesses for `arks` security-critical
//! binary and textual parsers (Gate `G69`).
//!
//! All eight entrypoints execute strictly in-memory or against a read-only
//! process-local temp fixture (zero network sockets, zero `/dev/fuse` opens,
//! zero external `git`/`gh` subprocesses) and enforce hard input/expansion caps
//! so adversarial corpora cannot trigger panics or OOM aborts.

#![forbid(unsafe_code)]

use arks_hash::ObjectFormat;
use arks_index::{CacheTree, Index};
use arks_kinetic::{
    ChangeUid, DirstateV2, DirstateV2View, KineticDag, KineticDagView, extract_change_id_trailer,
};
use arks_object::{
    Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode, apply_hunks,
    parse_mailbox, parse_patch, parse_unified_diff, zlib_decompress,
};
use arks_oid::{Oid, OidKind};
use arks_pack::{
    DecodedPack, DeltaIndex, MultiPackIndex, PackBitmap, PackIndex, PackWriter, RevIndexView,
    create_delta, decode_ewah_at, parse_bundle,
};
use arks_protocol::{
    decode_kinetic_v1_args, decode_kinetic_v1_response, decode_packet, decode_packets,
    decode_text_line, parse_capabilities, parse_kinetic_v1_capability,
    parse_v1_advertisement_payload, parse_v2_capability_advertisement, parse_v2_fetch_sections,
    parse_v2_ls_refs_response, parse_v2_object_info_response,
};
use arks_repo::Repository;
use arks_revset::{
    PureRevsetGraph, PureRevsetNode, evaluate_pure_expr, match_glob_path, matches_fileset,
    optimize, parse_fileset, parse_revset,
};
use arks_server::ssh_pq_crypto::{
    OpenSshAes256Gcm, derive_ssh_key_sha256, encode_ssh_mpint_unsigned, encode_ssh_string,
    parse_ecdsa_p256_public_blob, parse_sk_ecdsa_p256_public_blob, parse_sk_ed25519_public_blob,
    server_reply_mlkem768x25519, verify_openssh_user_cert, verify_sk_ecdsa_p256_signature,
    verify_sk_ed25519_signature, verify_ssh_user_key_signature, verify_standard_ssh_signature,
};
use arks_server::sshsig::{split_commit_gpgsig, verify_commit_sshsig};
use arks_server::web_ui::store::ForgeStore;
use arks_store::ObjectStore;
use arks_vfs::{
    FuseInHeader, FuseInitNegotiation, FuseOutHeader, VirtualTreeFs, dispatch_fuse_frame,
    dispatch_rpc_call, fsmonitor, parse_fanotify_events, parse_file_notify_information,
    serve_fuse_stream,
};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Hard per-input byte cap for all fuzz targets (64 KiB).
pub const MAX_FUZZ_INPUT_BYTES: usize = 65_536;

/// Upper bound on reconstructed delta target length when exercising `apply_delta`
/// through `DecodedPack::decode` (prevents unbounded `Vec::with_capacity` aborts).
const MAX_DELTA_RESULT_BYTES: u64 = 1024 * 1024;

/// Maximum input bytes fed directly into `arks_object::zlib_decompress`.
/// Per RFC 1951, the theoretical maximum DEFLATE expansion ratio is 1032:1,
/// so 512 compressed bytes cannot expand beyond ~528 KiB.
const MAX_ZLIB_FUZZ_INPUT_BYTES: usize = 512;

/// Maximum direct `CacheTree::decode` input bytes to keep recursive descent stack-safe.
const MAX_CACHE_TREE_DIRECT_BYTES: usize = 2_048;

/// Fuzz target callback signature.
pub type FuzzTargetFn = fn(&[u8]);

/// All 8 fuzz targets exposed by `arks-fuzz`.
pub const ALL_TARGETS: &[(&str, FuzzTargetFn)] = &[
    ("pack_delta_decode", fuzz_pack_delta_decode),
    ("index_sdir_parse", fuzz_index_sdir_parse),
    ("protocol_v2_pktline", fuzz_protocol_v2_pktline),
    ("ssh_packet_kex", fuzz_ssh_packet_kex),
    ("revset_fileset_parse", fuzz_revset_fileset_parse),
    ("kdag_dirstate_bin", fuzz_kdag_dirstate_bin),
    ("fuse_v7_frame", fuzz_fuse_v7_frame),
    ("git_object_parse", fuzz_git_object_parse),
];

/// Read a 7-bit little-endian varint from a `gitformat-pack` delta header.
fn peek_delta_varint(data: &[u8], idx: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let &b = data.get(*idx)?;
        *idx += 1;
        if shift >= 64 {
            return None;
        }
        let add = u64::from(b & 0x7f).checked_shl(shift)?;
        val = val.checked_add(add)?;
        if b & 0x80 == 0 {
            return Some(val);
        }
        shift = shift.checked_add(7)?;
    }
}

/// Inspect the `(base_size, result_size)` header of a raw `gitformat-pack` delta.
fn peek_delta_sizes(delta: &[u8]) -> Option<(u64, u64)> {
    let mut i = 0usize;
    let base_size = peek_delta_varint(delta, &mut i)?;
    let result_size = peek_delta_varint(delta, &mut i)?;
    Some((base_size, result_size))
}

/// Inspect the first entry's declared uncompressed size in a raw `PACK` v2 buffer
/// to prevent huge virtual pre-allocations on adversarially mutated entry headers.
fn pack_first_entry_declared_bounded(data: &[u8]) -> bool {
    if data.len() < 13 || &data[..4] != b"PACK" {
        return true;
    }
    let b0 = data[12];
    let mut size = u64::from(b0 & 0x0f);
    let mut shift = 4u32;
    let mut idx = 13usize;
    let mut cont = b0 & 0x80 != 0;
    while cont {
        let Some(&b) = data.get(idx) else {
            return true;
        };
        idx += 1;
        if shift >= 64 {
            return true;
        }
        let Some(add) = u64::from(b & 0x7f).checked_shl(shift) else {
            return true;
        };
        let Some(next) = size.checked_add(add) else {
            return true;
        };
        size = next;
        if size > MAX_DELTA_RESULT_BYTES {
            return false;
        }
        cont = b & 0x80 != 0;
        if cont {
            let Some(next_shift) = shift.checked_add(7) else {
                return true;
            };
            shift = next_shift;
        }
    }
    size <= MAX_DELTA_RESULT_BYTES
}

/// Target 1: `arks-pack` packfile, delta instruction apply/encode, `.idx`, `MIDX`,
/// `.rev`, `.bitmap`/EWAH, and bundle v2 parsers.
pub fn fuzz_pack_delta_decode(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    // Exercise raw packfile and pack-sidecar binary decoders directly.
    if pack_first_entry_declared_bounded(data) {
        let _ = DecodedPack::decode(data, ObjectFormat::Sha1);
        let _ = DecodedPack::decode(data, ObjectFormat::Sha256);
    }
    let _ = PackIndex::decode(data, ObjectFormat::Sha1);
    let _ = PackIndex::decode(data, ObjectFormat::Sha256);
    let _ = MultiPackIndex::from_bytes(data.to_vec(), ObjectFormat::Sha1);
    let _ = RevIndexView::from_bytes(data.to_vec(), ObjectFormat::Sha1);
    let _ = PackBitmap::from_bytes(data.to_vec(), ObjectFormat::Sha1, 1024);
    let _ = decode_ewah_at(data, 0, MAX_FUZZ_INPUT_BYTES);
    let _ = parse_bundle(data);

    // Split `data` into `(base, delta)` using a 2-byte LE base length prefix.
    if data.len() < 2 {
        return;
    }
    let raw_base_len = usize::from(u16::from_le_bytes([data[0], data[1]]));
    let rest = &data[2..];
    let base_len = raw_base_len.min(rest.len());
    let (base, delta) = rest.split_at(base_len);

    // Exercise delta block indexing and delta encoding.
    if let Some(idx) = DeltaIndex::build(base) {
        let _ = idx.create_delta(delta, MAX_FUZZ_INPUT_BYTES);
    }
    let encoded_roundtrip = create_delta(base, delta, MAX_FUZZ_INPUT_BYTES);

    // Feed arbitrary `(base, delta)` through `PackWriter` + `DecodedPack::decode`
    // to exercise `arks_pack`'s internal `apply_delta` instruction decoder.
    let delta_result_safe = match peek_delta_sizes(delta) {
        Some((base_sz, res_sz)) if base_sz == base.len() as u64 => res_sz <= MAX_DELTA_RESULT_BYTES,
        _ => true,
    };

    if delta_result_safe
        && let Ok(base_oid) = RawObject::new(ObjectKind::Blob, base).oid(ObjectFormat::Sha1)
        && let Ok(placeholder_oid) = Oid::from_bytes(OidKind::Sha1, &[0x5au8; 20])
    {
        let mut pw = PackWriter::new(ObjectFormat::Sha1, 2, Some(1));
        if pw.add_full(base_oid, ObjectKind::Blob, base).is_ok()
            && pw.add_ofs_delta(placeholder_oid, &base_oid, delta).is_ok()
        {
            let written = pw.finish();
            let _ = DecodedPack::decode(&written.pack, ObjectFormat::Sha1);
        }

        // Also round-trip a valid encoder-produced delta when one was emitted.
        if let Some(valid_delta) = encoded_roundtrip {
            let mut pw_rt = PackWriter::new(ObjectFormat::Sha1, 2, Some(1));
            if pw_rt.add_full(base_oid, ObjectKind::Blob, base).is_ok()
                && pw_rt
                    .add_ofs_delta(placeholder_oid, &base_oid, &valid_delta)
                    .is_ok()
            {
                let written = pw_rt.finish();
                let _ = DecodedPack::decode(&written.pack, ObjectFormat::Sha1);
            }
        }
    }
}

/// Target 2: `arks-index` v2/v3/v4 binary index reader (SHA-1 & SHA-256), `sdir`
/// sparse-directory marker validation, `TREE` cache-tree, `REUC`, and `UNTR` extensions.
pub fn fuzz_index_sdir_parse(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    // Guard against adversarial `DIRC` entry counts exceeding the total buffer length
    // before invoking `Index::read` (each entry occupies >= 64 bytes on disk).
    let header_count_bounded = if data.len() >= 12 && &data[..4] == b"DIRC" {
        let count = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
        count <= data.len()
    } else {
        true
    };

    if header_count_bounded {
        for kind in [OidKind::Sha1, OidKind::Sha256] {
            if let Ok(index) = Index::read(data, kind) {
                let _ = index.is_sparse();
                let _ = index.has_sparse_dirs();
                let _ = index.cache_tree(kind);
                let _ = index.write(kind);
            }
        }
    }

    // Exercise `TREE` cache-tree recursive decoder directly on bounded payloads.
    if data.len() <= MAX_CACHE_TREE_DIRECT_BYTES {
        let _ = CacheTree::decode(data, OidKind::Sha1);
        let _ = CacheTree::decode(data, OidKind::Sha256);
    }
}

/// Target 3: `arks-protocol` pkt-line framing, Protocol v2 capability advertisements,
/// `ls-refs`, `object-info`, `fetch` section demux, and `arks-kinetic-v1` framing.
pub fn fuzz_protocol_v2_pktline(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    let _ = decode_packet(data);
    let _ = decode_packets(data);
    let _ = decode_text_line(data);
    let _ = parse_v1_advertisement_payload(data);

    if let Ok((caps, _consumed)) = parse_v2_capability_advertisement(data) {
        let _ = parse_kinetic_v1_capability(&caps);
    }
    let _ = parse_v2_ls_refs_response(data);
    let _ = parse_v2_object_info_response(data);
    let _ = parse_v2_fetch_sections(data);

    if let Ok(lines) = decode_kinetic_v1_response(data) {
        let _ = decode_kinetic_v1_args(&lines);
    }

    if let Ok(text) = std::str::from_utf8(data) {
        let _ = parse_capabilities(text);
    }
}

/// Target 4: `arks-server` SSH public-key wire blobs (FIDO2 SK & ECDSA P-256),
/// OpenSSH v01 certificate parser, ML-KEM-768 + X25519 hybrid KEX input validation,
/// OpenSSH `aes256-gcm` AEAD packet framing, and `SSHSIG` commit signature armor.
pub fn fuzz_ssh_packet_kex(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    // Public-key wire blob decoders (FIDO2 security keys & standard ECDSA P-256).
    let _ = parse_sk_ed25519_public_blob(data);
    let _ = parse_sk_ecdsa_p256_public_blob(data);
    let _ = parse_ecdsa_p256_public_blob(data);

    // OpenSSH v01 certificate wire parser & fail-closed critical option validation.
    let _ = verify_openssh_user_cert(data, &[], "arks-fuzz-user", 1_750_000_000);

    // Post-quantum ML-KEM-768 + X25519 hybrid KEX `C_INIT` validation (1216 bytes).
    let _ = server_reply_mlkem768x25519(data);

    // RFC 4251 wire helpers and RFC 4253 SHA-256 KDF.
    let _ = encode_ssh_string(data);
    let _ = encode_ssh_mpint_unsigned(data);
    let _ = derive_ssh_key_sha256(data, b"fuzz-exchange-hash", b"fuzz-session-id", b'C', 32);

    // OpenSSH AES-256-GCM AEAD binary packet length/alignment/tag parser.
    if let Ok(mut cipher) = OpenSshAes256Gcm::new(&[0x4du8; 32], &[0x01u8; 12]) {
        let mut cursor = Cursor::new(data);
        let _ = cipher.open_packet_with_limit(&mut cursor, MAX_FUZZ_INPUT_BYTES);
    }

    // Split `(pubkey_blob, sig_blob)` for signature parser coverage.
    if data.len() >= 2 {
        let split = usize::from(u16::from_le_bytes([data[0], data[1]])).min(data.len() - 2);
        let (pk_blob, sig_blob) = data[2..].split_at(split);
        let challenge = b"arks-fuzz-ssh-challenge";
        let _ = verify_standard_ssh_signature(pk_blob, challenge, sig_blob);
        let _ = verify_sk_ed25519_signature(pk_blob, challenge, sig_blob, true, false);
        let _ = verify_sk_ecdsa_p256_signature(pk_blob, challenge, sig_blob, true, false);
        let _ = verify_ssh_user_key_signature(pk_blob, challenge, sig_blob, true, true);
    }

    // OpenSSH SSHSIG commit signature extraction and armor decoding.
    let (gpgsig, unsigned) = split_commit_gpgsig(data);
    if let Some(armor) = gpgsig.as_deref() {
        let empty_store = ForgeStore::default();
        let _ = verify_commit_sshsig(armor, &unsigned, &empty_store);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let empty_store = ForgeStore::default();
        let _ = verify_commit_sshsig(text, b"fuzz-commit-body", &empty_store);
    }
}

/// Process-local static in-memory DAG graph used to evaluate parsed revset ASTs.
fn sample_revset_graph() -> &'static PureRevsetGraph {
    static GRAPH: OnceLock<PureRevsetGraph> = OnceLock::new();
    GRAPH.get_or_init(|| {
        let mut graph = PureRevsetGraph::new();
        graph.set_me_author("arks-fuzz");
        graph.add_node(PureRevsetNode {
            oid: "1111111111111111111111111111111111111111".into(),
            parents: Vec::new(),
            change_uid: Some("k-01010101".into()),
            author: "arks-fuzz".into(),
            agent: None,
            description: "initial commit".into(),
            changed_paths: vec!["Cargo.toml".into(), "src/lib.rs".into()],
            is_working_copy: false,
            is_trunk: true,
            is_conflicted: false,
            is_verified: true,
            is_leased: false,
        });
        graph.add_node(PureRevsetNode {
            oid: "2222222222222222222222222222222222222222".into(),
            parents: vec!["1111111111111111111111111111111111111111".into()],
            change_uid: Some("k-02020202".into()),
            author: "arks-fuzz".into(),
            agent: Some("agent-1".into()),
            description: "feature commit".into(),
            changed_paths: vec!["crates/arks/src/lib.rs".into()],
            is_working_copy: true,
            is_trunk: false,
            is_conflicted: false,
            is_verified: false,
            is_leased: true,
        });
        graph.add_bookmark("main", "1111111111111111111111111111111111111111");
        graph.add_bookmark("feat", "2222222222222222222222222222222222222222");
        graph
    })
}

/// Target 5: `arks-revset` recursive-descent revset parser, AST optimizer, pure
/// evaluator, fileset algebra parser/matcher, and doublestar glob matcher.
pub fn fuzz_revset_fileset_parse(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };

    if let Ok(expr) = parse_revset(text) {
        let optimized = optimize(expr);
        let _ = evaluate_pure_expr(sample_revset_graph(), &optimized);
    }

    if let Ok(fs_expr) = parse_fileset(text) {
        let _ = matches_fileset(&fs_expr, "crates/arks/src/lib.rs");
        let _ = matches_fileset(&fs_expr, "docs/index.md");
    }

    let _ = match_glob_path("crates/arks/src/main.rs", text);
    if let Some((path, pattern)) = text.split_once('\n') {
        let _ = match_glob_path(path, pattern);
    }
}

/// Target 6: `arks-kinetic` binary `ARKSDAG2` commit-graph (`KineticDag`,
/// `KineticDagView`), binary/JSON `ARKSDIR2` Merkle cache (`DirstateV2`,
/// `DirstateV2View`), and `ChangeUid` / trailer codecs.
pub fn fuzz_kdag_dirstate_bin(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    if let Ok(dag) = KineticDag::from_binary(data) {
        let _ = dag.to_binary();
    }

    let shared: Arc<[u8]> = Arc::from(data);
    if let Ok(view) = KineticDagView::from_bytes(Arc::clone(&shared)) {
        let _ = view.node_count();
        let _ = view.generation(0);
        let probe_bytes = [0x11u8; 32];
        let kind = view.oid_kind();
        if let Ok(probe_oid) = Oid::from_bytes(kind, &probe_bytes[..kind.digest_len()]) {
            let _ = view.lookup_idx(&probe_oid);
            let _ = view.is_ancestor(&probe_oid, &probe_oid);
            let _ = view.may_touch_path(&probe_oid, "src/lib.rs");
        }
    }

    let _ = DirstateV2::from_binary(data);
    let _ = DirstateV2::from_bytes(data);

    if let Ok(ds_view) = DirstateV2View::from_bytes(shared) {
        let _ = ds_view.version();
        let _ = ds_view.scan_ts_ns();
        let _ = ds_view.racy_window_ns();
        let _ = ds_view.blob_scan_ts_ns();
        let _ = ds_view.file_count();
        let _ = ds_view.root_merkle_hash();
        let _ = ds_view.decode_full();
    }

    if let Ok(text) = std::str::from_utf8(data) {
        let _ = ChangeUid::parse_base32(text);
        let _ = extract_change_id_trailer(text);
    }
}

/// Read-only process-local temporary Git repository backing in-memory `VirtualTreeFs`
/// dispatch without touching `/dev/fuse` or spawning external binaries.
struct VfsFuzzFixture {
    _root_dir: PathBuf,
    repo: Repository,
    commit_oid: Oid,
}

fn init_vfs_fuzz_fixture() -> Option<VfsFuzzFixture> {
    let root_dir = std::env::temp_dir().join(format!("arks-fuzz-vfs-{}", std::process::id()));
    let git_dir = root_dir.join(".git");
    let _ = fs::remove_dir_all(&root_dir);
    fs::create_dir_all(git_dir.join("objects")).ok()?;
    fs::create_dir_all(git_dir.join("refs/heads")).ok()?;
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").ok()?;

    let mut repo = Repository::open(&git_dir).ok()?;
    let b_txt = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"alpha-content\n"),
        )
        .ok()?;
    let b_sh = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho ok\n"),
        )
        .ok()?;
    let b_link = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"alpha.txt"),
        )
        .ok()?;

    let tree = Tree::new(vec![
        TreeEntry {
            mode: TreeMode::File,
            name: "alpha.txt".into(),
            oid: b_txt,
        },
        TreeEntry {
            mode: TreeMode::Executable,
            name: "run.sh".into(),
            oid: b_sh,
        },
        TreeEntry {
            mode: TreeMode::Symlink,
            name: "sym".into(),
            oid: b_link,
        },
    ])
    .ok()?;
    let tree_bytes = tree.encode().ok()?;
    let tree_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree_bytes),
        )
        .ok()?;

    let sig = Signature {
        name: "Fuzz Author".into(),
        email: "arks-fuzz".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "seed vfs fuzz fixture\n".into(),
    };
    let commit_bytes = commit.encode().ok()?;
    let commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, commit_bytes),
        )
        .ok()?;

    Some(VfsFuzzFixture {
        _root_dir: root_dir,
        repo,
        commit_oid,
    })
}

fn vfs_fuzz_fixture() -> Option<&'static VfsFuzzFixture> {
    static FIXTURE: OnceLock<Option<VfsFuzzFixture>> = OnceLock::new();
    FIXTURE.get_or_init(init_vfs_fuzz_fixture).as_ref()
}

/// Target 7: `arks-vfs` Linux FUSE v7 ABI wire framing and 26-opcode in-memory
/// dispatcher (zero `/dev/fuse` access), `fsmonitor--daemon` pkt-line IPC decoders,
/// NFSv3 ONC-RPC/XDR dispatcher, and native fanotify / Windows RDCW event parsers.
pub fn fuzz_fuse_v7_frame(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    // Pure wire header and handshake decoders.
    let _ = FuseInHeader::decode(data);
    let _ = FuseOutHeader::decode(data);
    let _ = FuseInitNegotiation::decode(data);
    let _ = FuseInitNegotiation::negotiate(data);

    // Pure-Rust `fsmonitor--daemon` simple-IPC pkt-line decoders.
    let _ = fsmonitor::decode_pkt_lines(data);
    let _ = fsmonitor::decode_request(data);
    let _ = fsmonitor::decode_response(data);
    let _ = fsmonitor::decode_response_payload(data);

    // Cross-OS kernel watcher event record parsers.
    let _ = parse_fanotify_events(data);
    let _ = parse_file_notify_information(data);

    // Full in-memory FUSE v7 + NFSv3 RPC dispatch against an isolated RAM overlay.
    if let Some(fixture) = vfs_fuzz_fixture()
        && let Ok(mut vfs) = VirtualTreeFs::open(&fixture.repo, "fuzz-ws", fixture.commit_oid)
    {
        vfs.set_read_cache_max_bytes(256 * 1024);
        let _ = dispatch_fuse_frame(&mut vfs, &fixture.repo, data);

        let mut reader = Cursor::new(data);
        let mut sink = Vec::new();
        let _ = serve_fuse_stream(&mut vfs, &fixture.repo, &mut reader, &mut sink, Some(8));

        let mut mounts = Vec::new();
        let _ = dispatch_rpc_call(&mut vfs, &fixture.repo, &mut mounts, data);
    }
}

/// Target 8: `arks-object` loose object framing (`blob`/`tree`/`commit`/`tag`),
/// `Commit::decode`, `Tree::decode`, `parse_unified_diff`, `apply_hunks`,
/// `parse_patch`, `parse_mailbox`, and OOM-bounded `zlib_decompress`.
pub fn fuzz_git_object_parse(data: &[u8]) {
    if data.len() > MAX_FUZZ_INPUT_BYTES {
        return;
    }

    // Raw uncompressed Git loose object framing (`type SP size NUL` + payload).
    if let Ok(raw) = RawObject::decode_uncompressed(data) {
        match raw.kind {
            ObjectKind::Commit => {
                let _ = Commit::decode(&raw.payload);
            }
            ObjectKind::Tree => {
                let _ = Tree::decode(&raw.payload, OidKind::Sha1);
                let _ = Tree::decode(&raw.payload, OidKind::Sha256);
            }
            ObjectKind::Blob | ObjectKind::Tag => {
                let _ = raw.oid(ObjectFormat::Sha1);
                let _ = raw.oid(ObjectFormat::Sha256);
            }
        }
    }

    // Direct structured object payload decoders.
    let _ = Commit::decode(data);
    let _ = Tree::decode(data, OidKind::Sha1);
    let _ = Tree::decode(data, OidKind::Sha256);
    let _ = Tree::visit_raw(data, OidKind::Sha1, |_, _, _| {});

    // Unified diff and hunk application.
    if let Ok(patches) = parse_unified_diff(data) {
        for fp in patches.iter().take(8) {
            let _ = fp.line_counts();
            let _ = fp.reversed();
            let _ = apply_hunks(b"line1\nline2\nline3\n", fp);
        }
    }

    // UTF-8 mailbox, format-patch, and author signature parsers.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = parse_patch(text);
        let _ = parse_mailbox(text);
        let _ = Signature::parse_line(text);
    }

    // OOM-bounded zlib loose object inflation (input capped at 512 bytes =>
    // <= 528 KiB worst-case RFC 1951 DEFLATE expansion).
    let z_slice = &data[..data.len().min(MAX_ZLIB_FUZZ_INPUT_BYTES)];
    if let Ok(inflated) = zlib_decompress(z_slice)
        && let Ok(raw) = RawObject::decode_uncompressed(&inflated)
    {
        let _ = Commit::decode(&raw.payload);
        let _ = Tree::decode(&raw.payload, OidKind::Sha1);
    }
}

/// Deterministic xorshift64 PRNG for reproducible corpus mutation smoke runs.
#[derive(Debug, Clone)]
pub struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    /// Construct a new PRNG with a guaranteed non-zero state.
    pub const fn new(seed: u64) -> Self {
        let non_zero = if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        };
        Self { state: non_zero }
    }

    /// Generate the next pseudorandom `u64`.
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    /// Generate a pseudorandom `usize` in `0..upper` (or `0` when `upper == 0`).
    pub fn gen_range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

/// Read all seed files in `corpus_dir` sorted deterministically by filename.
pub fn load_corpus_seeds(corpus_dir: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let entries = fs::read_dir(corpus_dir)
        .map_err(|e| format!("failed to read corpus dir {}: {e}", corpus_dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read dir entry: {e}"))?;
        let path = entry.path();
        if path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("seed")
            .to_string();
        let bytes =
            fs::read(&path).map_err(|e| format!("failed to read seed {}: {e}", path.display()))?;
        out.push((name, bytes));
    }
    Ok(out)
}

/// Produce one deterministic mutated, truncated, bit-flipped, or synthetic random
/// variant derived from `seeds` using `rng`.
pub fn mutate_deterministic(seeds: &[Vec<u8>], rng: &mut XorShift64) -> Vec<u8> {
    let strategy = rng.next_u64() % 6;
    if seeds.is_empty() || strategy == 5 {
        let len = rng.gen_range(512);
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push((rng.next_u64() & 0xff) as u8);
        }
        return buf;
    }

    let base = &seeds[rng.gen_range(seeds.len())];
    let mut buf = base.clone();
    match strategy {
        // Single or multi-bit flip.
        0 => {
            if !buf.is_empty() {
                let flips = 1 + rng.gen_range(4);
                for _ in 0..flips {
                    let pos = rng.gen_range(buf.len());
                    let bit = 1u8 << (rng.next_u64() & 7);
                    buf[pos] ^= bit;
                }
            }
        }
        // Truncate to a random prefix.
        1 => {
            let new_len = rng.gen_range(buf.len().saturating_add(1));
            buf.truncate(new_len);
        }
        // Overwrite a byte with edge values (0x00, 0x7f, 0x80, 0xff, NUL, newline).
        2 => {
            const EDGE_BYTES: [u8; 8] = [0x00, 0x01, 0x0a, 0x20, 0x7f, 0x80, 0xfe, 0xff];
            if !buf.is_empty() {
                let edits = 1 + rng.gen_range(4);
                for _ in 0..edits {
                    let pos = rng.gen_range(buf.len());
                    buf[pos] = EDGE_BYTES[rng.gen_range(EDGE_BYTES.len())];
                }
            }
        }
        // Insert random bytes at a random offset.
        3 => {
            let insert_len = 1 + rng.gen_range(32);
            let pos = rng.gen_range(buf.len().saturating_add(1));
            let mut extra = Vec::with_capacity(insert_len);
            for _ in 0..insert_len {
                extra.push((rng.next_u64() & 0xff) as u8);
            }
            buf.splice(pos..pos, extra);
            buf.truncate(MAX_FUZZ_INPUT_BYTES);
        }
        // Splice prefix of one seed with suffix of another seed.
        _ => {
            let other = &seeds[rng.gen_range(seeds.len())];
            let cut_a = rng.gen_range(buf.len().saturating_add(1));
            let cut_b = rng.gen_range(other.len().saturating_add(1));
            buf.truncate(cut_a);
            buf.extend_from_slice(&other[cut_b..]);
            buf.truncate(MAX_FUZZ_INPUT_BYTES);
        }
    }
    buf
}

/// Non-libFuzzer smoke runner invoked by `fuzz/fuzz_targets/<name>.rs` binaries
/// when built without `--features libfuzzer`.
pub fn run_target_smoke(name: &str) {
    let Some((_, target_fn)) = ALL_TARGETS.iter().find(|(n, _)| *n == name) else {
        panic!("unknown arks-fuzz target: {name}");
    };
    let corpus_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join(name);
    let loaded = load_corpus_seeds(&corpus_dir).unwrap_or_else(|err| {
        panic!("failed to load corpus for {name}: {err}");
    });
    assert!(
        loaded.len() >= 2,
        "expected at least 2 seed files for target {name}, found {}",
        loaded.len()
    );

    let seed_bytes: Vec<Vec<u8>> = loaded.iter().map(|(_, b)| b.clone()).collect();
    for (_, bytes) in &loaded {
        target_fn(bytes);
    }

    let mut seed_hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in name.as_bytes() {
        seed_hash ^= u64::from(b);
        seed_hash = seed_hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut rng = XorShift64::new(seed_hash);
    for _ in 0..64 {
        let variant = mutate_deterministic(&seed_bytes, &mut rng);
        target_fn(&variant);
    }
    // Also exercise empty input and oversize-cap early-return guard.
    target_fn(&[]);
    let oversize = vec![0u8; MAX_FUZZ_INPUT_BYTES + 1];
    target_fn(&oversize);
}
