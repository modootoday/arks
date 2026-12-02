use super::*;
use arks_hash::ObjectFormat;
use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_store::ObjectStore;
use std::fs;
use tempfile::TempDir;

fn test_sig() -> Signature {
    Signature {
        name: "NFS Tester".into(),
        email: "nfs@example.com".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    }
}

fn init_test_repo(dir: &Path) -> (PathBuf, Oid) {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

    let mut repo = Repository::open(&git_dir).unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let b_hello = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"hello nfs v3\n"),
        )
        .unwrap();
    let b_script = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho ok\n"),
        )
        .unwrap();
    let sub_tree = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "hello.txt".into(),
                    oid: b_hello,
                }])
                .unwrap()
                .encode()
                .unwrap(),
            ),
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
                        mode: TreeMode::Tree,
                        name: "docs".into(),
                        oid: sub_tree,
                    },
                    TreeEntry {
                        mode: TreeMode::Executable,
                        name: "run.sh".into(),
                        oid: b_script,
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
                message: "seed nfsv3 test repo\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &c0, None)
        .unwrap();
    (git_dir, c0)
}

fn build_rpc_call(xid: u32, prog: u32, vers: u32, proc_num: u32, args: &[u8]) -> Vec<u8> {
    let mut enc = XdrEncoder::with_capacity(48 + args.len());
    enc.push_u32(xid);
    enc.push_u32(RPC_MSG_CALL);
    enc.push_u32(RPC_VERSION);
    enc.push_u32(prog);
    enc.push_u32(vers);
    enc.push_u32(proc_num);
    enc.push_u32(AUTH_NONE);
    enc.push_u32(0);
    enc.push_u32(AUTH_NONE);
    enc.push_u32(0);
    let mut out = enc.into_bytes();
    out.extend_from_slice(args);
    out
}

struct TestRpcClient {
    stream: TcpStream,
    next_xid: u32,
}

impl TestRpcClient {
    fn connect(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        Self {
            stream,
            next_xid: 1,
        }
    }

    fn call(&mut self, prog: u32, vers: u32, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
        let xid = self.next_xid;
        self.next_xid += 1;
        let req = build_rpc_call(xid, prog, vers, proc_num, args);
        write_rpc_record(&mut self.stream, &req).unwrap();
        let rep = read_rpc_record(&mut self.stream).unwrap().unwrap();
        (xid, rep)
    }

    fn mount(&mut self, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
        self.call(MOUNT_PROGRAM, MOUNT_VERSION, proc_num, args)
    }

    fn nfs(&mut self, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
        self.call(NFS_PROGRAM, NFS_VERSION, proc_num, args)
    }
}

fn verify_accepted_ok<'a>(reply: &'a [u8], expected_xid: u32) -> XdrDecoder<'a> {
    let mut dec = XdrDecoder::new(reply);
    assert_eq!(dec.read_u32().unwrap(), expected_xid);
    assert_eq!(dec.read_u32().unwrap(), RPC_MSG_REPLY);
    assert_eq!(dec.read_u32().unwrap(), RPC_REPLY_ACCEPTED);
    assert_eq!(dec.read_u32().unwrap(), AUTH_NONE);
    assert_eq!(dec.read_opaque().unwrap().len(), 0);
    assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_SUCCESS);
    dec
}

fn skip_fattr3(dec: &mut XdrDecoder<'_>) -> (u32, u32, u64, u64) {
    let ftype = dec.read_u32().unwrap();
    let mode = dec.read_u32().unwrap();
    let _nlink = dec.read_u32().unwrap();
    let _uid = dec.read_u32().unwrap();
    let _gid = dec.read_u32().unwrap();
    let size = dec.read_u64().unwrap();
    let _used = dec.read_u64().unwrap();
    let _rdev1 = dec.read_u32().unwrap();
    let _rdev2 = dec.read_u32().unwrap();
    let _fsid = dec.read_u64().unwrap();
    let fileid = dec.read_u64().unwrap();
    for _ in 0..6 {
        let _ = dec.read_u32().unwrap();
    }
    (ftype, mode, size, fileid)
}

fn skip_post_op_attr(dec: &mut XdrDecoder<'_>) -> Option<(u32, u32, u64, u64)> {
    if dec.read_bool().unwrap() {
        Some(skip_fattr3(dec))
    } else {
        None
    }
}

fn skip_wcc_data(dec: &mut XdrDecoder<'_>) -> Option<(u32, u32, u64, u64)> {
    if dec.read_bool().unwrap() {
        let _size = dec.read_u64().unwrap();
        for _ in 0..4 {
            let _ = dec.read_u32().unwrap();
        }
    }
    skip_post_op_attr(dec)
}

fn push_sattr3(enc: &mut XdrEncoder, mode: Option<u32>, size: Option<u64>) {
    match mode {
        Some(m) => {
            enc.push_bool(true);
            enc.push_u32(m);
        }
        None => enc.push_bool(false),
    }
    enc.push_bool(false);
    enc.push_bool(false);
    match size {
        Some(s) => {
            enc.push_bool(true);
            enc.push_u64(s);
        }
        None => enc.push_bool(false),
    }
    enc.push_u32(0);
    enc.push_u32(0);
}

fn fh_arg(ino: u64) -> Vec<u8> {
    let mut enc = XdrEncoder::new();
    enc.push_fh(ino);
    enc.into_bytes()
}

fn dirop_arg(dir_ino: u64, name: &str) -> Vec<u8> {
    let mut enc = XdrEncoder::new();
    enc.push_fh(dir_ino);
    enc.push_string(name);
    enc.into_bytes()
}

#[test]
fn loopback_nfsv3_full_mount_and_posix_rpc_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let (git_dir, c0) = init_test_repo(tmp.path());

    let mut server = LoopbackNfsV3Server::spawn(git_dir, "nfsv3-e2e".to_string(), c0).unwrap();
    let addr = server.addr();
    let mount_args = macos_mount_nfs_args(addr, Path::new("/tmp/arks-mnt"));
    assert_eq!(mount_args[0], "-o");
    assert!(mount_args[1].contains(&format!("port={},mountport={}", addr.port(), addr.port())));
    assert_eq!(mount_args[2], format!("127.0.0.1:{DEFAULT_EXPORT_PATH}"));
    assert_eq!(mount_args[3], "/tmp/arks-mnt");

    let mut cli = TestRpcClient::connect(addr);

    // 1. MOUNT NULL & EXPORT
    let (id, rep) = cli.mount(MOUNTPROC3_NULL, &[]);
    let _ = verify_accepted_ok(&rep, id);

    let (id, rep) = cli.mount(MOUNTPROC3_EXPORT, &[]);
    let mut dec = verify_accepted_ok(&rep, id);
    assert!(dec.read_bool().unwrap());
    assert_eq!(dec.read_string().unwrap(), DEFAULT_EXPORT_PATH);
    assert!(dec.read_bool().unwrap());
    assert_eq!(dec.read_string().unwrap(), "127.0.0.1");
    assert!(!dec.read_bool().unwrap());
    assert!(!dec.read_bool().unwrap());

    // 2. MOUNT MNT & DUMP
    let mut args = XdrEncoder::new();
    args.push_string(DEFAULT_EXPORT_PATH);
    let (id, rep) = cli.mount(MOUNTPROC3_MNT, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), MNT3_OK);
    let root_ino = dec.read_fh().unwrap().unwrap();
    assert_eq!(root_ino, ROOT_INODE);
    assert_eq!(dec.read_u32().unwrap(), 2);
    assert_eq!(dec.read_u32().unwrap(), AUTH_NONE);
    assert_eq!(dec.read_u32().unwrap(), AUTH_SYS);

    let (id, rep) = cli.mount(MOUNTPROC3_DUMP, &[]);
    let mut dec = verify_accepted_ok(&rep, id);
    assert!(dec.read_bool().unwrap());
    assert_eq!(dec.read_string().unwrap(), "127.0.0.1");
    assert_eq!(dec.read_string().unwrap(), DEFAULT_EXPORT_PATH);
    assert!(!dec.read_bool().unwrap());

    // 3. NFS NULL & GETATTR(root)
    let (id, rep) = cli.nfs(NFSPROC3_NULL, &[]);
    let _ = verify_accepted_ok(&rep, id);

    let root_arg = fh_arg(root_ino);
    let (id, rep) = cli.nfs(NFSPROC3_GETATTR, &root_arg);
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let (ftype, mode, _size, fileid) = skip_fattr3(&mut dec);
    assert_eq!(ftype, NF3DIR);
    assert_eq!(mode, 0o755);
    assert_eq!(fileid, ROOT_INODE);

    // 4. LOOKUP docs -> ".." -> hello.txt + READ
    let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(root_ino, "docs"));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let docs_ino = dec.read_fh().unwrap().unwrap();
    assert_eq!(skip_post_op_attr(&mut dec).unwrap().0, NF3DIR);

    let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(docs_ino, ".."));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    assert_eq!(dec.read_fh().unwrap().unwrap(), ROOT_INODE);

    let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(docs_ino, "hello.txt"));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let hello_ino = dec.read_fh().unwrap().unwrap();

    let mut args = XdrEncoder::new();
    args.push_fh(hello_ino);
    args.push_u64(0);
    args.push_u32(4096);
    let (id, rep) = cli.nfs(NFSPROC3_READ, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    let read_count = dec.read_u32().unwrap();
    assert!(dec.read_bool().unwrap());
    let bytes = dec.read_opaque().unwrap();
    assert_eq!(read_count as usize, bytes.len());
    assert_eq!(bytes, b"hello nfs v3\n");

    // 5. ACCESS on executable `run.sh`
    let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(root_ino, "run.sh"));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let script_ino = dec.read_fh().unwrap().unwrap();

    let mut args = XdrEncoder::new();
    args.push_fh(script_ino);
    args.push_u32(ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXECUTE);
    let (id, rep) = cli.nfs(NFSPROC3_ACCESS, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert_eq!(
        dec.read_u32().unwrap(),
        ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXECUTE
    );

    // 6. CREATE + WRITE + COMMIT + SETATTR
    let mut args = XdrEncoder::new();
    args.push_fh(root_ino);
    args.push_string("notes.txt");
    args.push_u32(CREATE_GUARDED);
    push_sattr3(&mut args, Some(0o644), None);
    let (id, rep) = cli.nfs(NFSPROC3_CREATE, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    assert!(dec.read_bool().unwrap());
    let notes_ino = dec.read_fh().unwrap().unwrap();

    let payload = b"kinetic loopback write";
    let mut args = XdrEncoder::new();
    args.push_fh(notes_ino);
    args.push_u64(0);
    args.push_u32(payload.len() as u32);
    args.push_u32(FILE_SYNC);
    args.push_opaque(payload);
    let (id, rep) = cli.nfs(NFSPROC3_WRITE, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_wcc_data(&mut dec);
    assert_eq!(dec.read_u32().unwrap(), payload.len() as u32);
    assert_eq!(dec.read_u32().unwrap(), FILE_SYNC);
    assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_WRITE_VERIFIER);

    let mut args = XdrEncoder::new();
    args.push_fh(notes_ino);
    args.push_u64(0);
    args.push_u32(0);
    let (id, rep) = cli.nfs(NFSPROC3_COMMIT, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_wcc_data(&mut dec);
    assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_WRITE_VERIFIER);

    let mut args = XdrEncoder::new();
    args.push_fh(notes_ino);
    push_sattr3(&mut args, Some(0o755), Some(7));
    args.push_bool(false);
    let (id, rep) = cli.nfs(NFSPROC3_SETATTR, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let after = skip_wcc_data(&mut dec).unwrap();
    assert_eq!(after.1, 0o755);
    assert_eq!(after.2, 7);

    // 7. MKDIR + SYMLINK + READLINK
    let mut args = XdrEncoder::new();
    args.push_fh(root_ino);
    args.push_string("scratch");
    push_sattr3(&mut args, Some(0o755), None);
    let (id, rep) = cli.nfs(NFSPROC3_MKDIR, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    assert!(dec.read_bool().unwrap());
    let scratch_ino = dec.read_fh().unwrap().unwrap();

    let mut args = XdrEncoder::new();
    args.push_fh(scratch_ino);
    args.push_string("latest");
    push_sattr3(&mut args, None, None);
    args.push_string("../docs/hello.txt");
    let (id, rep) = cli.nfs(NFSPROC3_SYMLINK, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    assert!(dec.read_bool().unwrap());
    let sym_ino = dec.read_fh().unwrap().unwrap();

    let (id, rep) = cli.nfs(NFSPROC3_READLINK, &fh_arg(sym_ino));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert_eq!(dec.read_opaque().unwrap(), b"../docs/hello.txt");

    // 8. READDIR & READDIRPLUS on root
    let mut args = XdrEncoder::new();
    args.push_fh(root_ino);
    args.push_u64(0);
    args.push_fixed_opaque(&[0u8; 8]);
    args.push_u32(8192);
    let (id, rep) = cli.nfs(NFSPROC3_READDIR, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_COOKIE_VERIFIER);
    let mut names = Vec::new();
    while dec.read_bool().unwrap() {
        let _fid = dec.read_u64().unwrap();
        names.push(dec.read_string().unwrap());
        let _cookie = dec.read_u64().unwrap();
    }
    assert!(dec.read_bool().unwrap());
    for expected in [".", "..", "docs", "notes.txt", "scratch"] {
        assert!(names.iter().any(|n| n == expected));
    }

    let mut args = XdrEncoder::new();
    args.push_fh(root_ino);
    args.push_u64(0);
    args.push_fixed_opaque(&[0u8; 8]);
    args.push_u32(4096);
    args.push_u32(16_384);
    let (id, rep) = cli.nfs(NFSPROC3_READDIRPLUS, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    let _ = dec.read_fixed_opaque(8).unwrap();
    let mut plus_names = Vec::new();
    while dec.read_bool().unwrap() {
        let fid = dec.read_u64().unwrap();
        plus_names.push(dec.read_string().unwrap());
        let _cookie = dec.read_u64().unwrap();
        assert_eq!(skip_post_op_attr(&mut dec).unwrap().3, fid);
        assert!(dec.read_bool().unwrap());
        assert_eq!(dec.read_fh().unwrap().unwrap(), fid);
    }
    assert!(dec.read_bool().unwrap());
    assert_eq!(plus_names, names);

    // 9. RENAME + REMOVE + RMDIR
    let mut args = XdrEncoder::new();
    args.push_fh(root_ino);
    args.push_string("notes.txt");
    args.push_fh(scratch_ino);
    args.push_string("renamed.txt");
    let (id, rep) = cli.nfs(NFSPROC3_RENAME, &args.into_bytes());
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);

    for entry_name in ["renamed.txt", "latest"] {
        let (id, rep) = cli.nfs(NFSPROC3_REMOVE, &dirop_arg(scratch_ino, entry_name));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    }

    let (id, rep) = cli.nfs(NFSPROC3_RMDIR, &dirop_arg(root_ino, "scratch"));
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);

    // 10. FSSTAT + FSINFO + PATHCONF
    let (id, rep) = cli.nfs(NFSPROC3_FSSTAT, &root_arg);
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert!(dec.read_u64().unwrap() > 0);
    assert!(dec.read_u64().unwrap() > 0);

    let (id, rep) = cli.nfs(NFSPROC3_FSINFO, &root_arg);
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert_eq!(dec.read_u32().unwrap(), MAX_NFS_IO_BYTES as u32);

    let (id, rep) = cli.nfs(NFSPROC3_PATHCONF, &root_arg);
    let mut dec = verify_accepted_ok(&rep, id);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    let _ = skip_post_op_attr(&mut dec);
    assert_eq!(dec.read_u32().unwrap(), 1);
    assert_eq!(dec.read_u32().unwrap(), 255);
    assert!(dec.read_bool().unwrap());
    assert!(dec.read_bool().unwrap());
    assert!(!dec.read_bool().unwrap());
    assert!(dec.read_bool().unwrap());

    // 11. MOUNT UMNT & DUMP empty
    let mut args = XdrEncoder::new();
    args.push_string(DEFAULT_EXPORT_PATH);
    let (id, rep) = cli.mount(MOUNTPROC3_UMNT, &args.into_bytes());
    let _ = verify_accepted_ok(&rep, id);

    let (id, rep) = cli.mount(MOUNTPROC3_DUMP, &[]);
    let mut dec = verify_accepted_ok(&rep, id);
    assert!(!dec.read_bool().unwrap());

    drop(cli);
    server.stop();
}

#[test]
fn rpc_record_marking_multi_fragment_and_dispatch_error_paths() {
    let mut wire = Vec::new();
    wire.extend_from_slice(&4u32.to_be_bytes());
    wire.extend_from_slice(b"ARKS");
    wire.extend_from_slice(&(RM_LAST_FRAGMENT | 4u32).to_be_bytes());
    wire.extend_from_slice(b"NFS3");
    let mut cursor = io::Cursor::new(wire);
    assert_eq!(read_rpc_record(&mut cursor).unwrap().unwrap(), b"ARKSNFS3");
    assert!(read_rpc_record(&mut cursor).unwrap().is_none());

    let oversized_hdr = (RM_LAST_FRAGMENT | ((MAX_RPC_RECORD_BYTES as u32) + 1)).to_be_bytes();
    let mut bad_cursor = io::Cursor::new(oversized_hdr.as_slice());
    assert!(read_rpc_record(&mut bad_cursor).is_err());

    let tmp = TempDir::new().unwrap();
    let (git_dir, c0) = init_test_repo(tmp.path());
    let repo = Repository::open(&git_dir).unwrap();
    let mut fs = VirtualTreeFs::open(&repo, "err-test", c0).unwrap();
    let mut mounts = Vec::new();

    let call = build_rpc_call(7, 999_999, 1, 0, &[]);
    let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    let mut dec = XdrDecoder::new(&rep);
    assert_eq!(dec.read_u32().unwrap(), 7);
    assert_eq!(dec.read_u32().unwrap(), RPC_MSG_REPLY);
    assert_eq!(dec.read_u32().unwrap(), RPC_REPLY_ACCEPTED);
    let _ = dec.skip_opaque_auth().unwrap();
    assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_PROG_UNAVAIL);

    let call = build_rpc_call(8, NFS_PROGRAM, 2, NFSPROC3_NULL, &[]);
    let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    let mut dec = XdrDecoder::new(&rep);
    assert_eq!(dec.read_u32().unwrap(), 8);
    let _ = dec.read_u32().unwrap();
    let _ = dec.read_u32().unwrap();
    let _ = dec.skip_opaque_auth().unwrap();
    assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_PROG_MISMATCH);
    assert_eq!(dec.read_u32().unwrap(), 3);
    assert_eq!(dec.read_u32().unwrap(), 3);

    let mut args = XdrEncoder::new();
    args.push_string("/nope");
    let call = build_rpc_call(
        9,
        MOUNT_PROGRAM,
        MOUNT_VERSION,
        MOUNTPROC3_MNT,
        &args.into_bytes(),
    );
    let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    let mut dec = verify_accepted_ok(&rep, 9);
    assert_eq!(dec.read_u32().unwrap(), MNT3ERR_NOENT);

    mounts.push("/arks".to_string());
    let call = build_rpc_call(10, MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_UMNTALL, &[]);
    let _ = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    assert!(mounts.is_empty());

    let mut args = XdrEncoder::new();
    args.push_opaque(b"short");
    let call = build_rpc_call(
        11,
        NFS_PROGRAM,
        NFS_VERSION,
        NFSPROC3_GETATTR,
        &args.into_bytes(),
    );
    let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    let mut dec = verify_accepted_ok(&rep, 11);
    assert_eq!(dec.read_u32().unwrap(), NFS3ERR_STALE);

    let mut args = XdrEncoder::new();
    args.push_fh(ROOT_INODE);
    args.push_string("excl.txt");
    args.push_u32(CREATE_EXCLUSIVE);
    args.push_fixed_opaque(b"VERF1234");
    let call = build_rpc_call(
        12,
        NFS_PROGRAM,
        NFS_VERSION,
        NFSPROC3_CREATE,
        &args.into_bytes(),
    );
    let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
    let mut dec = verify_accepted_ok(&rep, 12);
    assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
    assert_eq!(fs.open_handle_count(), 0);
}
