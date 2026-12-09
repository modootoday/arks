//! Clean-room unit & wire-protocol tests for `arks-vfs`:
//! - Lazy `VirtualTreeFs` projection + copy-on-write overlay + structural-sharing commit
//! - Linux FUSE v7 ABI wire frame codec (`FUSE_INIT`, `LOOKUP`, `GETATTR`, `READDIR`, `OPEN`, `READ`, `WRITE`)
//! - OS CoW reflink helper (`clone_file_cow`) with safe copy fallback
//! - `DirtyDirWatcher` (`inotify` on Linux / mtime poll fallback) feeding `DirstateV2`

#![cfg(feature = "vfs")]

use arks_hash::ObjectFormat;
use arks_kinetic::{ChangeUid, DirstateV2, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use arks_vfs::{
    DirtyDirWatcher, FUSE_GETATTR, FUSE_INIT, FUSE_LOOKUP, FUSE_READ, FUSE_READDIR, FUSE_WRITE,
    FuseInHeader, FuseOutHeader, VirtualTreeFs, clone_file_cow, dispatch_fuse_frame,
    probe_platform_vfs_capabilities,
};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn sig() -> Signature {
    Signature {
        name: "VFS Tester".into(),
        email: "vfs@example.com".into(),
        timestamp: 1000,
        timezone: "+0000".into(),
    }
}

fn init_repo_with_files(dir: &Path) -> (Repository, KineticStore, Oid) {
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
            &RawObject::new(ObjectKind::Blob, b"hello vfs world\n"),
        )
        .unwrap();
    let b_untouched = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"never fetched\n"),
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
    let untouched_tree = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "cold.txt".into(),
                    oid: b_untouched,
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
                        name: "cold".into(),
                        oid: untouched_tree,
                    },
                    TreeEntry {
                        mode: TreeMode::Tree,
                        name: "hot".into(),
                        oid: sub_tree,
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
                author: sig(),
                committer: sig(),
                message: "seed vfs repo\n".into(),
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
    (repo, kstore, c0)
}

fn make_frame(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
    let hdr = FuseInHeader {
        len: (FuseInHeader::SIZE + body.len()) as u32,
        opcode,
        unique,
        nodeid,
        uid: 1000,
        gid: 1000,
        pid: 42,
        padding: 0,
    };
    let mut out = Vec::with_capacity(hdr.len as usize);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(body);
    out
}

#[test]
fn virtual_tree_fs_lazy_projection_and_fuse_v7_frame_dispatch() {
    let dir = TempDir::new().unwrap();
    let (mut repo, kstore, c0) = init_repo_with_files(dir.path());
    let mut vfs = VirtualTreeFs::open(&repo, "vfs-test", c0).unwrap();

    // 0 lazy fetches on open!
    assert_eq!(vfs.lazy_fetches, 0);

    // 1. FUSE_INIT handshake
    let resp_init =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 1, 0, &[])).unwrap();
    let out_hdr = FuseOutHeader::decode(&resp_init).unwrap();
    assert_eq!(out_hdr.error, 0);
    assert_eq!(out_hdr.unique, 1);

    // 2. FUSE_READDIR on root inode 1
    let resp_rd =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_READDIR, 2, 1, &[])).unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_rd).unwrap().error, 0);
    assert!(resp_rd.len() > FuseOutHeader::SIZE);

    // 3. FUSE_LOOKUP `hot` -> `hello.txt`
    let resp_hot =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_LOOKUP, 3, 1, b"hot\0")).unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_hot).unwrap().error, 0);
    let hot_ino = u64::from_le_bytes(resp_hot[16..24].try_into().unwrap());

    let resp_file = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, 4, hot_ino, b"hello.txt\0"),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_file).unwrap().error, 0);
    let file_ino = u64::from_le_bytes(resp_file[16..24].try_into().unwrap());
    // Exactly 1 lazy blob fetch (`hot/hello.txt`), `cold/cold.txt` was NEVER fetched!
    assert_eq!(vfs.lazy_fetches, 1);

    // 4. FUSE_GETATTR + FUSE_READ
    let resp_attr =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, 5, file_ino, &[])).unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_attr).unwrap().error, 0);

    let mut read_in = vec![0u8; 20];
    read_in[8..16].copy_from_slice(&0u64.to_le_bytes()); // offset 0
    read_in[16..20].copy_from_slice(&64u32.to_le_bytes()); // size 64
    let resp_read = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, 6, file_ino, &read_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_read).unwrap().error, 0);
    assert_eq!(&resp_read[16..], b"hello vfs world\n");

    // 5. FUSE_WRITE copy-on-write mutation + commit directly to Git ODB!
    let new_data = b"HELLO VFS EDITED";
    let mut write_in = vec![0u8; 40 + new_data.len()];
    write_in[8..16].copy_from_slice(&0u64.to_le_bytes());
    write_in[16..20].copy_from_slice(&(new_data.len() as u32).to_le_bytes());
    write_in[40..].copy_from_slice(new_data);
    let resp_write = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_WRITE, 7, file_ino, &write_in),
    )
    .unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_write).unwrap().error, 0);

    let (c1, _) = vfs
        .commit(
            &mut repo,
            &kstore,
            sig(),
            "vfs-bot",
            "vfs cow edit\n".into(),
            None,
        )
        .unwrap();
    assert_ne!(c1, c0);
    let reread = vfs.read(&repo, file_ino, 0, 64).unwrap();
    assert_eq!(reread, b"HELLO VFS EDITED");

    // Missing lookup returns -ENOENT (-2) cleanly!
    let resp_missing =
        dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_LOOKUP, 8, 1, b"nope\0")).unwrap();
    assert_eq!(FuseOutHeader::decode(&resp_missing).unwrap().error, -2);
}

#[test]
fn cow_clone_and_dirty_dir_watcher_feed_dirstate_v2() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("src.txt");
    let dst = dir.path().join("nested/dst.txt");
    fs::write(&src, b"copy-on-write payload\n").unwrap();
    let outcome = clone_file_cow(&src, &dst).unwrap();
    assert_eq!(outcome.bytes, 22);
    assert_eq!(fs::read(&dst).unwrap(), b"copy-on-write payload\n");

    // Probe platform capabilities without panicking.
    let caps = probe_platform_vfs_capabilities();
    assert!(!caps.os.is_empty());
    assert!(!caps.primary_backend.is_empty());

    // Watcher + DirstateV2 integration!
    let wt = TempDir::new().unwrap();
    fs::create_dir_all(wt.path().join("alpha")).unwrap();
    fs::create_dir_all(wt.path().join("beta")).unwrap();
    fs::write(wt.path().join("alpha/a.rs"), b"fn a() {}\n").unwrap();
    fs::write(wt.path().join("beta/b.rs"), b"fn b() {}\n").unwrap();

    let (mut ds, _) = DirstateV2::build_full(wt.path()).unwrap();
    let mut watcher = DirtyDirWatcher::watch(wt.path()).unwrap();

    // Touch only `beta/new.rs`!
    fs::write(wt.path().join("beta/new.rs"), b"fn new_b() {}\n").unwrap();
    let mut dirty = watcher.drain_dirty_dirs().unwrap();
    if !dirty.iter().any(|d| d == "beta") {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline && !dirty.iter().any(|d| d == "beta") {
            std::thread::sleep(std::time::Duration::from_millis(20));
            dirty.extend(watcher.drain_dirty_dirs().unwrap());
        }
    }
    assert!(
        dirty.iter().any(|d| d == "beta"),
        "watcher must report dirty dir `beta`, got {dirty:?}"
    );
    let rep = ds.scan_incremental(wt.path(), Some(&dirty)).unwrap();
    assert_eq!(rep.added, vec!["beta/new.rs"]);
}
