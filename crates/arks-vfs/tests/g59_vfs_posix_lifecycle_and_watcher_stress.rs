//! Gate `G59` integration tests for `arks-vfs`:
//! 1. Complete 19-opcode POSIX FUSE v7 lifecycle, inode refcounting/forget,
//!    file-handle tracking, POSIX errno fidelity, and Git ODB commit verification.
//! 2. Multi-frame binary FUSE v7 stream session loop (`serve_fuse_stream`),
//!    fail-closed `/dev/fuse` device guard (`serve_dev_fuse_fd`), and honest
//!    per-OS VFS capability probing (`probe_host_vfs` / `probe_platform_vfs_capabilities`).
//! 3. Dynamic nested directory watcher registration, high-frequency burst stress
//!    against `DirstateV2::scan_incremental` vs `DirstateV2::build_full`,
//!    simulated `IN_Q_OVERFLOW` fail-safe recovery, and malformed inotify buffer fuzzing.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §6.

#![cfg(feature = "vfs")]
#![forbid(unsafe_code)]

use arks_hash::ObjectFormat;
use arks_kinetic::{
    ChangeUid, DirstateEntryKind, DirstateV2, KineticCommitSpec, KineticStore, Visibility,
    lookup_tree_path,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::{Repository, commit_tree_map};
use arks_store::ObjectStore;
use arks_vfs::{
    DirtyDirWatcher, FATTR_MODE, FATTR_SIZE, FUSE_CREATE, FUSE_EACCES, FUSE_EEXIST, FUSE_EINVAL,
    FUSE_EIO, FUSE_EISDIR, FUSE_ENOENT, FUSE_ENOSYS, FUSE_ENOTDIR, FUSE_ENOTEMPTY, FUSE_FLUSH,
    FUSE_FORGET, FUSE_GETATTR, FUSE_INIT, FUSE_KERNEL_MINOR_VERSION, FUSE_KERNEL_VERSION,
    FUSE_LOOKUP, FUSE_MKDIR, FUSE_OPEN, FUSE_READ, FUSE_READDIR, FUSE_READLINK, FUSE_RELEASE,
    FUSE_RENAME, FUSE_RMDIR, FUSE_SETATTR, FUSE_STATFS, FUSE_SYMLINK, FUSE_UNLINK, FUSE_WRITE,
    FuseInHeader, FuseOutHeader, INOTIFY_IN_CREATE, INOTIFY_IN_ISDIR, INOTIFY_IN_Q_OVERFLOW,
    PlatformVfsCapabilities, ROOT_INODE, ReflinkProbe, VfsEntry, VfsError, VfsNodeAttr,
    VfsNodeKind, VfsStatFs, VirtualTreeFs, WatchBackend, WatcherDrainResult, dev_fuse_available,
    dispatch_fuse_frame, encode_raw_inotify_event, probe_host_vfs, probe_platform_vfs_capabilities,
    probe_reflink, serve_dev_fuse_fd, serve_fuse_stream,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;
use tempfile::TempDir;

fn test_sig() -> Signature {
    Signature {
        name: "G59 VFS Tester".into(),
        email: "test@example.invalid".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    }
}

fn put_blob(repo: &mut Repository, data: &[u8]) -> Oid {
    repo.store_mut()
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, data))
        .expect("store blob")
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let encoded = Tree::new(entries)
        .expect("valid tree")
        .encode()
        .expect("encode tree");
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, encoded),
        )
        .expect("store tree")
}

/// Initialize a clean Git repository with base regular files, an executable script,
/// a symlink, and nested directories (including an untouched cold subtree).
fn init_base_repo(dir: &Path) -> (Repository, KineticStore, Oid) {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).expect("create objects dir");
    fs::create_dir_all(git_dir.join("refs/heads")).expect("create refs/heads dir");
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("write HEAD");

    let mut repo = Repository::open(git_dir).expect("open repository");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    let b_readme = put_blob(&mut repo, b"base readme content\n");
    let b_tool = put_blob(&mut repo, b"#!/bin/sh\necho base\n");
    let b_cold = put_blob(&mut repo, b"untouched cold blob\n");
    let b_guide = put_blob(&mut repo, b"nested guide text\n");
    let b_old = put_blob(&mut repo, b"obsolete content\n");
    let b_link = put_blob(&mut repo, b"../README.md");

    let bin_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::Executable,
            name: "tool.sh".into(),
            oid: b_tool,
        }],
    );
    let cold_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "never_touched.txt".into(),
            oid: b_cold,
        }],
    );
    let docs_tree = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "guide.txt".into(),
                oid: b_guide,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "old.txt".into(),
                oid: b_old,
            },
        ],
    );
    let links_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::Symlink,
            name: "readme_link".into(),
            oid: b_link,
        }],
    );
    let root_tree = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "README.md".into(),
                oid: b_readme,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "bin".into(),
                oid: bin_tree,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "cold".into(),
                oid: cold_tree,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "docs".into(),
                oid: docs_tree,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "links".into(),
                oid: links_tree,
            },
        ],
    );

    let (c0, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: root_tree,
                parents: vec![],
                author: test_sig(),
                committer: test_sig(),
                message: "seed g59 base repository\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .expect("create seed commit");
    repo.refs_mut()
        .update("refs/heads/main", &c0, None)
        .expect("update main ref");
    (repo, kstore, c0)
}

fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64_le(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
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
    let mut out = Vec::with_capacity(hdr.len as usize);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(body);
    out
}

fn decode_ok(resp: &[u8], expected_unique: u64) -> &[u8] {
    let hdr = FuseOutHeader::decode(resp).expect("decode fuse_out_header");
    assert_eq!(hdr.len as usize, resp.len(), "response length mismatch");
    assert_eq!(hdr.unique, expected_unique, "response unique mismatch");
    assert_eq!(
        hdr.error, 0,
        "expected FUSE ok response for unique={expected_unique}, got errno {}",
        hdr.error
    );
    &resp[FuseOutHeader::SIZE..]
}

fn decode_err(resp: &[u8], expected_unique: u64) -> i32 {
    let hdr = FuseOutHeader::decode(resp).expect("decode fuse_out_header");
    assert_eq!(hdr.len as usize, resp.len(), "error length mismatch");
    assert_eq!(hdr.unique, expected_unique, "error unique mismatch");
    hdr.error
}

fn parse_entry_out(payload: &[u8]) -> (u64, u64, u32) {
    assert_eq!(payload.len(), 128, "fuse_entry_out must be 128 bytes");
    let nodeid = read_u64_le(payload, 0);
    // True Linux UAPI `struct fuse_attr` (88 bytes) starts at payload offset 40:
    // 0..8 ino, 8..16 size, 16..24 blocks, 60..64 mode, 64..68 nlink, 68..72 uid,
    // 72..76 gid, 76..80 rdev, 80..84 blksize, 84..88 flags.
    let attr_ino = read_u64_le(payload, 40);
    assert_eq!(attr_ino, nodeid, "entry_out nodeid must match attr.ino");
    let size = read_u64_le(payload, 48);
    let mode = read_u32_le(payload, 100);
    let nlink = read_u32_le(payload, 104);
    let expected_nlink = if (mode & 0o170_000) == 0o040_000 {
        2
    } else {
        1
    };
    assert!(nlink >= 1, "entry_out attr.nlink must be >= 1, got {nlink}");
    assert_eq!(
        nlink, expected_nlink,
        "entry_out attr.nlink mismatch for mode {mode:#o}"
    );
    let uid = read_u32_le(payload, 108);
    assert_eq!(uid, 0, "entry_out attr.uid must be 0");
    let blksize = read_u32_le(payload, 120);
    assert_eq!(blksize, 4096, "entry_out attr.blksize must be 4096");
    (nodeid, size, mode)
}

fn parse_attr_out(payload: &[u8]) -> (u64, u64, u32) {
    assert_eq!(payload.len(), 104, "fuse_attr_out must be 104 bytes");
    // True Linux UAPI `struct fuse_attr` (88 bytes) starts at payload offset 16:
    // 0..8 ino, 8..16 size, 16..24 blocks, 60..64 mode, 64..68 nlink, 68..72 uid,
    // 72..76 gid, 76..80 rdev, 80..84 blksize, 84..88 flags.
    let ino = read_u64_le(payload, 16);
    let size = read_u64_le(payload, 24);
    let mode = read_u32_le(payload, 76);
    let nlink = read_u32_le(payload, 80);
    assert!(nlink >= 1, "attr_out attr.nlink must be >= 1, got {nlink}");
    let uid = read_u32_le(payload, 84);
    assert_eq!(uid, 0, "attr_out attr.uid must be 0");
    let blksize = read_u32_le(payload, 96);
    assert_eq!(blksize, 4096, "attr_out attr.blksize must be 4096");
    (ino, size, mode)
}

fn parse_dirents(payload: &[u8]) -> Vec<(u64, u64, u32, String)> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off < payload.len() {
        assert!(off + 24 <= payload.len(), "truncated fuse_dirent header");
        let ino = read_u64_le(payload, off);
        let next_off = read_u64_le(payload, off + 8);
        let namelen = read_u32_le(payload, off + 16) as usize;
        let dtype = read_u32_le(payload, off + 20);
        assert!(
            off + 24 + namelen <= payload.len(),
            "truncated fuse_dirent name"
        );
        let name = std::str::from_utf8(&payload[off + 24..off + 24 + namelen])
            .expect("utf-8 dirent name")
            .to_string();
        let rec_len = (24 + namelen + 7) & !7;
        assert!(
            off + rec_len <= payload.len(),
            "unaligned fuse_dirent padding"
        );
        out.push((ino, next_off, dtype, name));
        off += rec_len;
    }
    out
}

fn init_body() -> Vec<u8> {
    let mut buf = vec![0u8; 16];
    buf[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
    buf[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
    buf[8..12].copy_from_slice(&131_072u32.to_le_bytes());
    buf
}

fn cstr_body(name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 1);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out
}

fn mkdir_body(mode: u32, name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + name.len() + 1);
    out.extend_from_slice(&mode.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out
}

fn create_body(mode: u32, name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + name.len() + 1);
    out.extend_from_slice(&0u32.to_le_bytes()); // flags
    out.extend_from_slice(&mode.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // umask
    out.extend_from_slice(&0u32.to_le_bytes()); // open_flags
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out
}

fn open_body() -> Vec<u8> {
    vec![0u8; 8]
}

fn read_or_readdir_body(fh: u64, offset: u64, size: u32) -> Vec<u8> {
    let mut out = vec![0u8; 40];
    out[0..8].copy_from_slice(&fh.to_le_bytes());
    out[8..16].copy_from_slice(&offset.to_le_bytes());
    out[16..20].copy_from_slice(&size.to_le_bytes());
    out
}

fn write_body(fh: u64, offset: u64, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 40 + data.len()];
    out[0..8].copy_from_slice(&fh.to_le_bytes());
    out[8..16].copy_from_slice(&offset.to_le_bytes());
    out[16..20].copy_from_slice(&(data.len() as u32).to_le_bytes());
    out[40..].copy_from_slice(data);
    out
}

fn flush_or_release_body(fh: u64) -> Vec<u8> {
    let mut out = vec![0u8; 24];
    out[0..8].copy_from_slice(&fh.to_le_bytes());
    out
}

fn setattr_body(valid: u32, size: u64, mode: u32) -> Vec<u8> {
    let mut out = vec![0u8; 88];
    out[0..4].copy_from_slice(&valid.to_le_bytes());
    out[16..24].copy_from_slice(&size.to_le_bytes());
    out[68..72].copy_from_slice(&mode.to_le_bytes());
    out
}

fn symlink_body(name: &str, target: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + target.len() + 2);
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(target.as_bytes());
    out.push(0);
    out
}

fn rename_body(newdir: u64, oldname: &str, newname: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + oldname.len() + newname.len() + 2);
    out.extend_from_slice(&newdir.to_le_bytes());
    out.extend_from_slice(oldname.as_bytes());
    out.push(0);
    out.extend_from_slice(newname.as_bytes());
    out.push(0);
    out
}

fn forget_body(nlookup: u64) -> [u8; 8] {
    nlookup.to_le_bytes()
}

fn raw_inotify_frame(wd: i32, mask: u32, cookie: u32, name: &[u8]) -> Vec<u8> {
    let padded_len = if name.is_empty() {
        0usize
    } else {
        (name.len() + 1 + 3) & !3
    };
    let mut out = Vec::with_capacity(16 + padded_len);
    out.extend_from_slice(&wd.to_ne_bytes());
    out.extend_from_slice(&mask.to_ne_bytes());
    out.extend_from_slice(&cookie.to_ne_bytes());
    out.extend_from_slice(&(padded_len as u32).to_ne_bytes());
    if padded_len > 0 {
        out.extend_from_slice(name);
        out.resize(16 + padded_len, 0);
    }
    out
}

type EntrySummaryMap = BTreeMap<String, (DirstateEntryKind, bool, u64, String)>;

fn summarize_dirstate(ds: &DirstateV2) -> EntrySummaryMap {
    ds.flattened_entries()
        .into_iter()
        .map(|(path, rec)| (path, (rec.kind, rec.executable, rec.size, rec.sha256)))
        .collect()
}

fn assert_dirstate_matches_full(ds: &DirstateV2, work_tree: &Path) {
    let (full, _) = DirstateV2::build_full(work_tree).expect("build full reference dirstate");
    assert_eq!(
        summarize_dirstate(ds),
        summarize_dirstate(&full),
        "incremental dirstate entries diverged from full scan"
    );
    assert_eq!(
        ds.root.merkle_hash, full.root.merkle_hash,
        "incremental root Merkle hash diverged from full scan"
    );
}

fn apply_drain_to_dirstate(ds: &mut DirstateV2, work_tree: &Path, drain: &WatcherDrainResult) {
    let hints = if drain.overflow_full_rescan {
        None
    } else {
        Some(drain.dirty_dirs.as_slice())
    };
    ds.scan_incremental(work_tree, hints)
        .expect("dirstate incremental scan");
}

#[test]
fn g59_fuse_v7_all_19_opcodes_posix_lifecycle_and_errnos() {
    let dir = TempDir::new().expect("create tempdir");
    let (mut repo, kstore, c0) = init_base_repo(dir.path());
    let mut vfs = VirtualTreeFs::open(&repo, "g59-posix-lifecycle", c0).expect("open vfs");

    assert_eq!(vfs.lazy_fetches, 0);
    assert_eq!(vfs.open_handle_count(), 0);
    assert_eq!(vfs.path_for_inode(ROOT_INODE), Some(""));
    for errno in [FUSE_EIO, FUSE_EACCES] {
        assert!(errno < 0, "FUSE errno constant must be negative");
    }

    let mut next_unique = 1u64;
    let mut alloc_unique = || {
        let u = next_unique;
        next_unique += 1;
        u
    };

    // 1. FUSE_INIT (opcode 1/19): verify 7.31 handshake.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, u, 0, &init_body()))
        .expect("dispatch FUSE_INIT");
    let payload = decode_ok(&resp, u);
    assert!(payload.len() >= 24);
    assert_eq!(read_u32_le(payload, 0), FUSE_KERNEL_VERSION);
    assert_eq!(read_u32_le(payload, 4), FUSE_KERNEL_MINOR_VERSION);

    // 2. FUSE_STATFS (opcode 2/19): verify non-zero blocks, bsize, namelen, and frsize.
    let stat: VfsStatFs = vfs.statfs();
    assert!(stat.blocks > 0 && stat.bsize > 0 && stat.namelen > 0 && stat.frsize > 0);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_STATFS, u, ROOT_INODE, &[]),
    )
    .expect("dispatch FUSE_STATFS");
    let payload = decode_ok(&resp, u);
    assert_eq!(payload.len(), 80, "fuse_statfs_out must be 80 bytes");
    assert_eq!(read_u64_le(payload, 0), stat.blocks);
    assert_eq!(read_u32_le(payload, 40), stat.bsize);
    assert_eq!(read_u32_le(payload, 44), stat.namelen);
    assert_eq!(read_u32_le(payload, 48), stat.frsize);

    // 3. FUSE_READDIR (opcode 3/19): full AND paginated traversal.
    let direct_entries: Vec<VfsEntry> = vfs.readdir(&repo, ROOT_INODE).expect("direct readdir");
    assert!(
        direct_entries
            .iter()
            .any(|e| e.name == "README.md" && e.kind == VfsNodeKind::RegularFile)
    );
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_READDIR,
            u,
            ROOT_INODE,
            &read_or_readdir_body(0, 0, 65_536),
        ),
    )
    .expect("dispatch full FUSE_READDIR");
    let full_dirents = parse_dirents(decode_ok(&resp, u));
    let full_names: BTreeSet<String> = full_dirents.iter().map(|d| d.3.clone()).collect();
    for expected in ["README.md", "bin", "cold", "docs", "links"] {
        assert!(
            full_names.contains(expected),
            "root readdir missing `{expected}`: {full_names:?}"
        );
    }

    // Paginated FUSE_READDIR with size=48 forces multiple pages (one entry per page).
    let mut paged = Vec::new();
    let mut cursor_off = 0u64;
    let mut pages = 0usize;
    for _ in 0..64 {
        let u = alloc_unique();
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(
                FUSE_READDIR,
                u,
                ROOT_INODE,
                &read_or_readdir_body(0, cursor_off, 48),
            ),
        )
        .expect("dispatch paginated FUSE_READDIR");
        let chunk = parse_dirents(decode_ok(&resp, u));
        if chunk.is_empty() {
            break;
        }
        pages += 1;
        cursor_off = chunk.last().expect("non-empty chunk").1;
        paged.extend(chunk);
    }
    assert!(pages >= 2, "expected paginated readdir across >= 2 pages");
    let full_summary: Vec<(u64, u32, String)> = full_dirents
        .iter()
        .map(|(ino, _, dtype, name)| (*ino, *dtype, name.clone()))
        .collect();
    let paged_summary: Vec<(u64, u32, String)> = paged
        .iter()
        .map(|(ino, _, dtype, name)| (*ino, *dtype, name.clone()))
        .collect();
    assert_eq!(
        paged_summary, full_summary,
        "paginated readdir must match full readdir"
    );

    // 4-5. FUSE_LOOKUP (opcode 4/19) & FUSE_GETATTR (opcode 5/19) on base entries.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("README.md")),
    )
    .expect("lookup README.md");
    let (readme_ino, readme_size, readme_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(readme_size, 20);
    assert_eq!(readme_mode, 0o100_644);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_GETATTR, u, readme_ino, &[]),
    )
    .expect("getattr README.md");
    let (ga_ino, ga_size, ga_mode) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!((ga_ino, ga_size, ga_mode), (readme_ino, 20, 0o100_644));

    // Directory/file errno boundaries: READDIR on file -> ENOTDIR; OPEN/READ/WRITE on dir -> EISDIR.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_READDIR,
            u,
            readme_ino,
            &read_or_readdir_body(0, 0, 4096),
        ),
    )
    .expect("readdir on file");
    assert_eq!(decode_err(&resp, u), FUSE_ENOTDIR);

    for (op, body) in [
        (FUSE_OPEN, open_body()),
        (FUSE_READ, read_or_readdir_body(0, 0, 64)),
        (FUSE_WRITE, write_body(0, 0, b"nope")),
    ] {
        let u = alloc_unique();
        let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(op, u, ROOT_INODE, &body))
            .expect("file op on dir");
        assert_eq!(
            decode_err(&resp, u),
            FUSE_EISDIR,
            "opcode {op} on directory must return EISDIR"
        );
    }

    // Missing lookup returns ENOENT.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("does_not_exist")),
    )
    .expect("lookup missing");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // Verify base executable and base symlink via LOOKUP + READLINK.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("bin")),
    )
    .expect("lookup bin");
    let (bin_ino, _, _) = parse_entry_out(decode_ok(&resp, u));
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, bin_ino, &cstr_body("tool.sh")),
    )
    .expect("lookup bin/tool.sh");
    let (_, _, tool_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(tool_mode, 0o100_755);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("links")),
    )
    .expect("lookup links");
    let (links_ino, _, _) = parse_entry_out(decode_ok(&resp, u));
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, links_ino, &cstr_body("readme_link")),
    )
    .expect("lookup links/readme_link");
    let (base_link_ino, _, base_link_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(base_link_mode & 0o170_000, 0o120_000);

    // 6. FUSE_READLINK (opcode 6/19) on existing symlink & regular file rejection.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READLINK, u, base_link_ino, &[]),
    )
    .expect("readlink base symlink");
    assert_eq!(decode_ok(&resp, u), b"../README.md");

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READLINK, u, readme_ino, &[]),
    )
    .expect("readlink regular file");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    // Confirm cold/never_touched.txt has never been lazily fetched.
    assert_eq!(vfs.lazy_fetches, 3);

    // 7-9. FUSE_OPEN (opcode 7/19) + FUSE_READ (opcode 8/19) + FUSE_RELEASE (opcode 9/19) on base file.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_OPEN, u, readme_ino, &open_body()),
    )
    .expect("open README.md");
    let open_payload = decode_ok(&resp, u);
    assert_eq!(open_payload.len(), 16);
    let readme_fh = read_u64_le(open_payload, 0);
    assert_eq!(vfs.open_handle_count(), 1);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_READ,
            u,
            readme_ino,
            &read_or_readdir_body(readme_fh, 0, 64),
        ),
    )
    .expect("read README.md");
    assert_eq!(decode_ok(&resp, u), b"base readme content\n");

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_READ,
            u,
            readme_ino,
            &read_or_readdir_body(readme_fh, 5, 6),
        ),
    )
    .expect("slice read README.md");
    assert_eq!(decode_ok(&resp, u), b"readme");

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RELEASE,
            u,
            readme_ino,
            &flush_or_release_body(readme_fh),
        ),
    )
    .expect("release README.md");
    assert!(decode_ok(&resp, u).is_empty());
    assert_eq!(vfs.open_handle_count(), 0);

    // 10. FUSE_MKDIR (opcode 10/19): create `work` & nested `work/sub`, verify visibility & EEXIST.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_MKDIR, u, ROOT_INODE, &mkdir_body(0o755, "work")),
    )
    .expect("mkdir work");
    let (work_ino, _, work_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(work_mode & 0o170_000, 0o040_000);

    // Duplicate MKDIR returns EEXIST.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_MKDIR, u, ROOT_INODE, &mkdir_body(0o755, "work")),
    )
    .expect("duplicate mkdir work");
    assert_eq!(decode_err(&resp, u), FUSE_EEXIST);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_MKDIR, u, work_ino, &mkdir_body(0o755, "sub")),
    )
    .expect("mkdir work/sub");
    let (sub_ino, _, sub_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(sub_mode & 0o170_000, 0o040_000);

    // Verify empty dirs appear in READDIR, LOOKUP, and GETATTR.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READDIR, u, work_ino, &read_or_readdir_body(0, 0, 4096)),
    )
    .expect("readdir work");
    let work_entries = parse_dirents(decode_ok(&resp, u));
    assert!(
        work_entries.iter().any(|e| e.3 == "sub" && e.2 == 4),
        "work/sub missing from readdir(work): {work_entries:?}"
    );
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, work_ino, &cstr_body("sub")),
    )
    .expect("lookup work/sub");
    let (looked_sub_ino, _, _) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(looked_sub_ino, sub_ino);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, u, sub_ino, &[]))
        .expect("getattr work/sub");
    let (_, _, ga_sub_mode) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(ga_sub_mode & 0o170_000, 0o040_000);

    // 11. FUSE_CREATE (opcode 11/19): create executable `work/sub/run.sh`, verify fh & EEXIST.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_CREATE, u, sub_ino, &create_body(0o100_755, "run.sh")),
    )
    .expect("create work/sub/run.sh");
    let create_payload = decode_ok(&resp, u);
    assert_eq!(create_payload.len(), 144);
    let (run_ino, run_size, run_mode) = parse_entry_out(&create_payload[0..128]);
    let run_fh = read_u64_le(create_payload, 128);
    assert_eq!(run_size, 0);
    assert_eq!(run_mode, 0o100_755);
    assert_eq!(vfs.open_handle_count(), 1);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_CREATE, u, sub_ino, &create_body(0o100_644, "run.sh")),
    )
    .expect("duplicate create run.sh");
    assert_eq!(decode_err(&resp, u), FUSE_EEXIST);
    assert_eq!(vfs.open_handle_count(), 1);

    // 12-13. FUSE_WRITE (opcode 12/19) + FUSE_FLUSH (opcode 13/19) + FUSE_READ (preserving +x mode).
    let script_v1 = b"#!/bin/sh\necho kinetic\n";
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_WRITE, u, run_ino, &write_body(run_fh, 0, script_v1)),
    )
    .expect("write run.sh");
    let write_payload = decode_ok(&resp, u);
    assert_eq!(write_payload.len(), 8);
    assert_eq!(read_u32_le(write_payload, 0) as usize, script_v1.len());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FLUSH, u, run_ino, &flush_or_release_body(run_fh)),
    )
    .expect("flush run.sh");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, u, run_ino, &[]))
        .expect("getattr after write");
    let (_, sz_after_write, mode_after_write) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(sz_after_write, script_v1.len() as u64);
    assert_eq!(
        mode_after_write, 0o100_755,
        "FUSE_WRITE must preserve executable mode 0o100755"
    );

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, u, run_ino, &read_or_readdir_body(run_fh, 0, 128)),
    )
    .expect("read run.sh");
    assert_eq!(decode_ok(&resp, u), script_v1);

    // 14. FUSE_SETATTR (opcode 14/19): truncate, zero-extend, chmod -x / +x.
    // Truncate 23 -> 10 bytes ("#!/bin/sh\n").
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_SETATTR, u, run_ino, &setattr_body(FATTR_SIZE, 10, 0)),
    )
    .expect("setattr truncate");
    let (_, trunc_sz, trunc_mode) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(trunc_sz, 10);
    assert_eq!(trunc_mode, 0o100_755);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, u, run_ino, &read_or_readdir_body(run_fh, 0, 64)),
    )
    .expect("read truncated");
    assert_eq!(decode_ok(&resp, u), b"#!/bin/sh\n");

    // Zero-extend 10 -> 14 bytes.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_SETATTR, u, run_ino, &setattr_body(FATTR_SIZE, 14, 0)),
    )
    .expect("setattr zero-extend");
    let (_, ext_sz, _) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(ext_sz, 14);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, u, run_ino, &read_or_readdir_body(run_fh, 0, 64)),
    )
    .expect("read zero-extended");
    assert_eq!(decode_ok(&resp, u), b"#!/bin/sh\n\0\0\0\0");

    // Chmod -x (0o100644) -> verify via GETATTR -> chmod +x (0o100755) -> verify via GETATTR.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_SETATTR,
            u,
            run_ino,
            &setattr_body(FATTR_MODE, 0, 0o100_644),
        ),
    )
    .expect("setattr chmod -x");
    let (_, _, m_nonexec) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(m_nonexec, 0o100_644);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, u, run_ino, &[]))
        .expect("getattr after chmod -x");
    assert_eq!(parse_attr_out(decode_ok(&resp, u)).2, 0o100_644);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_SETATTR,
            u,
            run_ino,
            &setattr_body(FATTR_MODE, 0, 0o100_755),
        ),
    )
    .expect("setattr chmod +x");
    let (_, _, m_exec) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(m_exec, 0o100_755);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, u, run_ino, &[]))
        .expect("getattr after chmod +x");
    assert_eq!(parse_attr_out(decode_ok(&resp, u)).2, 0o100_755);

    // Replace with final clean script content and release handle.
    let final_script = b"#!/bin/sh\necho g59\n";
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_SETATTR, u, run_ino, &setattr_body(FATTR_SIZE, 0, 0)),
    )
    .expect("truncate to 0");
    assert_eq!(parse_attr_out(decode_ok(&resp, u)).1, 0);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_WRITE, u, run_ino, &write_body(run_fh, 0, final_script)),
    )
    .expect("write final script");
    assert_eq!(
        read_u32_le(decode_ok(&resp, u), 0) as usize,
        final_script.len()
    );

    // P0-2 OOM-cap and malformed FUSE_WRITE length regression checks (must return EINVAL, never OOM/panic).
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_SETATTR,
            u,
            run_ino,
            &setattr_body(FATTR_SIZE, u64::MAX, 0),
        ),
    )
    .expect("setattr size = u64::MAX must fail closed without OOM");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_WRITE,
            u,
            run_ino,
            &write_body(run_fh, u64::MAX - 8, b"oom!"),
        ),
    )
    .expect("write at offset = u64::MAX - 8 must fail closed without OOM");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    let mut oversized_write = write_body(run_fh, 0, b"abcd");
    oversized_write[16..20].copy_from_slice(&1024u32.to_le_bytes());
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_WRITE, u, run_ino, &oversized_write),
    )
    .expect("write with claimed size > payload must fail closed");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    // Rejected OOM/malformed requests must leave `run.sh` untouched.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, u, run_ino, &read_or_readdir_body(run_fh, 0, 128)),
    )
    .expect("read run.sh after rejected OOM/malformed requests");
    assert_eq!(decode_ok(&resp, u), final_script);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RELEASE, u, run_ino, &flush_or_release_body(run_fh)),
    )
    .expect("release run.sh");
    assert!(decode_ok(&resp, u).is_empty());
    assert_eq!(vfs.open_handle_count(), 0);

    // 15. FUSE_SYMLINK (opcode 15/19): create `work/link -> sub/run.sh` + verify READLINK + EEXIST.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_SYMLINK,
            u,
            work_ino,
            &symlink_body("link", "sub/run.sh"),
        ),
    )
    .expect("symlink work/link");
    let (link_ino, _, link_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(link_mode & 0o170_000, 0o120_000);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_SYMLINK, u, work_ino, &symlink_body("link", "other")),
    )
    .expect("duplicate symlink");
    assert_eq!(decode_err(&resp, u), FUSE_EEXIST);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READLINK, u, link_ino, &[]),
    )
    .expect("readlink work/link");
    assert_eq!(decode_ok(&resp, u), b"sub/run.sh");

    // 16. FUSE_RENAME (opcode 16/19): cross-dir, atomic overwrite, subtree rename, and error guards.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("docs")),
    )
    .expect("lookup docs");
    let (docs_ino, _, _) = parse_entry_out(decode_ok(&resp, u));

    // Create `docs/draft.txt`, write payload, close handle, then rename across dirs -> `work/draft_moved.txt`.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_CREATE,
            u,
            docs_ino,
            &create_body(0o100_644, "draft.txt"),
        ),
    )
    .expect("create docs/draft.txt");
    let cpayload = decode_ok(&resp, u);
    let (draft_ino, _, _) = parse_entry_out(&cpayload[0..128]);
    let draft_fh = read_u64_le(cpayload, 128);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_WRITE,
            u,
            draft_ino,
            &write_body(draft_fh, 0, b"cross-dir payload\n"),
        ),
    )
    .expect("write draft.txt");
    decode_ok(&resp, u);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RELEASE, u, draft_ino, &flush_or_release_body(draft_fh)),
    )
    .expect("release draft.txt");
    decode_ok(&resp, u);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            docs_ino,
            &rename_body(work_ino, "draft.txt", "draft_moved.txt"),
        ),
    )
    .expect("rename docs/draft.txt -> work/draft_moved.txt");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, docs_ino, &cstr_body("draft.txt")),
    )
    .expect("lookup old draft.txt");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // Atomic overwrite of existing file: `work/overwrite_src.txt` -> `work/overwrite_dst.txt`.
    for (fname, content) in [
        ("overwrite_src.txt", b"new atomic payload\n".as_slice()),
        ("overwrite_dst.txt", b"stale payload\n".as_slice()),
    ] {
        let u = alloc_unique();
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_CREATE, u, work_ino, &create_body(0o100_644, fname)),
        )
        .expect("create overwrite fixture");
        let cp = decode_ok(&resp, u);
        let (fino, _, _) = parse_entry_out(&cp[0..128]);
        let ffh = read_u64_le(cp, 128);
        let u = alloc_unique();
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_WRITE, u, fino, &write_body(ffh, 0, content)),
        )
        .expect("write overwrite fixture");
        decode_ok(&resp, u);
        let u = alloc_unique();
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_RELEASE, u, fino, &flush_or_release_body(ffh)),
        )
        .expect("release overwrite fixture");
        decode_ok(&resp, u);
    }

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            work_ino,
            &rename_body(work_ino, "overwrite_src.txt", "overwrite_dst.txt"),
        ),
    )
    .expect("atomic overwrite rename");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, work_ino, &cstr_body("overwrite_src.txt")),
    )
    .expect("lookup removed overwrite_src");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // Rename entire directory subtree `work` -> `moved`.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            ROOT_INODE,
            &rename_body(ROOT_INODE, "work", "moved"),
        ),
    )
    .expect("rename directory subtree work -> moved");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("work")),
    )
    .expect("lookup old work dir");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("moved")),
    )
    .expect("lookup moved dir");
    let (moved_ino, _, _) = parse_entry_out(decode_ok(&resp, u));

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, moved_ino, &cstr_body("sub")),
    )
    .expect("lookup moved/sub");
    let (moved_sub_ino, _, _) = parse_entry_out(decode_ok(&resp, u));

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, moved_sub_ino, &cstr_body("run.sh")),
    )
    .expect("lookup moved/sub/run.sh");
    let (moved_run_ino, moved_run_sz, moved_run_mode) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(moved_run_sz, final_script.len() as u64);
    assert_eq!(moved_run_mode, 0o100_755);
    assert_eq!(
        vfs.read(&repo, moved_run_ino, 0, 128)
            .expect("read moved run.sh"),
        final_script
    );

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, moved_ino, &cstr_body("link")),
    )
    .expect("lookup moved/link");
    let (moved_link_ino, _, _) = parse_entry_out(decode_ok(&resp, u));
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READLINK, u, moved_link_ino, &[]),
    )
    .expect("readlink moved/link");
    assert_eq!(decode_ok(&resp, u), b"sub/run.sh");

    // Rename error guards:
    // (a) Reject rename dir into own descendant -> EINVAL.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            ROOT_INODE,
            &rename_body(moved_sub_ino, "moved", "cycle"),
        ),
    )
    .expect("rename dir into own descendant");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    // (b) Reject file-over-dir -> EISDIR.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            ROOT_INODE,
            &rename_body(ROOT_INODE, "README.md", "moved"),
        ),
    )
    .expect("rename file over dir");
    assert_eq!(decode_err(&resp, u), FUSE_EISDIR);

    // (c) Reject dir-over-file -> ENOTDIR.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            ROOT_INODE,
            &rename_body(ROOT_INODE, "moved", "README.md"),
        ),
    )
    .expect("rename dir over file");
    assert_eq!(decode_err(&resp, u), FUSE_ENOTDIR);

    // (d) Reject dir-over-nonempty-dir -> ENOTEMPTY.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_MKDIR, u, ROOT_INODE, &mkdir_body(0o755, "empty_src")),
    )
    .expect("mkdir empty_src");
    decode_ok(&resp, u);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_RENAME,
            u,
            ROOT_INODE,
            &rename_body(ROOT_INODE, "empty_src", "moved"),
        ),
    )
    .expect("rename dir over nonempty dir");
    assert_eq!(decode_err(&resp, u), FUSE_ENOTEMPTY);

    // 17. FUSE_UNLINK (opcode 17/19): file, symlink, directory rejection (EISDIR), missing (ENOENT).
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_UNLINK, u, docs_ino, &cstr_body("old.txt")),
    )
    .expect("unlink docs/old.txt");
    assert!(decode_ok(&resp, u).is_empty());
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, docs_ino, &cstr_body("old.txt")),
    )
    .expect("lookup unlinked docs/old.txt");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // Create & unlink temporary symlink `moved/temp_link`.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_SYMLINK,
            u,
            moved_ino,
            &symlink_body("temp_link", "../README.md"),
        ),
    )
    .expect("create moved/temp_link");
    decode_ok(&resp, u);
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_UNLINK, u, moved_ino, &cstr_body("temp_link")),
    )
    .expect("unlink moved/temp_link");
    assert!(decode_ok(&resp, u).is_empty());
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, moved_ino, &cstr_body("temp_link")),
    )
    .expect("lookup unlinked temp_link");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // Reject UNLINK on directory (EISDIR) and missing file (ENOENT).
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_UNLINK, u, ROOT_INODE, &cstr_body("moved")),
    )
    .expect("unlink directory");
    assert_eq!(decode_err(&resp, u), FUSE_EISDIR);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_UNLINK, u, ROOT_INODE, &cstr_body("ghost.txt")),
    )
    .expect("unlink missing");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // P1-1 POSIX open-unlinked-file lifecycle: an open file unlinked from its directory
    // vanishes from FUSE_LOOKUP (ENOENT) yet remains readable & stat-able by its open inode/fh
    // until FUSE_RELEASE + FUSE_FORGET reclaim it.
    let ephemeral_bytes = b"still alive\n";
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_CREATE,
            u,
            ROOT_INODE,
            &create_body(0o100_644, "ephemeral.txt"),
        ),
    )
    .expect("create ephemeral.txt");
    let eph_create = decode_ok(&resp, u);
    assert_eq!(eph_create.len(), 144);
    let (eph_ino, eph_init_sz, eph_mode) = parse_entry_out(&eph_create[0..128]);
    let eph_fh = read_u64_le(eph_create, 128);
    assert_eq!(eph_init_sz, 0);
    assert_eq!(eph_mode, 0o100_644);
    assert_eq!(vfs.open_handle_count(), 1);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(
            FUSE_WRITE,
            u,
            eph_ino,
            &write_body(eph_fh, 0, ephemeral_bytes),
        ),
    )
    .expect("write ephemeral.txt");
    assert_eq!(
        read_u32_le(decode_ok(&resp, u), 0) as usize,
        ephemeral_bytes.len()
    );

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_UNLINK, u, ROOT_INODE, &cstr_body("ephemeral.txt")),
    )
    .expect("unlink open ephemeral.txt");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("ephemeral.txt")),
    )
    .expect("lookup unlinked ephemeral.txt");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_READ, u, eph_ino, &read_or_readdir_body(eph_fh, 0, 64)),
    )
    .expect("read still-open unlinked ephemeral.txt");
    assert_eq!(decode_ok(&resp, u), ephemeral_bytes);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_GETATTR, u, eph_ino, &[]))
        .expect("getattr still-open unlinked ephemeral.txt");
    let (eph_ga_ino, eph_ga_sz, eph_ga_mode) = parse_attr_out(decode_ok(&resp, u));
    assert_eq!(eph_ga_ino, eph_ino);
    assert_eq!(eph_ga_sz, 12);
    assert_eq!(eph_ga_mode, 0o100_644);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RELEASE, u, eph_ino, &flush_or_release_body(eph_fh)),
    )
    .expect("release unlinked ephemeral.txt");
    assert!(decode_ok(&resp, u).is_empty());

    let u = alloc_unique();
    let eph_forget = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FORGET, u, eph_ino, &forget_body(1)),
    )
    .expect("forget unlinked ephemeral.txt");
    assert!(
        eph_forget.is_empty(),
        "FUSE_FORGET must emit 0-byte empty response"
    );
    assert_eq!(vfs.open_handle_count(), 0);
    assert!(
        vfs.path_for_inode(eph_ino).is_none(),
        "unlinked and forgotten inode must be reclaimed"
    );

    // 18. FUSE_RMDIR (opcode 18/19): non-empty (ENOTEMPTY), regular file (ENOTDIR), empty dir ok.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RMDIR, u, ROOT_INODE, &cstr_body("moved")),
    )
    .expect("rmdir non-empty dir");
    assert_eq!(decode_err(&resp, u), FUSE_ENOTEMPTY);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RMDIR, u, ROOT_INODE, &cstr_body("README.md")),
    )
    .expect("rmdir regular file");
    assert_eq!(decode_err(&resp, u), FUSE_ENOTDIR);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RMDIR, u, ROOT_INODE, &cstr_body("empty_src")),
    )
    .expect("rmdir empty_src");
    assert!(decode_ok(&resp, u).is_empty());
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, ROOT_INODE, &cstr_body("empty_src")),
    )
    .expect("lookup removed empty_src");
    assert_eq!(decode_err(&resp, u), FUSE_ENOENT);

    // 19. FUSE_FORGET (opcode 19/19): 0-byte wire response, exact lookup refcount decrement, ROOT pinned.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, docs_ino, &cstr_body("guide.txt")),
    )
    .expect("lookup guide.txt #1");
    let (guide_ino, _, _) = parse_entry_out(decode_ok(&resp, u));
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_LOOKUP, u, docs_ino, &cstr_body("guide.txt")),
    )
    .expect("lookup guide.txt #2");
    let (guide_ino_2, _, _) = parse_entry_out(decode_ok(&resp, u));
    assert_eq!(guide_ino, guide_ino_2);

    let before_count = vfs.inode_lookup_count(guide_ino);
    assert!(
        before_count >= 2,
        "expected lookup count >= 2 after two lookups, got {before_count}"
    );

    let u = alloc_unique();
    let forget_resp_1 = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FORGET, u, guide_ino, &forget_body(1)),
    )
    .expect("forget guide.txt nlookup=1");
    assert!(
        forget_resp_1.is_empty(),
        "FUSE_FORGET must emit 0-byte empty response"
    );
    assert_eq!(vfs.inode_lookup_count(guide_ino), before_count - 1);

    let u = alloc_unique();
    let forget_resp_2 = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FORGET, u, guide_ino, &forget_body(before_count - 1)),
    )
    .expect("forget guide.txt remaining lookups");
    assert!(forget_resp_2.is_empty());
    assert_eq!(vfs.inode_lookup_count(guide_ino), 0);

    // ROOT_INODE stays pinned at lookup count 1 even after aggressive FUSE_FORGET.
    assert_eq!(vfs.inode_lookup_count(ROOT_INODE), 1);
    let u = alloc_unique();
    let root_forget = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FORGET, u, ROOT_INODE, &forget_body(100)),
    )
    .expect("forget ROOT_INODE");
    assert!(root_forget.is_empty());
    assert_eq!(vfs.path_for_inode(ROOT_INODE), Some(""));
    assert_eq!(vfs.inode_lookup_count(ROOT_INODE), 1);
    let root_attr: VfsNodeAttr = vfs
        .getattr(&repo, ROOT_INODE)
        .expect("ROOT_INODE remains accessible");
    assert_eq!(root_attr.kind, VfsNodeKind::Directory);

    // Directory FATTR_SIZE rejection -> EISDIR; unknown file handle -> EINVAL.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_SETATTR, u, ROOT_INODE, &setattr_body(FATTR_SIZE, 0, 0)),
    )
    .expect("setattr size on directory");
    assert_eq!(decode_err(&resp, u), FUSE_EISDIR);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_FLUSH, u, readme_ino, &flush_or_release_body(999_999)),
    )
    .expect("flush invalid handle");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    let u = alloc_unique();
    let resp = dispatch_fuse_frame(
        &mut vfs,
        &repo,
        &make_frame(FUSE_RELEASE, u, readme_ino, &flush_or_release_body(999_999)),
    )
    .expect("release invalid handle");
    assert_eq!(decode_err(&resp, u), FUSE_EINVAL);

    // Unknown opcode -> ENOSYS.
    let u = alloc_unique();
    let resp = dispatch_fuse_frame(&mut vfs, &repo, &make_frame(999, u, ROOT_INODE, &[]))
        .expect("unknown opcode");
    assert_eq!(decode_err(&resp, u), FUSE_ENOSYS);

    assert_eq!(vfs.open_handle_count(), 0);

    // Commit VFS overlay directly into `arks-store` + `KineticStore` and verify exact Git tree.
    let (c1, env) = vfs
        .commit(
            &mut repo,
            &kstore,
            test_sig(),
            "g59-vfs-agent",
            "g59 full posix lifecycle commit\n".into(),
            None,
        )
        .expect("commit VFS overlay");
    assert_ne!(c1, c0);
    assert_eq!(env.commit_oid, c1.to_hex());

    let commit_obj = repo.get_object(&c1).expect("load c1 commit object");
    let commit = Commit::decode(&commit_obj.payload).expect("decode c1 commit");
    let c1_tree = commit.tree;

    let tree_paths: BTreeSet<String> = commit_tree_map(&repo, &c1)
        .expect("flatten c1 commit tree")
        .into_keys()
        .collect();
    let expected_paths: BTreeSet<String> = [
        "README.md",
        "bin/tool.sh",
        "cold/never_touched.txt",
        "docs/guide.txt",
        "links/readme_link",
        "moved/draft_moved.txt",
        "moved/link",
        "moved/overwrite_dst.txt",
        "moved/sub/run.sh",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(
        tree_paths, expected_paths,
        "committed Git tree paths must exactly match POSIX overlay state"
    );

    let expected_blobs: [(&str, TreeMode, &[u8]); 9] = [
        ("README.md", TreeMode::File, b"base readme content\n"),
        (
            "bin/tool.sh",
            TreeMode::Executable,
            b"#!/bin/sh\necho base\n",
        ),
        (
            "cold/never_touched.txt",
            TreeMode::File,
            b"untouched cold blob\n",
        ),
        ("docs/guide.txt", TreeMode::File, b"nested guide text\n"),
        ("links/readme_link", TreeMode::Symlink, b"../README.md"),
        (
            "moved/draft_moved.txt",
            TreeMode::File,
            b"cross-dir payload\n",
        ),
        ("moved/link", TreeMode::Symlink, b"sub/run.sh"),
        (
            "moved/overwrite_dst.txt",
            TreeMode::File,
            b"new atomic payload\n",
        ),
        ("moved/sub/run.sh", TreeMode::Executable, final_script),
    ];
    for (rel, expected_mode, expected_bytes) in expected_blobs {
        let (mode, oid) = lookup_tree_path(&repo, OidKind::Sha1, c1_tree, rel)
            .expect("lookup tree path")
            .unwrap_or_else(|| panic!("expected `{rel}` in committed Git tree"));
        assert_eq!(mode, expected_mode, "tree mode mismatch for `{rel}`");
        let blob = repo.get_object(&oid).expect("load blob object");
        assert_eq!(
            blob.payload.as_slice(),
            expected_bytes,
            "blob content mismatch for `{rel}`"
        );
    }

    for absent in [
        "docs/old.txt",
        "docs/draft.txt",
        "work",
        "work/sub/run.sh",
        "work/link",
        "work/overwrite_src.txt",
        "moved/overwrite_src.txt",
        "moved/temp_link",
        "empty_src",
        "ephemeral.txt",
    ] {
        let found =
            lookup_tree_path(&repo, OidKind::Sha1, c1_tree, absent).expect("lookup deleted path");
        assert!(
            found.is_none(),
            "deleted/moved path `{absent}` must not exist in committed Git tree"
        );
    }
}

#[test]
fn g59_fuse_stream_session_loop_and_dev_fuse_fail_closed() {
    let dir = TempDir::new().expect("create tempdir");
    let (repo, _kstore, c0) = init_base_repo(dir.path());
    let mut vfs = VirtualTreeFs::open(&repo, "g59-fuse-stream", c0).expect("open vfs");

    // Pre-create one file so exact `(ino, fh)` are known for the concatenated binary stream.
    let (io_attr, io_fh) = vfs
        .create(&repo, ROOT_INODE, "stream_io.txt", 0o100_644)
        .expect("pre-create stream_io.txt");
    let _ = vfs
        .lookup(&repo, ROOT_INODE, "stream_io.txt")
        .expect("increment lookup count");

    let stream_payload = b"stream write payload\n";
    let mut raw_stream = Vec::new();
    raw_stream.extend_from_slice(&make_frame(FUSE_INIT, 101, 0, &init_body()));
    raw_stream.extend_from_slice(&make_frame(
        FUSE_MKDIR,
        102,
        ROOT_INODE,
        &mkdir_body(0o755, "stream_dir"),
    ));
    raw_stream.extend_from_slice(&make_frame(
        FUSE_CREATE,
        103,
        ROOT_INODE,
        &create_body(0o100_644, "stream_created.txt"),
    ));
    raw_stream.extend_from_slice(&make_frame(
        FUSE_WRITE,
        104,
        io_attr.ino,
        &write_body(io_fh, 0, stream_payload),
    ));
    raw_stream.extend_from_slice(&make_frame(
        FUSE_FLUSH,
        105,
        io_attr.ino,
        &flush_or_release_body(io_fh),
    ));
    raw_stream.extend_from_slice(&make_frame(
        FUSE_RELEASE,
        106,
        io_attr.ino,
        &flush_or_release_body(io_fh),
    ));
    raw_stream.extend_from_slice(&make_frame(FUSE_FORGET, 107, io_attr.ino, &forget_body(1)));
    raw_stream.extend_from_slice(&make_frame(FUSE_GETATTR, 108, ROOT_INODE, &[]));
    raw_stream.extend_from_slice(&make_frame(FUSE_STATFS, 109, ROOT_INODE, &[]));

    let mut reader = Cursor::new(raw_stream);
    let mut writer = Vec::new();
    let served =
        serve_fuse_stream(&mut vfs, &repo, &mut reader, &mut writer, None).expect("serve stream");
    assert_eq!(served, 9, "expected all 9 stream frames processed");

    // Decode every response frame from `writer` sequentially.
    let mut decoded_uniques = Vec::new();
    let mut created_ino_fh: Option<(u64, u64)> = None;
    let mut pos = 0usize;
    while pos < writer.len() {
        let hdr = FuseOutHeader::decode(&writer[pos..]).expect("decode stream response header");
        let frame_len = hdr.len as usize;
        assert!(
            frame_len >= FuseOutHeader::SIZE && pos + frame_len <= writer.len(),
            "malformed response frame length {frame_len} at offset {pos}"
        );
        assert_eq!(
            hdr.error, 0,
            "unexpected stream error {} for unique={}",
            hdr.error, hdr.unique
        );
        let payload = &writer[pos + FuseOutHeader::SIZE..pos + frame_len];
        match hdr.unique {
            101 => {
                assert!(payload.len() >= 24);
                assert_eq!(read_u32_le(payload, 0), FUSE_KERNEL_VERSION);
                assert_eq!(read_u32_le(payload, 4), FUSE_KERNEL_MINOR_VERSION);
            }
            102 => {
                let (_, _, mode) = parse_entry_out(payload);
                assert_eq!(mode & 0o170_000, 0o040_000);
            }
            103 => {
                assert_eq!(payload.len(), 144);
                let (cino, _, cmode) = parse_entry_out(&payload[0..128]);
                let cfh = read_u64_le(payload, 128);
                assert_eq!(cmode, 0o100_644);
                created_ino_fh = Some((cino, cfh));
            }
            104 => {
                assert_eq!(payload.len(), 8);
                assert_eq!(read_u32_le(payload, 0) as usize, stream_payload.len());
            }
            105 | 106 => assert!(payload.is_empty()),
            108 => {
                let (ino, _, mode) = parse_attr_out(payload);
                assert_eq!(ino, ROOT_INODE);
                assert_eq!(mode & 0o170_000, 0o040_000);
            }
            109 => {
                assert_eq!(payload.len(), 80);
                assert!(read_u64_le(payload, 0) > 0);
            }
            other => panic!("unexpected response unique={other}"),
        }
        decoded_uniques.push(hdr.unique);
        pos += frame_len;
    }
    assert_eq!(pos, writer.len());
    // Unique 107 (FUSE_FORGET) MUST NOT appear on the wire!
    assert_eq!(
        decoded_uniques,
        vec![101, 102, 103, 104, 105, 106, 108, 109],
        "FUSE_FORGET must emit zero bytes on the wire"
    );

    // Release the handle created by unique=103 and verify handle accounting reaches 0.
    let (cino, cfh) = created_ino_fh.expect("FUSE_CREATE response must allocate handle");
    vfs.release_file(cino, cfh)
        .expect("release stream_created.txt handle");
    assert_eq!(vfs.open_handle_count(), 0);

    // Confirm VFS state mutations persisted across the stream session.
    assert_eq!(
        vfs.lookup(&repo, ROOT_INODE, "stream_dir")
            .expect("lookup stream_dir")
            .kind,
        VfsNodeKind::Directory
    );
    assert_eq!(
        vfs.lookup(&repo, ROOT_INODE, "stream_created.txt")
            .expect("lookup stream_created.txt")
            .kind,
        VfsNodeKind::RegularFile
    );
    let io_after = vfs
        .getattr_path(&repo, "stream_io.txt")
        .expect("getattr stream_io.txt");
    assert_eq!(io_after.size, stream_payload.len() as u64);
    assert_eq!(
        vfs.read(&repo, io_after.ino, 0, 128)
            .expect("read stream_io.txt"),
        stream_payload
    );

    // Verify bounded `max_frames = Some(2)` stops cleanly after 2 frames.
    let mut bounded_stream = Vec::new();
    bounded_stream.extend_from_slice(&make_frame(FUSE_STATFS, 201, ROOT_INODE, &[]));
    bounded_stream.extend_from_slice(&make_frame(FUSE_STATFS, 202, ROOT_INODE, &[]));
    bounded_stream.extend_from_slice(&make_frame(FUSE_STATFS, 203, ROOT_INODE, &[]));
    let mut bounded_reader = Cursor::new(bounded_stream);
    let mut bounded_writer = Vec::new();
    let bounded = serve_fuse_stream(
        &mut vfs,
        &repo,
        &mut bounded_reader,
        &mut bounded_writer,
        Some(2),
    )
    .expect("serve bounded stream");
    assert_eq!(bounded, 2);
    let mut bounded_uniques = Vec::new();
    let mut bpos = 0usize;
    while bpos < bounded_writer.len() {
        let hdr = FuseOutHeader::decode(&bounded_writer[bpos..]).expect("decode bounded hdr");
        bounded_uniques.push(hdr.unique);
        bpos += hdr.len as usize;
    }
    assert_eq!(bounded_uniques, vec![201, 202]);

    // Verify `serve_dev_fuse_fd` fails closed on a non-existent device path.
    let missing_fuse = dir.path().join("no_fuse");
    let err = serve_dev_fuse_fd(&mut vfs, &repo, &missing_fuse, None)
        .expect_err("serve_dev_fuse_fd must fail closed on missing path");
    #[cfg(target_os = "linux")]
    assert!(
        matches!(err, VfsError::NotFound(_)),
        "expected VfsError::NotFound on Linux, got {err:?}"
    );
    #[cfg(not(target_os = "linux"))]
    assert!(
        matches!(err, VfsError::Unsupported(_)),
        "expected VfsError::Unsupported on non-Linux, got {err:?}"
    );

    // Honest per-OS capability probe & conditional `/dev/fuse` check (never fabricate mount PASS).
    let caps: PlatformVfsCapabilities = probe_platform_vfs_capabilities();
    let host_caps: PlatformVfsCapabilities = probe_host_vfs();
    assert_eq!(caps.os, std::env::consts::OS);
    assert_eq!(host_caps.os, std::env::consts::OS);
    // `cow_reflink_supported` is the only field that comes from a live operation: each
    // call clones a temporary file in the current directory, and a transient failure
    // (for example a full disk) makes that one probe indeterminate and report `false`.
    // Every other field is compared exactly; the reflink field must match a third,
    // direct probe on at least one side whenever that probe is conclusive, so a single
    // transient failure in any one of the three probes cannot fail the test.
    assert_eq!(
        PlatformVfsCapabilities {
            cow_reflink_supported: host_caps.cow_reflink_supported,
            ..caps.clone()
        },
        host_caps
    );
    let direct = probe_reflink(Path::new("."), Path::new("."));
    if !matches!(direct, ReflinkProbe::Indeterminate { .. }) {
        assert!(
            caps.cow_reflink_supported == direct.is_supported()
                || host_caps.cow_reflink_supported == direct.is_supported(),
            "neither zero-argument probe matches a conclusive direct probe: {direct:?}, \
             {caps:?}, {host_caps:?}"
        );
    }
    assert!(!host_caps.primary_backend.is_empty());
    assert!(!host_caps.host_mount_status.is_empty());
    assert!(!host_caps.fs_watcher_backend.is_empty());

    #[cfg(target_os = "linux")]
    assert_eq!(host_caps.kernel_mount_ready, dev_fuse_available());

    if !dev_fuse_available() {
        eprintln!(
            "SKIP: host-gated /dev/fuse unavailable (os={}, backend={})",
            host_caps.os, host_caps.primary_backend
        );
    } else {
        eprintln!(
            "INFO: host /dev/fuse accessible (os={}, backend={}); live kernel mount remains mount-privileged",
            host_caps.os, host_caps.primary_backend
        );
    }
}

fn drain_settled(
    watcher: &mut DirtyDirWatcher,
    ds: &mut DirstateV2,
    root: &Path,
) -> arks_vfs::WatcherDrainResult {
    let mut combined = watcher
        .drain_dirty_dirs_detailed()
        .expect("drain watcher events");
    apply_drain_to_dirstate(ds, root, &combined);
    let is_async_native = matches!(
        watcher.backend(),
        WatchBackend::MacosFsEvents | WatchBackend::WindowsReadDirectoryChanges
    );
    if is_async_native {
        let (full, _) = DirstateV2::build_full(root).expect("full reference dirstate");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while ds.flattened_entries() != full.flattened_entries()
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let next = watcher
                .drain_dirty_dirs_detailed()
                .expect("retry drain watcher events");
            combined.overflow_full_rescan |= next.overflow_full_rescan;
            for d in &next.dirty_dirs {
                if !combined.dirty_dirs.contains(d) {
                    combined.dirty_dirs.push(d.clone());
                }
            }
            apply_drain_to_dirstate(ds, root, &next);
        }
    }
    combined
}

#[test]
fn g59_dynamic_nested_dir_watcher_stress_and_overflow_recovery() {
    let wt = TempDir::new().expect("create worktree tempdir");
    let (mut ds, _) = DirstateV2::build_full(wt.path()).expect("initial full dirstate");
    let mut watcher = DirtyDirWatcher::watch(wt.path()).expect("start watcher");

    assert!(watcher.watched_dir_count() >= 1);
    #[cfg(target_os = "macos")]
    assert!(matches!(
        watcher.backend(),
        WatchBackend::MacosFsEvents | WatchBackend::DirectoryMtimePoll
    ));
    #[cfg(target_os = "windows")]
    assert!(matches!(
        watcher.backend(),
        WatchBackend::WindowsReadDirectoryChanges | WatchBackend::DirectoryMtimePoll
    ));
    #[cfg(target_os = "linux")]
    assert!(matches!(
        watcher.backend(),
        WatchBackend::LinuxInotify | WatchBackend::LinuxFanotify | WatchBackend::DirectoryMtimePoll
    ));
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    assert_eq!(watcher.backend(), WatchBackend::DirectoryMtimePoll);

    let tracks_per_dir_watches = matches!(
        watcher.backend(),
        WatchBackend::LinuxInotify | WatchBackend::DirectoryMtimePoll
    );

    // 1. Dynamic nested directory creation: create `a/b/c/d` + `a/b/c/d/first.rs`.
    let deep_dir = wt.path().join("a/b/c/d");
    fs::create_dir_all(&deep_dir).expect("create nested a/b/c/d");
    fs::write(deep_dir.join("first.rs"), b"pub fn first() -> u32 { 1 }\n").expect("write first.rs");

    let drain_1 = drain_settled(&mut watcher, &mut ds, wt.path());
    assert!(
        !drain_1.dirty_dirs.is_empty() || drain_1.overflow_full_rescan,
        "watcher must report dirty dirs after creating a/b/c/d/first.rs"
    );
    if tracks_per_dir_watches {
        assert!(
            watcher.watched_dir_count() >= 5,
            "watcher must dynamically register watches on root + a + a/b + a/b/c + a/b/c/d, got {}",
            watcher.watched_dir_count()
        );
    }
    assert_dirstate_matches_full(&ds, wt.path());

    // Subsequent edit + create inside dynamically registered `a/b/c/d` MUST be detected directly!
    fs::write(
        deep_dir.join("second.rs"),
        b"pub fn second() -> u32 { 2 }\n",
    )
    .expect("write second.rs");
    fs::write(
        deep_dir.join("first.rs"),
        b"pub fn first() -> u32 { 1001 }\n",
    )
    .expect("modify first.rs");

    let drain_2 = drain_settled(&mut watcher, &mut ds, wt.path());
    assert!(
        drain_2.dirty_dirs.iter().any(|d| d == "a/b/c/d") || drain_2.overflow_full_rescan,
        "second drain must detect `a/b/c/d`, got {:?}",
        drain_2.dirty_dirs
    );
    assert_dirstate_matches_full(&ds, wt.path());

    // Idle drain must return no spurious dirty directories (allow async OS queue to settle once).
    if !tracks_per_dir_watches {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = watcher.drain_dirty_dirs();
    }
    let idle = watcher.drain_dirty_dirs().expect("idle drain");
    assert!(idle.is_empty(), "expected empty idle drain, got {idle:?}");

    // P1-3: Same-length in-place overwrite immediately (same tick) must be detected on all OSes.
    let second_path = deep_dir.join("second.rs");
    let before_bytes = fs::read(&second_path).expect("read second.rs before same-length overwrite");
    let same_len_bytes: &[u8] = b"fn second_v2() -> u32 { 99 }\n";
    assert_eq!(
        before_bytes.len(),
        same_len_bytes.len(),
        "same-length overwrite fixture must preserve exact byte length"
    );
    assert_ne!(
        before_bytes.as_slice(),
        same_len_bytes,
        "same-length overwrite fixture must change file bytes"
    );
    let prev_sha = ds
        .flattened_entries()
        .get("a/b/c/d/second.rs")
        .expect("second.rs tracked before overwrite")
        .sha256
        .clone();
    fs::write(&second_path, same_len_bytes).expect("same-length in-place overwrite second.rs");

    let drain_same_len = drain_settled(&mut watcher, &mut ds, wt.path());
    assert!(
        drain_same_len.dirty_dirs.iter().any(|d| d == "a/b/c/d")
            || drain_same_len.overflow_full_rescan,
        "watcher must detect same-length in-place overwrite in `a/b/c/d`, got {:?}",
        drain_same_len.dirty_dirs
    );
    assert_dirstate_matches_full(&ds, wt.path());
    let next_sha = ds
        .flattened_entries()
        .get("a/b/c/d/second.rs")
        .expect("second.rs tracked after overwrite")
        .sha256
        .clone();
    assert_ne!(
        prev_sha, next_sha,
        "same-length in-place overwrite must update dirstate content digest"
    );

    // 2. Burst stress: 10 nested subdirs x 10 files (100 creates, then 50 modifies + 25 renames + 25 deletes).
    for d in 0..10usize {
        let sub = wt.path().join(format!("burst/d{d:02}/sub"));
        fs::create_dir_all(&sub).expect("create burst subdir");
        for f in 0..10usize {
            let content = format!("created dir={d:02} file={f}\n");
            fs::write(sub.join(format!("f{f}.txt")), content.as_bytes()).expect("write burst file");
        }
    }

    let _drain_creates = drain_settled(&mut watcher, &mut ds, wt.path());
    assert_dirstate_matches_full(&ds, wt.path());
    assert_eq!(ds.flattened_entries().len(), 102);
    if tracks_per_dir_watches {
        assert!(
            watcher.watched_dir_count() >= 25,
            "expected dynamic watches across all 10 nested burst subdirs, got {}",
            watcher.watched_dir_count()
        );
    }

    // Wave B2: 50 modifies + 25 renames (same-dir + cross-dir) + 25 deletes inside watched subdirs.
    for d in 0..10usize {
        let sub = wt.path().join(format!("burst/d{d:02}/sub"));
        // 50 modifies (5 per dir x 10 dirs, distinct byte lengths for coarse-mtime determinism).
        for f in 0..5usize {
            let updated = format!("modified-burst dir={d:02} file={f} revision=2\n");
            fs::write(sub.join(format!("f{f}.txt")), updated.as_bytes())
                .expect("modify burst file");
        }
        // 10 same-dir renames (f5.txt -> f5_same_dir.txt).
        fs::rename(sub.join("f5.txt"), sub.join("f5_same_dir.txt"))
            .expect("same-dir rename f5.txt");
        // 10 cross-dir renames (f6.txt -> next dir's f6_from_XX.txt).
        let next_sub = wt.path().join(format!("burst/d{:02}/sub", (d + 1) % 10));
        fs::rename(
            sub.join("f6.txt"),
            next_sub.join(format!("f6_from_{d:02}.txt")),
        )
        .expect("cross-dir rename f6.txt");
        // 5 extra same-dir renames (d in 0..5) + 5 extra deletes (d in 5..10) on f7.txt.
        if d < 5 {
            fs::rename(sub.join("f7.txt"), sub.join("f7_renamed.txt"))
                .expect("same-dir rename f7.txt");
        } else {
            fs::remove_file(sub.join("f7.txt")).expect("delete f7.txt");
        }
        // 20 deletes (f8.txt & f9.txt across all 10 dirs).
        fs::remove_file(sub.join("f8.txt")).expect("delete f8.txt");
        fs::remove_file(sub.join("f9.txt")).expect("delete f9.txt");
    }

    let _drain_mutations = drain_settled(&mut watcher, &mut ds, wt.path());
    assert_dirstate_matches_full(&ds, wt.path());
    assert_eq!(
        ds.flattened_entries().len(),
        77,
        "102 files - 25 deletes must equal exactly 77 tracked files with 0 dropped edits"
    );

    // 3. Simulated `IN_Q_OVERFLOW` fail-safe recovery.
    fs::write(
        wt.path().join("burst/d03/sub/overflow_added.rs"),
        b"pub const OVERFLOW_CAUGHT: bool = true;\n",
    )
    .expect("write overflow_added.rs");
    fs::create_dir_all(wt.path().join("overflow_tree/deep")).expect("create overflow_tree/deep");
    fs::write(
        wt.path()
            .join("overflow_tree/deep/missed_during_overflow.rs"),
        b"pub fn recovered() -> bool { true }\n",
    )
    .expect("write missed_during_overflow.rs");

    let overflow_buf = encode_raw_inotify_event(-1, INOTIFY_IN_Q_OVERFLOW, 0, None);
    let overflow_res = watcher
        .process_raw_inotify_bytes(&overflow_buf)
        .expect("process overflow inotify buffer");
    assert!(
        overflow_res.overflow_full_rescan,
        "IN_Q_OVERFLOW must trigger overflow_full_rescan = true"
    );

    // Combined synthetic IN_CREATE|IN_ISDIR + IN_Q_OVERFLOW buffer must also preserve overflow signal.
    let mut combined_buf = encode_raw_inotify_event(
        1,
        INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR,
        0,
        Some("overflow_tree"),
    );
    combined_buf.extend_from_slice(&encode_raw_inotify_event(
        -1,
        INOTIFY_IN_Q_OVERFLOW,
        0,
        None,
    ));
    let combined_res = watcher
        .process_raw_inotify_bytes(&combined_buf)
        .expect("process combined inotify buffer");
    assert!(
        combined_res.overflow_full_rescan,
        "mixed buffer containing IN_Q_OVERFLOW must set overflow_full_rescan = true"
    );

    // Full-rescan recovery catches 100% of files added prior to overflow.
    apply_drain_to_dirstate(&mut ds, wt.path(), &overflow_res);
    assert_dirstate_matches_full(&ds, wt.path());
    let flat_after_overflow = ds.flattened_entries();
    assert!(flat_after_overflow.contains_key("burst/d03/sub/overflow_added.rs"));
    assert!(flat_after_overflow.contains_key("overflow_tree/deep/missed_during_overflow.rs"));

    // Drain any residual OS notifications, then confirm post-overflow edits are watched cleanly.
    if matches!(
        watcher.backend(),
        WatchBackend::MacosFsEvents | WatchBackend::WindowsReadDirectoryChanges
    ) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = watcher
        .drain_dirty_dirs_detailed()
        .expect("flush residual post-overflow events");
    fs::write(
        wt.path().join("overflow_tree/deep/post_recovery.rs"),
        b"pub fn after_overflow() -> u32 { 42 }\n",
    )
    .expect("write post_recovery.rs");
    let post_drain = drain_settled(&mut watcher, &mut ds, wt.path());
    assert!(
        post_drain
            .dirty_dirs
            .iter()
            .any(|d| d == "overflow_tree/deep")
            || post_drain.overflow_full_rescan,
        "post-overflow watcher must detect `overflow_tree/deep`, got {:?}",
        post_drain
    );
    assert_dirstate_matches_full(&ds, wt.path());

    // 4. Malformed / truncated raw inotify buffers: zero panics, zero hangs.
    let empty_res = watcher
        .process_raw_inotify_bytes(&[])
        .expect("process empty inotify buffer");
    assert!(!empty_res.overflow_full_rescan);
    assert!(empty_res.dirty_dirs.is_empty());

    for truncated_len in 1..16usize {
        let garbage = vec![0xFFu8; truncated_len];
        let res = watcher
            .process_raw_inotify_bytes(&garbage)
            .expect("process truncated inotify buffer");
        assert!(!res.overflow_full_rescan);
    }

    // Header claiming huge name_len = u32::MAX (must not overflow or loop forever).
    let mut huge_name_len = Vec::with_capacity(16);
    huge_name_len.extend_from_slice(&1i32.to_ne_bytes());
    huge_name_len.extend_from_slice(&INOTIFY_IN_CREATE.to_ne_bytes());
    huge_name_len.extend_from_slice(&0u32.to_ne_bytes());
    huge_name_len.extend_from_slice(&u32::MAX.to_ne_bytes());
    let _ = watcher
        .process_raw_inotify_bytes(&huge_name_len)
        .expect("process u32::MAX name_len buffer");

    // Header claiming name_len = 1024 with only 3 trailing bytes.
    let mut short_name_buf = Vec::with_capacity(19);
    short_name_buf.extend_from_slice(&1i32.to_ne_bytes());
    short_name_buf.extend_from_slice(&(INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR).to_ne_bytes());
    short_name_buf.extend_from_slice(&0u32.to_ne_bytes());
    short_name_buf.extend_from_slice(&1024u32.to_ne_bytes());
    short_name_buf.extend_from_slice(b"abc");
    let _ = watcher
        .process_raw_inotify_bytes(&short_name_buf)
        .expect("process short-body name_len buffer");

    // Header with invalid UTF-8 name payload and unknown watch descriptor.
    let invalid_utf8 = raw_inotify_frame(
        999_999,
        INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR,
        0,
        &[0xFF, 0xFE, 0x80],
    );
    let _ = watcher
        .process_raw_inotify_bytes(&invalid_utf8)
        .expect("process invalid utf-8 inotify buffer");
}
