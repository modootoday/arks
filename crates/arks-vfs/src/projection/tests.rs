use super::*;
use arks_kinetic::{ChangeUid, KineticCommitSpec, Visibility};
use arks_object::{RawObject, TreeEntry};
use arks_store::ObjectStore;
use std::fs;
use std::sync::Mutex;
use tempfile::TempDir;

fn test_sig() -> Signature {
    Signature {
        name: "Projection Tester".into(),
        email: "proj@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    }
}

fn init_repo_with_blobs(blobs: &[(&str, TreeMode, &[u8])]) -> (TempDir, Repository, Oid) {
    let dir = TempDir::new().unwrap();
    let git_dir = dir.path().join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let mut repo = Repository::open(&git_dir).unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let mut entries = Vec::new();
    for &(name, mode, payload) in blobs {
        let oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, payload),
            )
            .unwrap();
        entries.push(TreeEntry {
            mode,
            name: name.to_string(),
            oid,
        });
    }
    let root_tree = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(entries).unwrap().encode().unwrap(),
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
                message: "seed projection test\n".into(),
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
    (dir, repo, c0)
}

#[derive(Debug)]
struct MapHydrator {
    blobs: HashMap<Oid, Vec<u8>>,
    calls: Mutex<Vec<(Oid, String)>>,
}

impl BlobHydrator for MapHydrator {
    fn hydrate_blob(&self, oid: &Oid, rel_path: &str) -> Result<Vec<u8>, VfsError> {
        self.calls
            .lock()
            .unwrap()
            .push((*oid, rel_path.to_string()));
        self.blobs
            .get(oid)
            .cloned()
            .ok_or_else(|| VfsError::NotFound(format!("remote blob {}", oid.to_hex())))
    }
}

#[test]
fn bounded_lru_evicts_least_recently_used_and_respects_cap() {
    let (_dir, repo, c0) = init_repo_with_blobs(&[
        ("a.bin", TreeMode::File, &[b'a'; 10]),
        ("b.bin", TreeMode::File, &[b'b'; 10]),
        ("c.bin", TreeMode::File, &[b'c'; 10]),
        ("huge.bin", TreeMode::File, &[b'h'; 25]),
    ]);
    let mut vfs = VirtualTreeFs::open(&repo, "lru-ws", c0)
        .unwrap()
        .with_read_cache_max_bytes(20);
    assert_eq!(vfs.read_cache_max_bytes(), 20);
    assert_eq!(vfs.read_cache_bytes(), 0);
    assert_eq!(vfs.read_cache_len(), 0);

    let a = vfs.lookup(&repo, ROOT_INODE, "a.bin").unwrap();
    let b = vfs.lookup(&repo, ROOT_INODE, "b.bin").unwrap();
    assert_eq!(vfs.read_cache_bytes(), 20);
    assert_eq!(vfs.read_cache_len(), 2);
    assert_eq!(vfs.read_cache_misses(), 2);
    assert_eq!(vfs.read_cache_evictions(), 0);

    // Touch `a.bin` so `b.bin` becomes the LRU entry.
    assert_eq!(vfs.read(&repo, a.ino, 0, 10).unwrap(), vec![b'a'; 10]);
    assert_eq!(vfs.read_cache_hits(), 1);

    // Loading `c.bin` (10B) must evict `b.bin` and keep `a.bin` + `c.bin`.
    let c = vfs.lookup(&repo, ROOT_INODE, "c.bin").unwrap();
    assert_eq!(vfs.read_cache_bytes(), 20);
    assert_eq!(vfs.read_cache_len(), 2);
    assert_eq!(vfs.read_cache_evictions(), 1);

    // `a.bin` and `c.bin` hit cache; `b.bin` misses and re-evicts `a.bin`.
    let hits_before = vfs.read_cache_hits();
    assert_eq!(vfs.read(&repo, a.ino, 0, 10).unwrap(), vec![b'a'; 10]);
    assert_eq!(vfs.read(&repo, c.ino, 0, 10).unwrap(), vec![b'c'; 10]);
    assert_eq!(vfs.read_cache_hits(), hits_before + 2);

    let misses_before = vfs.read_cache_misses();
    assert_eq!(vfs.read(&repo, b.ino, 0, 10).unwrap(), vec![b'b'; 10]);
    assert_eq!(vfs.read_cache_misses(), misses_before + 1);
    assert!(vfs.read_cache_bytes() <= 20);

    // Oversized entry (> max_bytes) is served cleanly without exceeding cap.
    let huge = vfs.lookup(&repo, ROOT_INODE, "huge.bin").unwrap();
    assert_eq!(vfs.read(&repo, huge.ino, 0, 25).unwrap(), vec![b'h'; 25]);
    assert!(vfs.read_cache_bytes() <= 20);

    // Dynamic shrinking evicts down to new cap (including cap == 0).
    vfs.set_read_cache_max_bytes(10);
    assert!(vfs.read_cache_bytes() <= 10);
    assert_eq!(vfs.read_cache_len(), 1);

    vfs.set_read_cache_max_bytes(0);
    assert_eq!(vfs.read_cache_bytes(), 0);
    assert_eq!(vfs.read_cache_len(), 0);
    assert_eq!(vfs.read(&repo, a.ino, 0, 4).unwrap(), vec![b'a'; 4]);
    assert_eq!(vfs.read_cache_bytes(), 0);
}

#[test]
fn lazy_blob_hydrator_verifies_oid_and_fails_closed_on_corruption() {
    let dir = TempDir::new().unwrap();
    let git_dir = dir.path().join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let mut repo = Repository::open(&git_dir).unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let good_payload = b"hydrated promisor payload\n".to_vec();
    let good_digest = arks_hash::hash_object(ObjectFormat::Sha1, "blob", &good_payload).unwrap();
    let good_oid = Oid::from_bytes(OidKind::Sha1, good_digest.as_bytes()).unwrap();

    let bad_expected_payload = b"expected original payload\n";
    let bad_digest =
        arks_hash::hash_object(ObjectFormat::Sha1, "blob", bad_expected_payload).unwrap();
    let bad_oid = Oid::from_bytes(OidKind::Sha1, bad_digest.as_bytes()).unwrap();

    // Store ONLY the tree and commit; omit both blobs from `.git/objects` (promisor clone).
    let root_tree = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "corrupt.txt".into(),
                        oid: bad_oid,
                    },
                    TreeEntry {
                        mode: TreeMode::File,
                        name: "promisor.txt".into(),
                        oid: good_oid,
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
                message: "seed promisor tree\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    let mut remote_map = HashMap::new();
    remote_map.insert(good_oid, good_payload.clone());
    remote_map.insert(bad_oid, b"tampered corrupt bytes!\n".to_vec());
    let hydrator = Arc::new(MapHydrator {
        blobs: remote_map,
        calls: Mutex::new(Vec::new()),
    });

    let mut vfs = VirtualTreeFs::open(&repo, "promisor-ws", c0)
        .unwrap()
        .with_blob_hydrator(Arc::clone(&hydrator) as Arc<dyn BlobHydrator>);
    assert_eq!(vfs.lazy_hydrations, 0);

    // Valid promisor blob hydrates, verifies OID, caches in LRU.
    let attr = vfs.lookup(&repo, ROOT_INODE, "promisor.txt").unwrap();
    assert_eq!(attr.size, good_payload.len() as u64);
    assert_eq!(vfs.lazy_hydrations, 1);
    assert_eq!(vfs.read(&repo, attr.ino, 0, 128).unwrap(), good_payload);
    // Second read hits LRU cache (no extra hydration).
    assert_eq!(vfs.lazy_hydrations, 1);
    assert_eq!(hydrator.calls.lock().unwrap().len(), 1);

    // Corrupt promisor blob MUST fail closed with VfsError::Protocol!
    let err = vfs
        .lookup(&repo, ROOT_INODE, "corrupt.txt")
        .expect_err("corrupt hydrated blob must fail OID check");
    assert!(
        matches!(err, VfsError::Protocol(_)),
        "expected Protocol error on OID mismatch, got {err:?}"
    );
    assert_eq!(vfs.lazy_hydrations, 1);
}

#[test]
fn extended_posix_ops_fallocate_fsync_xattr_access_lseek() {
    let (_dir, repo, c0) = init_repo_with_blobs(&[
        ("data.txt", TreeMode::File, b"hello"),
        ("run.sh", TreeMode::Executable, b"#!/bin/sh\n"),
        ("link", TreeMode::Symlink, b"data.txt"),
    ]);
    let mut vfs = VirtualTreeFs::open(&repo, "ops-ws", c0).unwrap();
    assert_eq!(vfs.read_cache_max_bytes(), DEFAULT_READ_CACHE_MAX_BYTES);

    let data = vfs.lookup(&repo, ROOT_INODE, "data.txt").unwrap();
    let exec = vfs.lookup(&repo, ROOT_INODE, "run.sh").unwrap();
    let sym = vfs.lookup(&repo, ROOT_INODE, "link").unwrap();

    // fsync succeeds on live nodes and fails on unknown inode.
    vfs.fsync(&repo, ROOT_INODE, false).unwrap();
    vfs.fsync(&repo, data.ino, true).unwrap();
    assert!(matches!(
        vfs.fsync(&repo, 99_999, false),
        Err(VfsError::NotFound(_))
    ));

    // listxattr + getxattr expose virtual workspace metadata.
    let xnames = vfs.listxattr(&repo, data.ino).unwrap();
    assert_eq!(
        xnames,
        vec![
            "user.arks.workspace",
            "user.arks.kind",
            "user.arks.base_commit"
        ]
    );
    assert_eq!(
        vfs.getxattr(&repo, data.ino, "user.arks.workspace")
            .unwrap(),
        b"ops-ws"
    );
    assert_eq!(
        vfs.getxattr(&repo, data.ino, "user.arks.kind").unwrap(),
        b"file"
    );
    assert_eq!(
        vfs.getxattr(&repo, ROOT_INODE, "user.arks.kind").unwrap(),
        b"dir"
    );
    assert_eq!(
        vfs.getxattr(&repo, sym.ino, "user.arks.kind").unwrap(),
        b"symlink"
    );
    assert_eq!(
        vfs.getxattr(&repo, data.ino, "user.arks.base_commit")
            .unwrap(),
        c0.to_hex().as_bytes()
    );
    assert!(matches!(
        vfs.getxattr(&repo, data.ino, "user.unknown"),
        Err(VfsError::NotFound(_))
    ));

    // access checks F_OK/R_OK/W_OK/X_OK and rejects invalid mask > 7.
    vfs.access(&repo, ROOT_INODE, 5).unwrap(); // R_OK | X_OK on dir
    vfs.access(&repo, exec.ino, 1).unwrap(); // X_OK on 0o755
    vfs.access(&repo, data.ino, 6).unwrap(); // R_OK | W_OK on 0o644
    assert!(matches!(
        vfs.access(&repo, data.ino, 1),
        Err(VfsError::PermissionDenied(_))
    ));
    assert!(matches!(
        vfs.access(&repo, data.ino, 8),
        Err(VfsError::InvalidArgument(_))
    ));

    // lseek SEEK_DATA / SEEK_HOLE + ENXIO at/past EOF.
    assert_eq!(vfs.lseek(&repo, data.ino, 2, SEEK_DATA).unwrap(), 2);
    assert_eq!(vfs.lseek(&repo, data.ino, 2, SEEK_HOLE).unwrap(), 5);
    assert!(matches!(
        vfs.lseek(&repo, data.ino, 5, SEEK_DATA),
        Err(VfsError::NotFound(_))
    ));
    assert!(matches!(
        vfs.lseek(&repo, data.ino, 0, 99),
        Err(VfsError::InvalidArgument(_))
    ));
    assert!(matches!(
        vfs.lseek(&repo, ROOT_INODE, 0, SEEK_DATA),
        Err(VfsError::IsDirectory(_))
    ));

    // fallocate: KEEP_SIZE preserves size, mode=0 zero-extends & invalidates cache.
    vfs.fallocate(&repo, data.ino, FALLOC_FL_KEEP_SIZE, 0, 32)
        .unwrap();
    assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 5);

    vfs.fallocate(&repo, data.ino, 0, 4, 6).unwrap();
    assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 10);
    assert_eq!(
        vfs.read(&repo, data.ino, 0, 16).unwrap(),
        b"hello\0\0\0\0\0"
    );
    assert!(matches!(
        vfs.fallocate(&repo, data.ino, 0x02, 0, 4),
        Err(VfsError::Unsupported(_))
    ));
    assert!(matches!(
        vfs.fallocate(&repo, ROOT_INODE, 0, 0, 4),
        Err(VfsError::IsDirectory(_))
    ));
    assert!(matches!(
        vfs.fallocate(&repo, data.ino, 0, MAX_VFS_FILE_BYTES as u64, 1),
        Err(VfsError::InvalidArgument(_))
    ));

    // Detached open inode supports fallocate + fsync + lseek after unlink.
    let fh = vfs.open_file(&repo, data.ino).unwrap();
    vfs.unlink(&repo, ROOT_INODE, "data.txt").unwrap();
    vfs.fallocate(&repo, data.ino, 0, 10, 4).unwrap();
    assert_eq!(vfs.getattr(&repo, data.ino).unwrap().size, 14);
    vfs.fsync(&repo, data.ino, false).unwrap();
    assert_eq!(vfs.lseek(&repo, data.ino, 10, SEEK_HOLE).unwrap(), 14);
    vfs.release_file(data.ino, fh).unwrap();
}
