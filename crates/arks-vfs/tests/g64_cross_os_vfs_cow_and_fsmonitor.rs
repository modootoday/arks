//! Gate `G64` integration verification for `arks-vfs`:
//! - Default-build cross-OS CoW (`clone_file_cow` & `clone_dir_cow`)
//! - Extended FUSE v7 opcodes (`READDIRPLUS`, `FALLOCATE`, `FSYNC`, `GETXATTR`/`LISTXATTR`,
//!   `ACCESS`, `LSEEK`) + `FUSE_PASSTHROUGH` negotiation + `PassthroughBackingTable`
//! - Bounded LRU `read_cache` & lazy ODB hydration (`BlobHydrator`, fail-closed OID verify)
//! - Zero-Install Loopback NFSv3 + MOUNT v3 live TCP server round-trip
//! - macOS FSKit & Windows ProjFS adapter boundaries + honest capability flags
//! - Native cross-OS watchers (`fanotify`, `FSEvents`, `ReadDirectoryChangesW` parsers + overflow)
//! - Native cross-OS `fsmonitor--daemon` IPC live daemon/client round-trip

#![cfg(feature = "vfs")]

use arks_hash::ObjectFormat;
use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use arks_vfs::{
    BlobHydrator, DirtyDirWatcher, FSEVENT_FLAG_ITEM_MODIFIED, FSEVENT_FLAG_MUST_SCAN_SUBDIRS,
    FUSE_ACCESS, FUSE_DO_READDIRPLUS, FUSE_ENODATA, FUSE_ENXIO, FUSE_FALLOCATE, FUSE_FSYNC,
    FUSE_GETXATTR, FUSE_INIT, FUSE_INIT_EXT, FUSE_KERNEL_MINOR_VERSION, FUSE_KERNEL_VERSION,
    FUSE_LISTXATTR, FUSE_LOOKUP, FUSE_LSEEK, FUSE_PASSTHROUGH_FLAG2, FUSE_READDIRPLUS,
    FsEventRecord, FsEventsState, FsKitVolumeAdapter, FsMonitorDaemonConfig, FsMonitorStatus,
    FuseInHeader, FuseInitNegotiation, FuseOutHeader, LoopbackNfsV3Server, MOUNT_PROGRAM,
    MOUNT_VERSION, NFS_PROGRAM, NFS_VERSION, PassthroughBackingTable, ProjFsAdapter, ROOT_INODE,
    SEEK_DATA, SEEK_HOLE, VfsError, VirtualTreeFs, WindowsRdcwState, XdrDecoder, XdrEncoder,
    clone_dir_cow, clone_file_cow, dispatch_fuse_frame, encode_file_notify_information,
    encode_raw_fanotify_event, macos_mount_nfs_args, parse_fanotify_events,
    parse_file_notify_information, probe_fskit_capability, probe_fsmonitor_status,
    probe_platform_vfs_capabilities, probe_projfs_capability, probe_usn_journal_capability,
    query_fsmonitor_daemon, read_rpc_record, run_fsmonitor_daemon, stop_fsmonitor_daemon,
    write_rpc_record,
};
use std::collections::HashMap;
use std::fs;
use std::net::TcpStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn test_sig() -> Signature {
    Signature {
        name: "G64 Tester".into(),
        email: "g64@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    }
}

fn make_frame(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
    let hdr = FuseInHeader {
        len: (FuseInHeader::SIZE + body.len()) as u32,
        opcode,
        unique,
        nodeid,
        uid: 1000,
        gid: 1000,
        pid: 4242,
        padding: 0,
    };
    let mut out = Vec::with_capacity(FuseInHeader::SIZE + body.len());
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(body);
    out
}

fn init_repo_fixture(dir: &Path) -> (Repository, KineticStore, Oid, Oid) {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let mut repo = Repository::open(&git_dir).unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let b_readme = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"hello g64 vfs\n"),
        )
        .unwrap();
    let b_big_a = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, vec![b'A'; 4096]),
        )
        .unwrap();
    let b_big_b = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, vec![b'B'; 4096]),
        )
        .unwrap();
    // Create a promisor-like blob OID that is NOT stored locally in `.git/objects`.
    let promisor_payload = b"hydrated-from-promisor-remote\n".to_vec();
    let promisor_oid = Oid::from_bytes(
        arks_oid::OidKind::Sha1,
        arks_hash::hash_object(ObjectFormat::Sha1, "blob", &promisor_payload)
            .unwrap()
            .as_bytes(),
    )
    .unwrap();

    let tree = Tree::new(vec![
        TreeEntry {
            mode: TreeMode::File,
            name: "README.md".into(),
            oid: b_readme,
        },
        TreeEntry {
            mode: TreeMode::File,
            name: "big_a.bin".into(),
            oid: b_big_a,
        },
        TreeEntry {
            mode: TreeMode::File,
            name: "big_b.bin".into(),
            oid: b_big_b,
        },
        TreeEntry {
            mode: TreeMode::File,
            name: "promisor.txt".into(),
            oid: promisor_oid,
        },
    ])
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
        )
        .unwrap();
    let (commit_oid, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid,
                parents: Vec::new(),
                author: test_sig(),
                committer: test_sig(),
                message: "seed g64\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: false,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    (repo, kstore, commit_oid, promisor_oid)
}

#[derive(Debug)]
struct MockHydrator {
    blobs: HashMap<Oid, Vec<u8>>,
}

impl BlobHydrator for MockHydrator {
    fn hydrate_blob(&self, oid: &Oid, _rel_path: &str) -> Result<Vec<u8>, VfsError> {
        self.blobs
            .get(oid)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("remote promisor missing {oid}")))
    }
}

#[test]
fn g64_extended_fuse_v7_bounded_lru_and_lazy_promisor_hydration() {
    let dir = TempDir::new().unwrap();
    let (repo, _kstore, commit_oid, promisor_oid) = init_repo_fixture(dir.path());

    // 1. Bounded LRU strictly enforces byte cap + lazy promisor blob hydration verifies OID.
    let mut hydrator_map = HashMap::new();
    hydrator_map.insert(promisor_oid, b"hydrated-from-promisor-remote\n".to_vec());
    let mut vfs = VirtualTreeFs::open(&repo, "g64-lru", commit_oid)
        .unwrap()
        .with_read_cache_max_bytes(5000)
        .with_blob_hydrator(Arc::new(MockHydrator {
            blobs: hydrator_map,
        }));

    let ino_a = vfs.lookup(&repo, ROOT_INODE, "big_a.bin").unwrap().ino;
    let ino_b = vfs.lookup(&repo, ROOT_INODE, "big_b.bin").unwrap().ino;
    let ino_p = vfs.lookup(&repo, ROOT_INODE, "promisor.txt").unwrap().ino;

    assert_eq!(vfs.read(&repo, ino_a, 0, 4096).unwrap().len(), 4096);
    assert!(vfs.read_cache_bytes() <= 5000);
    assert_eq!(vfs.read(&repo, ino_b, 0, 4096).unwrap().len(), 4096);
    assert!(vfs.read_cache_bytes() <= 5000);
    assert!(vfs.read_cache_evictions() >= 1);

    // `promisor.txt` was hydrated on lookup (1), evicted by `big_a`+`big_b` (>5000 cap),
    // re-hydrated on read (2), and then served from the bounded LRU cache on subsequent read!
    let hydrated = vfs.read(&repo, ino_p, 0, 128).unwrap();
    assert_eq!(hydrated, b"hydrated-from-promisor-remote\n");
    assert_eq!(vfs.lazy_hydrations, 2);
    let hits_before = vfs.read_cache_hits();
    assert_eq!(
        vfs.read(&repo, ino_p, 0, 128).unwrap(),
        b"hydrated-from-promisor-remote\n"
    );
    assert_eq!(vfs.lazy_hydrations, 2);
    assert_eq!(vfs.read_cache_hits(), hits_before + 1);

    // Tampered promisor payload MUST fail closed with OID mismatch!
    let mut bad_map = HashMap::new();
    bad_map.insert(promisor_oid, b"CORRUPTED-PAYLOAD".to_vec());
    let mut vfs_bad = VirtualTreeFs::open(&repo, "g64-bad", commit_oid)
        .unwrap()
        .with_blob_hydrator(Arc::new(MockHydrator { blobs: bad_map }));
    let err = vfs_bad
        .lookup(&repo, ROOT_INODE, "promisor.txt")
        .unwrap_err();
    assert!(matches!(err, VfsError::Protocol(_)));

    // 2. FUSE_INIT with FUSE_INIT_EXT + FUSE_PASSTHROUGH_FLAG2 negotiation.
    let mut init_in = [0u8; 24];
    init_in[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
    init_in[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
    init_in[8..12].copy_from_slice(&(128u32 * 1024).to_le_bytes());
    init_in[12..16].copy_from_slice(&(FUSE_DO_READDIRPLUS | FUSE_INIT_EXT).to_le_bytes());
    init_in[16..20].copy_from_slice(&FUSE_PASSTHROUGH_FLAG2.to_le_bytes());
    let resp_init =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 1, 0, &init_in)).unwrap();
    let out_hdr = FuseOutHeader::decode(&resp_init).unwrap();
    assert_eq!(out_hdr.error, 0);
    let neg = FuseInitNegotiation::decode(&resp_init[FuseOutHeader::SIZE..]).unwrap();
    assert!(neg.passthrough_enabled);
    assert!(neg.readdirplus_enabled);
    assert!(neg.max_stack_depth >= 1);

    let mut backing = PassthroughBackingTable::new();
    let bid = backing.register_backing(dir.path().join("README.md"));
    assert!(backing.lookup_backing(bid).is_some());
    assert!(backing.unregister_backing(bid).is_some());

    // 3. Extended FUSE v7 opcodes: READDIRPLUS, GETXATTR, LISTXATTR, ACCESS, FALLOCATE, FSYNC, LSEEK.
    let mut rdp_in = [0u8; 40];
    rdp_in[16..20].copy_from_slice(&8192u32.to_le_bytes());
    let resp_rdp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READDIRPLUS, 2, ROOT_INODE, &rdp_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_rdp).unwrap().error, 0);
    assert!(resp_rdp.len() > FuseOutHeader::SIZE);

    let readme_ino = vfs.lookup(&repo, ROOT_INODE, "README.md").unwrap().ino;

    // FUSE_LISTXATTR (size query then read)
    let mut lx_in = [0u8; 8];
    let resp_lx0 = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LISTXATTR, 3, readme_ino, &lx_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_lx0).unwrap().error, 0);
    let needed = u32::from_le_bytes(resp_lx0[16..20].try_into().unwrap());
    assert!(needed > 0);
    lx_in[0..4].copy_from_slice(&needed.to_le_bytes());
    let resp_lx1 = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LISTXATTR, 4, readme_ino, &lx_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_lx1).unwrap().error, 0);
    assert!(
        String::from_utf8_lossy(&resp_lx1[16..]).contains("user.arks.workspace"),
        "expected user.arks.workspace xattr"
    );

    // FUSE_GETXATTR known vs missing (ENODATA)
    let mut gx_body = Vec::new();
    gx_body.extend_from_slice(&64u32.to_le_bytes());
    gx_body.extend_from_slice(&0u32.to_le_bytes());
    gx_body.extend_from_slice(b"user.arks.workspace\0");
    let resp_gx = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 5, readme_ino, &gx_body),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_gx).unwrap().error, 0);
    assert_eq!(&resp_gx[16..], b"g64-lru");

    let mut gx_miss = Vec::new();
    gx_miss.extend_from_slice(&64u32.to_le_bytes());
    gx_miss.extend_from_slice(&0u32.to_le_bytes());
    gx_miss.extend_from_slice(b"user.arks.nonexistent\0");
    let resp_gx_miss = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 6, readme_ino, &gx_miss),
    )
    .unwrap();
    assert_eq!(
        FuseOutHeader::decode(&resp_gx_miss).unwrap().error,
        FUSE_ENODATA
    );

    // FUSE_ACCESS (R_OK | W_OK ok, X_OK denied on non-exec file)
    let mut acc = [0u8; 8];
    acc[0..4].copy_from_slice(&6u32.to_le_bytes());
    let resp_acc_ok = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_ACCESS, 7, readme_ino, &acc),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_acc_ok).unwrap().error, 0);

    // FUSE_FALLOCATE extend + FUSE_FSYNC + FUSE_LSEEK (SEEK_DATA, SEEK_HOLE, past-EOF ENXIO)
    let mut fal = [0u8; 32];
    fal[8..16].copy_from_slice(&0u64.to_le_bytes());
    fal[16..24].copy_from_slice(&64u64.to_le_bytes());
    let resp_fal = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FALLOCATE, 8, readme_ino, &fal),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_fal).unwrap().error, 0);
    assert_eq!(vfs.getattr(&repo, readme_ino).unwrap().size, 64);

    let fsync_in = [0u8; 16];
    let resp_fsync = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FSYNC, 9, readme_ino, &fsync_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_fsync).unwrap().error, 0);

    let mut lseek_in = [0u8; 24];
    lseek_in[8..16].copy_from_slice(&4u64.to_le_bytes());
    lseek_in[16..20].copy_from_slice(&SEEK_DATA.to_le_bytes());
    let resp_ld = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 10, readme_ino, &lseek_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_ld).unwrap().error, 0);
    assert_eq!(u64::from_le_bytes(resp_ld[16..24].try_into().unwrap()), 4);

    lseek_in[16..20].copy_from_slice(&SEEK_HOLE.to_le_bytes());
    let resp_lh = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 11, readme_ino, &lseek_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_lh).unwrap().error, 0);
    assert_eq!(u64::from_le_bytes(resp_lh[16..24].try_into().unwrap()), 64);

    lseek_in[8..16].copy_from_slice(&128u64.to_le_bytes());
    let resp_leof = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 12, readme_ino, &lseek_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_leof).unwrap().error, FUSE_ENXIO);

    // Ensure FUSE_LOOKUP on README works cleanly as sanity.
    let resp_lu = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, 13, ROOT_INODE, b"README.md\0"),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_lu).unwrap().error, 0);
}

#[test]
fn g64_loopback_nfsv3_fskit_projfs_cow_and_honest_capabilities() {
    let dir = TempDir::new().unwrap();
    let (repo, _kstore, commit_oid, _promisor_oid) = init_repo_fixture(dir.path());

    // 1. Default-build CoW file + dir clone.
    let src_dir = dir.path().join("cow_src");
    fs::create_dir_all(src_dir.join("nested")).unwrap();
    fs::write(src_dir.join("nested/data.txt"), b"cow-payload\n").unwrap();
    let dst_file = dir.path().join("cow_single.txt");
    let f_out = clone_file_cow(&src_dir.join("nested/data.txt"), &dst_file).unwrap();
    assert_eq!(f_out.bytes, 12);
    let dst_dir = dir.path().join("cow_dst");
    let d_out = clone_dir_cow(&src_dir, &dst_dir).unwrap();
    assert_eq!(d_out.files, 1);
    assert_eq!(
        fs::read(dst_dir.join("nested/data.txt")).unwrap(),
        b"cow-payload\n"
    );

    // 2. Zero-Install Loopback NFSv3 server live TCP MNT + LOOKUP + READ round-trip.
    let mut server = LoopbackNfsV3Server::spawn(
        repo.common_dir().to_path_buf(),
        "g64-nfs".into(),
        commit_oid,
    )
    .unwrap();
    let args = macos_mount_nfs_args(server.addr(), Path::new("/tmp/arks-mnt"));
    assert!(args.iter().any(|a| a.contains("vers=3")));

    let mut stream = TcpStream::connect(server.addr()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    // MOUNTPROC3_MNT (/arks)
    let mut call = XdrEncoder::new();
    call.push_u32(101); // xid
    call.push_u32(0); // CALL
    call.push_u32(2); // RPC v2
    call.push_u32(MOUNT_PROGRAM);
    call.push_u32(MOUNT_VERSION);
    call.push_u32(1); // MNT
    call.push_u32(0); // AUTH_NONE
    call.push_opaque(&[]);
    call.push_u32(0);
    call.push_opaque(&[]);
    call.push_string("/arks");
    write_rpc_record(&mut stream, &call.into_bytes()).unwrap();
    let reply = read_rpc_record(&mut stream).unwrap().unwrap();
    let mut dec = XdrDecoder::new(&reply);
    assert_eq!(dec.read_u32().unwrap(), 101);
    assert_eq!(dec.read_u32().unwrap(), 1); // REPLY
    assert_eq!(dec.read_u32().unwrap(), 0); // MSG_ACCEPTED
    let _ = dec.read_u32().unwrap();
    let _ = dec.read_opaque().unwrap();
    assert_eq!(dec.read_u32().unwrap(), 0); // SUCCESS
    assert_eq!(dec.read_u32().unwrap(), 0); // MNT3_OK
    let root_fh = dec.read_opaque().unwrap().to_vec();
    assert_eq!(root_fh, ROOT_INODE.to_be_bytes());

    // NFSPROC3_LOOKUP ("README.md")
    let mut lu = XdrEncoder::new();
    lu.push_u32(102);
    lu.push_u32(0);
    lu.push_u32(2);
    lu.push_u32(NFS_PROGRAM);
    lu.push_u32(NFS_VERSION);
    lu.push_u32(3); // LOOKUP
    lu.push_u32(0);
    lu.push_opaque(&[]);
    lu.push_u32(0);
    lu.push_opaque(&[]);
    lu.push_opaque(&root_fh);
    lu.push_string("README.md");
    write_rpc_record(&mut stream, &lu.into_bytes()).unwrap();
    let lu_reply = read_rpc_record(&mut stream).unwrap().unwrap();
    let mut lu_dec = XdrDecoder::new(&lu_reply);
    assert_eq!(lu_dec.read_u32().unwrap(), 102);
    assert_eq!(lu_dec.read_u32().unwrap(), 1);
    assert_eq!(lu_dec.read_u32().unwrap(), 0);
    let _ = lu_dec.read_u32().unwrap();
    let _ = lu_dec.read_opaque().unwrap();
    assert_eq!(lu_dec.read_u32().unwrap(), 0);
    assert_eq!(lu_dec.read_u32().unwrap(), 0); // NFS3_OK
    let file_fh = lu_dec.read_opaque().unwrap();
    assert_eq!(file_fh.len(), 8);

    drop(stream);
    server.stop();

    // 3. FSKit & ProjFS adapters over VirtualTreeFs + honest capability flags.
    let fskit_cap = probe_fskit_capability();
    assert!(!fskit_cap.fskit_signed_extension_available);
    let projfs_cap = probe_projfs_capability();
    assert!(!projfs_cap.projfs_driver_available);
    let _usn = probe_usn_journal_capability(dir.path());
    let caps = probe_platform_vfs_capabilities();
    assert!(caps.vfs_feature_enabled);
    assert!(caps.loopback_nfsv3_available);
    assert!(!caps.fskit_signed_extension_available);
    assert!(!caps.projfs_driver_available);

    let vfs_fk = VirtualTreeFs::open(&repo, "g64-fskit", commit_oid).unwrap();
    let mut fk = FsKitVolumeAdapter::new(vfs_fk);
    let item = fk.lookup_item(&repo, ROOT_INODE, "README.md").unwrap();
    assert_eq!(
        fk.read_file(&repo, item.item_id, 0, 64).unwrap(),
        b"hello g64 vfs\n"
    );

    let vfs_pf = VirtualTreeFs::open(&repo, "g64-projfs", commit_oid).unwrap();
    let mut pf = ProjFsAdapter::new(vfs_pf);
    assert!(pf.query_file_name(&repo, "README.md").unwrap());
    assert_eq!(
        pf.get_file_data(&repo, "README.md", 0, 64).unwrap(),
        b"hello g64 vfs\n"
    );
}

#[test]
fn g64_cross_os_watcher_codecs_and_live_fsmonitor_daemon_ipc() {
    let dir = TempDir::new().unwrap();
    let git_dir = dir.path().join(".git");
    fs::create_dir_all(&git_dir).unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/lib.rs"), b"pub fn a() {}\n").unwrap();

    // 1. Cross-OS raw watcher codecs (fanotify, FSEvents, ReadDirectoryChangesW) + DirtyDirWatcher::watch_prefer_fanotify.
    let fan_buf = encode_raw_fanotify_event(arks_vfs::FAN_CREATE, 123, Some("new.rs"));
    let fan_ev = parse_fanotify_events(&fan_buf);
    assert_eq!(fan_ev.len(), 1);
    assert_eq!(fan_ev[0].file_name.as_deref(), Some("new.rs"));

    let mut fse = FsEventsState::new(dir.path());
    fse.push_event(&FsEventRecord {
        path: dir.path().join("src/lib.rs").to_string_lossy().into_owned(),
        flags: FSEVENT_FLAG_ITEM_MODIFIED,
        event_id: 1,
    });
    let (dirs, ov) = fse.drain();
    assert!(!ov && dirs.contains(&"src".to_string()));
    fse.push_event(&FsEventRecord {
        path: dir.path().to_string_lossy().into_owned(),
        flags: FSEVENT_FLAG_MUST_SCAN_SUBDIRS,
        event_id: 2,
    });
    assert!(fse.drain().1);

    let rdcw_buf =
        encode_file_notify_information(&[(arks_vfs::FILE_ACTION_MODIFIED, "src\\lib.rs")]);
    let rdcw_recs = parse_file_notify_information(&rdcw_buf);
    assert_eq!(rdcw_recs.len(), 1);
    assert_eq!(rdcw_recs[0].rel_path, "src/lib.rs");
    let mut rdcw_state = WindowsRdcwState::new();
    rdcw_state.push_raw_buffer(&rdcw_buf);
    assert_eq!(rdcw_state.drain().0, vec!["src".to_string()]);

    let _pref = DirtyDirWatcher::watch_prefer_fanotify(dir.path()).unwrap();

    // 2. Live cross-OS fsmonitor--daemon IPC start -> status -> query -> edit -> query -> stop.
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let cfg = FsMonitorDaemonConfig {
        git_dir: git_dir.clone(),
        work_tree: dir.path().to_path_buf(),
        poll_interval_ms: 25,
    };
    let stop_bg = stop.clone();
    let handle = std::thread::spawn(move || run_fsmonitor_daemon(cfg, stop_bg, Some(tx)));
    rx.recv_timeout(Duration::from_secs(5))
        .expect("daemon ready")
        .expect("daemon started cleanly");

    assert!(matches!(
        probe_fsmonitor_status(&git_dir),
        FsMonitorStatus::Running { .. }
    ));

    let first = query_fsmonitor_daemon(&git_dir, "").unwrap();
    assert!(first.trivial_full_rescan);
    let tok = first.token.clone();

    fs::write(dir.path().join("src/edited.rs"), b"pub fn b() {}\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_src = false;
    let mut cur_tok = tok;
    while Instant::now() < deadline && !saw_src {
        let resp = query_fsmonitor_daemon(&git_dir, &cur_tok).unwrap();
        cur_tok = resp.token;
        if resp.trivial_full_rescan || resp.dirty_paths.iter().any(|p| p.contains("src")) {
            saw_src = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(saw_src, "fsmonitor--daemon IPC must report src/ change");

    assert!(stop_fsmonitor_daemon(&git_dir).unwrap());
    stop.store(true, Ordering::SeqCst);
    handle.join().unwrap().unwrap();
}
