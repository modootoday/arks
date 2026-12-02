use super::*;
use crate::projection::{FALLOC_FL_KEEP_SIZE, ROOT_INODE, SEEK_DATA, SEEK_HOLE};
use arks_hash::ObjectFormat;
use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_store::ObjectStore;
use std::fs;
use tempfile::TempDir;

fn test_sig() -> Signature {
    Signature {
        name: "FUSE Proto Tester".into(),
        email: "fuse@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    }
}

fn init_test_repo() -> (TempDir, Repository, Oid) {
    let dir = TempDir::new().unwrap();
    let git_dir = dir.path().join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let mut repo = Repository::open(&git_dir).unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let b_txt = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"alpha-content"),
        )
        .unwrap();
    let b_sh = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho ok\n"),
        )
        .unwrap();
    let b_link = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"alpha.txt"),
        )
        .unwrap();
    let root_tree = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![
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
                .unwrap()
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    let (c0, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: root_tree,
                parents: vec![],
                author: test_sig(),
                committer: test_sig(),
                message: "seed fuse proto test\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    (dir, repo, c0)
}

fn make_frame(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
    let hdr = FuseInHeader {
        len: (FuseInHeader::SIZE + body.len()) as u32,
        opcode,
        unique,
        nodeid,
        uid: 1000,
        gid: 1000,
        pid: 1234,
        padding: 0,
    };
    let mut out = Vec::with_capacity(hdr.len as usize);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(body);
    out
}

fn decode_reply(resp: &[u8], unique: u64) -> (i32, &[u8]) {
    let hdr = FuseOutHeader::decode(resp).unwrap();
    assert_eq!(hdr.unique, unique);
    assert_eq!(hdr.len as usize, resp.len());
    (hdr.error, &resp[FuseOutHeader::SIZE..])
}

#[test]
fn fuse_init_negotiates_readdirplus_and_passthrough_flags2() {
    let (_dir, repo, c0) = init_test_repo();
    let mut vfs = VirtualTreeFs::open(&repo, "init-ws", c0).unwrap();

    let mut init_in = vec![0u8; 64];
    init_in[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
    init_in[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
    init_in[8..12].copy_from_slice(&262_144u32.to_le_bytes());
    let req_flags = FUSE_DO_READDIRPLUS | FUSE_INIT_EXT;
    init_in[12..16].copy_from_slice(&req_flags.to_le_bytes());
    init_in[16..20].copy_from_slice(&FUSE_PASSTHROUGH_FLAG2.to_le_bytes());

    let resp =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 1, 0, &init_in)).unwrap();
    let (err, payload) = decode_reply(&resp, 1);
    assert_eq!(err, 0);
    assert_eq!(payload.len(), 64);

    let neg = FuseInitNegotiation::decode(payload).unwrap();
    assert_eq!(neg.major, FUSE_KERNEL_VERSION);
    assert_eq!(neg.minor, FUSE_KERNEL_MINOR_VERSION);
    assert_eq!(neg.flags & FUSE_DO_READDIRPLUS, FUSE_DO_READDIRPLUS);
    assert_eq!(neg.flags & FUSE_INIT_EXT, FUSE_INIT_EXT);
    assert_eq!(neg.flags2 & FUSE_PASSTHROUGH_FLAG2, FUSE_PASSTHROUGH_FLAG2);
    assert_eq!(neg.max_stack_depth, 1);
    assert!(neg.readdirplus_enabled);
    assert!(neg.passthrough_enabled);
    assert_eq!(
        read_u32(payload, FUSE_INIT_OUT_FLAGS2_OFFSET),
        FUSE_PASSTHROUGH_FLAG2
    );
    assert_eq!(read_u32(payload, FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET), 1);

    // Without FUSE_INIT_EXT, flags2 and max_stack_depth stay 0.
    let mut legacy_in = vec![0u8; 16];
    legacy_in[0..4].copy_from_slice(&7u32.to_le_bytes());
    legacy_in[4..8].copy_from_slice(&31u32.to_le_bytes());
    legacy_in[12..16].copy_from_slice(&FUSE_DO_READDIRPLUS.to_le_bytes());
    let resp2 =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 2, 0, &legacy_in)).unwrap();
    let (err2, payload2) = decode_reply(&resp2, 2);
    assert_eq!(err2, 0);
    let neg2 = FuseInitNegotiation::decode(payload2).unwrap();
    assert!(neg2.readdirplus_enabled);
    assert!(!neg2.passthrough_enabled);
    assert_eq!(neg2.flags2, 0);
    assert_eq!(neg2.max_stack_depth, 0);
}

#[test]
fn fuse_v7_extended_seven_opcodes_dispatch_and_errnos() {
    let (_dir, repo, c0) = init_test_repo();
    let mut vfs = VirtualTreeFs::open(&repo, "ext7-ws", c0).unwrap();

    // 1. FUSE_READDIRPLUS full & paginated (1 record per page via size=176).
    let mut rdp_in = vec![0u8; 40];
    rdp_in[8..16].copy_from_slice(&0u64.to_le_bytes());
    rdp_in[16..20].copy_from_slice(&176u32.to_le_bytes());
    let mut seen = Vec::new();
    let mut cursor = 0u64;
    for u in 10u64..20u64 {
        rdp_in[8..16].copy_from_slice(&cursor.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_READDIRPLUS, u, ROOT_INODE, &rdp_in),
        )
        .unwrap();
        let (err, payload) = decode_reply(&resp, u);
        assert_eq!(err, 0);
        if payload.is_empty() {
            break;
        }
        let mut off = 0usize;
        while off < payload.len() {
            let entry_nodeid = read_u64(payload, off);
            let attr_size = read_u64(payload, off + 48);
            let dirent_ino = read_u64(payload, off + 128);
            let next_off = read_u64(payload, off + 136);
            let namelen = read_u32(payload, off + 144) as usize;
            let dtype = read_u32(payload, off + 148);
            assert_eq!(entry_nodeid, dirent_ino);
            let name = std::str::from_utf8(&payload[off + 152..off + 152 + namelen])
                .unwrap()
                .to_string();
            let rec_len = (152 + namelen + 7) & !7;
            assert_eq!(rec_len % 8, 0);
            seen.push((name, dirent_ino, attr_size, dtype));
            cursor = next_off;
            off += rec_len;
        }
    }
    assert_eq!(seen.len(), 3);
    let alpha_ino = seen.iter().find(|e| e.0 == "alpha.txt").unwrap().1;
    let run_ino = seen.iter().find(|e| e.0 == "run.sh").unwrap().1;

    // 2. FUSE_FSYNC on valid and invalid inodes.
    let fsync_in = [0u8; 16];
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FSYNC, 20, alpha_ino, &fsync_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 20), (0, &[][..]));
    let resp_nf = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FSYNC, 21, 99_999, &fsync_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp_nf, 21).0, FUSE_ENOENT);

    // 3. FUSE_GETXATTR (size==0 query, ERANGE, exact read, ENODATA).
    let mut gx_query = vec![0u8; 8];
    gx_query.extend_from_slice(b"user.arks.workspace\0");
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 30, alpha_ino, &gx_query),
    )
    .unwrap();
    let (err, payload) = decode_reply(&resp, 30);
    assert_eq!(err, 0);
    assert_eq!(read_u32(payload, 0), 7); // "ext7-ws".len()

    gx_query[0..4].copy_from_slice(&3u32.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 31, alpha_ino, &gx_query),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 31).0, FUSE_ERANGE);

    gx_query[0..4].copy_from_slice(&32u32.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 32, alpha_ino, &gx_query),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 32), (0, &b"ext7-ws"[..]));

    let mut gx_unknown = vec![0u8; 8];
    gx_unknown[0..4].copy_from_slice(&64u32.to_le_bytes());
    gx_unknown.extend_from_slice(b"user.nope\0");
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETXATTR, 33, alpha_ino, &gx_unknown),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 33).0, FUSE_ENODATA);

    // 4. FUSE_LISTXATTR (size==0 query, ERANGE, full list).
    let mut lx_in = [0u8; 8];
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LISTXATTR, 40, alpha_ino, &lx_in),
    )
    .unwrap();
    let (err, payload) = decode_reply(&resp, 40);
    assert_eq!(err, 0);
    let total_len = read_u32(payload, 0);
    assert!(total_len > 20);

    lx_in[0..4].copy_from_slice(&4u32.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LISTXATTR, 41, alpha_ino, &lx_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 41).0, FUSE_ERANGE);

    lx_in[0..4].copy_from_slice(&total_len.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LISTXATTR, 42, alpha_ino, &lx_in),
    )
    .unwrap();
    let (err, list_bytes) = decode_reply(&resp, 42);
    assert_eq!(err, 0);
    let names: Vec<&str> = list_bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| std::str::from_utf8(s).unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "user.arks.workspace",
            "user.arks.kind",
            "user.arks.base_commit"
        ]
    );

    // 5. FUSE_ACCESS (X_OK allowed on exec/dir, EACCES on non-exec file).
    let mut acc_in = [0u8; 8];
    acc_in[0..4].copy_from_slice(&1u32.to_le_bytes()); // X_OK
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_ACCESS, 50, run_ino, &acc_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 50).0, 0);
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_ACCESS, 51, alpha_ino, &acc_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 51).0, FUSE_EACCES);

    // 6. FUSE_FALLOCATE (mode=0 extend, KEEP_SIZE, EOPNOTSUPP on unknown mode).
    let mut fa_in = [0u8; 32];
    fa_in[8..16].copy_from_slice(&10u64.to_le_bytes());
    fa_in[16..24].copy_from_slice(&10u64.to_le_bytes());
    fa_in[24..28].copy_from_slice(&FALLOC_FL_KEEP_SIZE.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FALLOCATE, 60, alpha_ino, &fa_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 60).0, 0);
    assert_eq!(vfs.getattr(&repo, alpha_ino).unwrap().size, 13);

    fa_in[24..28].copy_from_slice(&0u32.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FALLOCATE, 61, alpha_ino, &fa_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 61).0, 0);
    assert_eq!(vfs.getattr(&repo, alpha_ino).unwrap().size, 20);

    fa_in[24..28].copy_from_slice(&0x02u32.to_le_bytes()); // FALLOC_FL_PUNCH_HOLE unsupported
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FALLOCATE, 62, alpha_ino, &fa_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 62).0, FUSE_EOPNOTSUPP);

    // 7. FUSE_LSEEK (SEEK_DATA, SEEK_HOLE, ENXIO past EOF, EINVAL bad whence).
    let mut ls_in = [0u8; 24];
    ls_in[8..16].copy_from_slice(&5u64.to_le_bytes());
    ls_in[16..20].copy_from_slice(&SEEK_DATA.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 70, alpha_ino, &ls_in),
    )
    .unwrap();
    let (err, payload) = decode_reply(&resp, 70);
    assert_eq!(err, 0);
    assert_eq!(read_u64(payload, 0), 5);

    ls_in[16..20].copy_from_slice(&SEEK_HOLE.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 71, alpha_ino, &ls_in),
    )
    .unwrap();
    let (err, payload) = decode_reply(&resp, 71);
    assert_eq!(err, 0);
    assert_eq!(read_u64(payload, 0), 20);

    ls_in[8..16].copy_from_slice(&20u64.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 72, alpha_ino, &ls_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 72).0, FUSE_ENXIO);

    ls_in[8..16].copy_from_slice(&0u64.to_le_bytes());
    ls_in[16..20].copy_from_slice(&99u32.to_le_bytes());
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LSEEK, 73, alpha_ino, &ls_in),
    )
    .unwrap();
    assert_eq!(decode_reply(&resp, 73).0, FUSE_EINVAL);
}

#[test]
fn passthrough_backing_table_and_fail_closed_mount_probe() {
    let mut table = PassthroughBackingTable::new();
    assert!(table.is_empty());
    let id1 = table.register_backing("/tmp/backing-a");
    let id2 = table.register_backing("/tmp/backing-b");
    assert_ne!(id1, 0);
    assert_ne!(id1, id2);
    assert_eq!(table.len(), 2);
    assert_eq!(table.lookup_backing(id1), Some(Path::new("/tmp/backing-a")));
    assert!(table.register_backing_with_id(0, "/tmp/bad").is_err());
    table
        .register_backing_with_id(42, "/tmp/kernel-assigned")
        .unwrap();
    assert_eq!(
        table.lookup_backing(42),
        Some(Path::new("/tmp/kernel-assigned"))
    );
    assert_eq!(
        table.unregister_backing(id1),
        Some(PathBuf::from("/tmp/backing-a"))
    );
    assert_eq!(table.lookup_backing(id1), None);

    // Negative fd rejected before any ioctl.
    assert!(matches!(
        ioctl_backing_open(-1, 0),
        Err(VfsError::InvalidArgument(_))
    ));
    assert!(matches!(
        ioctl_backing_close(-1, 1),
        Err(VfsError::InvalidArgument(_))
    ));

    // Mount probe validation: missing mountpoint & invalid fsname fail closed.
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no-such-dir");
    let bad_missing = mount_dev_fuse_linux(&LinuxMountConfig {
        mountpoint: missing,
        fsname: "arks-test".into(),
        allow_other: false,
        read_only: false,
    });
    assert!(bad_missing.is_err());

    let bad_fsname = mount_dev_fuse_linux(&LinuxMountConfig {
        mountpoint: dir.path().to_path_buf(),
        fsname: "bad,option".into(),
        allow_other: false,
        read_only: false,
    });
    assert!(bad_fsname.is_err());

    // Real mount attempt in container/CI must either honestly fail closed (host-gated)
    // or cleanly mount and unmount on a privileged host.
    match mount_dev_fuse_linux(&LinuxMountConfig {
        mountpoint: dir.path().to_path_buf(),
        fsname: "arks-probe".into(),
        allow_other: false,
        read_only: true,
    }) {
        Ok(handle) => {
            assert_eq!(handle.mountpoint(), dir.path());
            let _ = unmount_fuse_path(handle.mountpoint());
        }
        Err(err) => {
            assert!(
                matches!(
                    err,
                    VfsError::PermissionDenied(_) | VfsError::Unsupported(_) | VfsError::Io(_)
                ),
                "unexpected mount probe error variant: {err:?}"
            );
        }
    }
}
