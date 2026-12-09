//! Gate `G63`: Binary `DirstateV2` (`ARKSDIR2`) + Zero-Copy View + Incremental
//! `snapshot_working_copy` Blob Cache & Incremental Tree Builder (`< 10 ms` K-Flow).
//!
//! Verifies:
//! 1. Versioned, SHA-256 checksum-verified binary `DirstateV2` round-trip (`to_binary`,
//!    `from_binary`, `from_bytes`, `DirstateV2View`), 1-bit tamper & truncation fail-closed
//!    rejection, and legacy `.dirstate.json` fallback + upgrade.
//! 2. `cow_ws` workspace listing/removal compatibility with both `.dirstate.bin` and `.dirstate.json`.
//! 3. `snapshot_working_copy` incremental `DirstateV2` cache hit, racy same-tick overwrite
//!    detection, backward clock-jump invalidation, corrupt cache self-healing, and
//!    `autocrlf` / `respect_filemode` policy fingerprint invalidation.
//! 4. `write_incremental_tree` 100% root-tree OID equivalence with `write_flat_tree` across
//!    adds, modifies, deletes, empty-dir pruning, renames, mode changes, file/dir swaps, and
//!    empty trees (both SHA-1 and SHA-256).
//! 5. 2,000-file repository single-file edit snapshot fast-path correctness and untouched
//!    subtree OID reuse.

use arks_hash::ObjectFormat;
use arks_kinetic::absorb::write_flat_tree;
use arks_kinetic::cow_ws::{
    list_workspace_records, remove_workspace_record, spawn_in_memory_workspace,
};
use arks_kinetic::dirstate_v2::{CachedBlobEntry, DirstateEntryKind, DirstateV2, DirstateV2View};
use arks_kinetic::format::{
    disable_kinetic_marker, ensure_kinetic_layout, is_kinetic_enabled, workspaces_dir,
};
use arks_kinetic::snapshot::{SnapshotPolicy, snapshot_working_copy, write_incremental_tree};
use arks_kinetic::{KineticError, KineticStore};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

fn init_repo_with_format(dir: &Path, format: ObjectFormat) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("info")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let cfg = match format {
        ObjectFormat::Sha1 => {
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n"
        }
        ObjectFormat::Sha256 => {
            "[core]\n\trepositoryformatversion = 1\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n[extensions]\n\tobjectformat = sha256\n"
        }
    };
    fs::write(git_dir.join("config"), cfg.as_bytes()).unwrap();
    Repository::open(&git_dir).unwrap()
}

fn init_repo(dir: &Path) -> Repository {
    init_repo_with_format(dir, ObjectFormat::Sha1)
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "G63 Tester".into(),
        email: "g63@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn set_file_mtime(path: &Path, time: SystemTime) {
    let f = OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(time).unwrap();
}

fn rewrite_same_mtime(path: &Path, content: &[u8], mtime: SystemTime) {
    let mut f = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f.set_modified(mtime).unwrap();
}

fn now_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

#[cfg(unix)]
fn file_ctime_ns(path: &Path) -> u128 {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).unwrap();
    let secs = meta.ctime().max(0) as u128;
    let nsec = meta.ctime_nsec().max(0) as u128;
    secs * 1_000_000_000 + nsec
}

#[cfg(not(unix))]
fn file_ctime_ns(_path: &Path) -> u128 {
    0
}

fn flatten_tree(
    repo: &Repository,
    oid_kind: OidKind,
    tree_oid: Oid,
) -> BTreeMap<String, (TreeMode, Oid)> {
    fn rec(
        repo: &Repository,
        oid_kind: OidKind,
        tree_oid: Oid,
        prefix: &str,
        out: &mut BTreeMap<String, (TreeMode, Oid)>,
    ) {
        let raw = repo.get_object(&tree_oid).unwrap();
        let tree = Tree::decode(&raw.payload, oid_kind).unwrap();
        for entry in tree.entries {
            let full = if prefix.is_empty() {
                entry.name
            } else {
                format!("{prefix}/{}", entry.name)
            };
            if entry.mode.is_tree() {
                rec(repo, oid_kind, entry.oid, &full, out);
            } else {
                out.insert(full, (entry.mode, entry.oid));
            }
        }
    }
    let mut out = BTreeMap::new();
    rec(repo, oid_kind, tree_oid, "", &mut out);
    out
}

fn put_blob(repo: &mut Repository, format: ObjectFormat, data: &[u8]) -> Oid {
    repo.store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, data.to_vec()))
        .unwrap()
}

#[test]
fn binary_dirstate_round_trip_view_and_fail_closed_tamper_truncation() {
    let dir = TempDir::new().unwrap();
    let wt = dir.path().join("wt");
    let git_dir = dir.path().join("git");
    fs::create_dir_all(wt.join("src/nested")).unwrap();
    fs::write(wt.join("README.md"), b"# arks g63\n").unwrap();
    fs::write(
        wt.join("src/nested/lib.rs"),
        b"pub fn answer() -> u32 { 42 }\n",
    )
    .unwrap();

    // Seed a submodule gitlink boundary inside `deps/sub`.
    let sub = wt.join("deps/sub");
    fs::create_dir_all(sub.join(".git")).unwrap();
    fs::write(
        sub.join(".git/HEAD"),
        b"1111111111111111111111111111111111111111\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = wt.join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("README.md", wt.join("readme_link")).unwrap();
    }

    let (mut ds, _) = DirstateV2::build_full(&wt).unwrap();
    ds = ds.with_racy_window_ns(37_000_000);
    ds.blob_scan_ts_ns = ds.scan_ts_ns.saturating_add(123);
    ds.blob_cache.insert(
        "README.md".into(),
        CachedBlobEntry {
            oid_hex: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            mode: 0o100644,
            policy_fp: 0x1234_5678_9abc_def0,
            size: 11,
            mtime_ns: 1_700_000_000_000_000_001,
            ctime_ns: 1_700_000_000_000_000_002,
            ino: 999,
            dev: 77,
            kind: DirstateEntryKind::Regular,
            executable: false,
        },
    );
    ds.blob_cache.insert(
        "src/nested/lib.rs".into(),
        CachedBlobEntry {
            oid_hex: "b".repeat(64),
            mode: 0o100755,
            policy_fp: 0xfeed_face_cafe_babe,
            size: 29,
            mtime_ns: 1_700_000_000_000_000_003,
            ctime_ns: 1_700_000_000_000_000_004,
            ino: 1000,
            dev: 77,
            kind: DirstateEntryKind::Regular,
            executable: true,
        },
    );

    // 1. Binary round-trip (`to_binary` / `from_binary` / `from_bytes` / `DirstateV2View`).
    let bin = ds.to_binary().unwrap();
    assert!(bin.starts_with(DirstateV2::BINARY_MAGIC));

    let decoded = DirstateV2::from_binary(&bin).unwrap();
    assert_eq!(decoded, ds);
    let via_from_bytes = DirstateV2::from_bytes(&bin).unwrap();
    assert_eq!(via_from_bytes, ds);

    let view = DirstateV2View::from_bytes(bin.clone()).unwrap();
    assert_eq!(view.version(), DirstateV2::FORMAT_VERSION);
    assert_eq!(view.scan_ts_ns(), ds.scan_ts_ns);
    assert_eq!(view.racy_window_ns(), 37_000_000);
    assert_eq!(view.blob_scan_ts_ns(), ds.blob_scan_ts_ns);
    assert_eq!(view.file_count(), ds.root.file_count());
    assert_eq!(view.root_merkle_hash(), ds.root.merkle_hash);
    assert_eq!(view.decode_full().unwrap(), ds);

    // 2. Default (empty merkle hash) binary round-trip.
    let empty_ds = DirstateV2::default();
    let empty_bin = empty_ds.to_binary().unwrap();
    let empty_view = DirstateV2View::from_bytes(empty_bin.clone()).unwrap();
    assert_eq!(empty_view.version(), DirstateV2::FORMAT_VERSION);
    assert_eq!(empty_view.file_count(), 0);
    assert_eq!(empty_view.root_merkle_hash(), "");
    assert_eq!(DirstateV2::from_binary(&empty_bin).unwrap(), empty_ds);

    // 3. On-disk save + DirstateV2View::open + DirstateV2::load.
    ds.save(&git_dir, "ws-bin").unwrap();
    let bin_path = workspaces_dir(&git_dir).join("ws-bin.dirstate.bin");
    assert!(bin_path.is_file());
    let disk_view = DirstateV2View::open(&git_dir, "ws-bin").unwrap().unwrap();
    assert_eq!(disk_view.root_merkle_hash(), ds.root.merkle_hash);
    assert_eq!(disk_view.file_count(), ds.root.file_count());
    assert_eq!(DirstateV2::load(&git_dir, "ws-bin").unwrap().unwrap(), ds);

    // 4. 1-bit tamper rejection across header, body, and SHA-256 trailer.
    for &idx in &[
        0usize,
        7,
        12,
        24,
        80,
        bin.len() / 2,
        bin.len() - 33,
        bin.len() - 1,
    ] {
        let mut tampered = bin.clone();
        tampered[idx] ^= 0x01;
        assert!(
            matches!(
                DirstateV2::from_binary(&tampered),
                Err(KineticError::InvalidFormat(_))
            ),
            "1-bit flip at offset {idx} must fail closed in from_binary"
        );
        assert!(
            DirstateV2::from_bytes(&tampered).is_err(),
            "1-bit flip at offset {idx} must fail closed in from_bytes"
        );
        assert!(
            matches!(
                DirstateV2View::from_bytes(tampered),
                Err(KineticError::InvalidFormat(_))
            ),
            "1-bit flip at offset {idx} must fail closed in DirstateV2View"
        );
    }

    // 5. Truncation and trailing garbage fail-closed rejection.
    for &cut in &[0usize, 4, 8, 64, bin.len() / 2, bin.len() - 1] {
        let truncated = &bin[..cut];
        assert!(
            DirstateV2::from_binary(truncated).is_err(),
            "truncation to {cut} bytes must fail closed in from_binary"
        );
        assert!(
            DirstateV2::from_bytes(truncated).is_err(),
            "truncation to {cut} bytes must fail closed in from_bytes"
        );
        assert!(
            DirstateV2View::from_bytes(truncated.to_vec()).is_err(),
            "truncation to {cut} bytes must fail closed in DirstateV2View"
        );
    }
    let mut with_extra = bin.clone();
    with_extra.push(0x00);
    assert!(DirstateV2::from_binary(&with_extra).is_err());

    // 6. Corrupt on-disk `.dirstate.bin` fails closed even if a legacy `.dirstate.json` also exists.
    fs::write(
        workspaces_dir(&git_dir).join("ws-bin.dirstate.json"),
        serde_json::to_vec(&ds).unwrap(),
    )
    .unwrap();
    let mut corrupt_disk = bin;
    corrupt_disk[16] ^= 0x80;
    fs::write(&bin_path, &corrupt_disk).unwrap();
    assert!(
        matches!(
            DirstateV2::load(&git_dir, "ws-bin"),
            Err(KineticError::InvalidFormat(_))
        ),
        "corrupt .dirstate.bin must fail closed rather than silently falling back to legacy JSON"
    );
}

#[test]
fn legacy_json_fallback_upgrade_and_cow_ws_lifecycle() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let common = repo.common_dir().to_path_buf();
    ensure_kinetic_layout(&common).unwrap();

    // Write legacy v2 JSON directly without `.dirstate.bin`.
    let legacy_json = serde_json::json!({
        "version": 2,
        "root": {
            "dir_mtime_ns": 10,
            "merkle_hash": "0".repeat(64),
            "files": {
                "legacy.txt": {
                    "size": 5,
                    "mtime_ns": 100,
                    "sha256": "a".repeat(64),
                    "executable": false
                }
            },
            "subdirs": {}
        }
    });
    let legacy_bytes = serde_json::to_vec(&legacy_json).unwrap();
    let json_path = workspaces_dir(&common).join("ws-leg.dirstate.json");
    let bin_path = workspaces_dir(&common).join("ws-leg.dirstate.bin");
    fs::write(&json_path, &legacy_bytes).unwrap();

    // Fallback load via both `from_bytes` and `DirstateV2::load`.
    let from_bytes_ds = DirstateV2::from_bytes(&legacy_bytes).unwrap();
    assert_eq!(from_bytes_ds.version, 2);
    assert!(from_bytes_ds.blob_cache.is_empty());

    let loaded = DirstateV2::load(&common, "ws-leg").unwrap().unwrap();
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.root.file_count(), 1);

    // Future schema version in legacy JSON MUST fail closed.
    let future_bytes = serde_json::to_vec(&serde_json::json!({
        "version": 99,
        "root": { "dir_mtime_ns": 0, "merkle_hash": "", "files": {}, "subdirs": {} }
    }))
    .unwrap();
    assert!(matches!(
        DirstateV2::from_bytes(&future_bytes),
        Err(KineticError::InvalidFormat(_))
    ));

    // Saving upgrades to `.dirstate.bin` and removes stale `.dirstate.json`.
    loaded.save(&common, "ws-leg").unwrap();
    assert!(bin_path.is_file(), "save must write .dirstate.bin");
    assert!(
        !json_path.exists(),
        "save must remove stale legacy .dirstate.json"
    );

    // Verify `cow_ws::list_workspace_records` skips both `.dirstate.bin` and `.dirstate.json`,
    // and `cow_ws::remove_workspace_record` removes both dirstate files.
    let empty_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &BTreeMap::new()).unwrap();
    let commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: empty_tree,
                    parents: vec![],
                    author: sig(10),
                    committer: sig(10),
                    gpgsig: None,
                    message: "init\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    let _ = spawn_in_memory_workspace(&repo, "ws-leg", commit_oid).unwrap();
    // Re-create a legacy JSON alongside `.dirstate.bin` to prove both are skipped & deleted.
    fs::write(&json_path, &legacy_bytes).unwrap();

    let listed = list_workspace_records(&common).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].workspace_id, "ws-leg");

    remove_workspace_record(&common, "ws-leg", false).unwrap();
    assert!(!bin_path.exists());
    assert!(!json_path.exists());
    assert!(list_workspace_records(&common).unwrap().is_empty());
}

#[test]
fn snapshot_incremental_dirstate_cache_hit_racy_clock_jump_and_self_heal() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let policy = SnapshotPolicy::default();

    let settled_path = dir.path().join("settled.txt");
    fs::write(&settled_path, b"aaaaaaaa").unwrap();
    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(30))
        .unwrap();
    set_file_mtime(&settled_path, past);
    std::thread::sleep(Duration::from_millis(35));

    // Snapshot 1 populates initial commit and persists binary `default.dirstate.bin`.
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);

    let bin_path = workspaces_dir(repo.common_dir()).join("default.dirstate.bin");
    assert!(bin_path.is_file());
    let ds1 = DirstateV2::load(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    assert!(ds1.scan_ts_ns > 0);
    assert!(ds1.blob_cache.contains_key("settled.txt"));

    // Prove causally that settled cache HIT skips `fs::read`:
    // Overwrite `settled.txt` with same length while keeping identical mtime, then sleep past
    // the racy window and sync cached `ctime_ns` + watermarks so every stat field matches.
    let orig_mtime = fs::metadata(&settled_path).unwrap().modified().unwrap();
    rewrite_same_mtime(&settled_path, b"bbbbbbbb", orig_mtime);
    let disk_ct = file_ctime_ns(&settled_path);

    std::thread::sleep(Duration::from_millis(50));
    let settled_watermark = now_ns().saturating_sub(2_000_000);
    let mut spoofed_ds = ds1;
    spoofed_ds.scan_ts_ns = settled_watermark;
    spoofed_ds.blob_scan_ts_ns = settled_watermark;
    spoofed_ds.racy_window_ns = 10_000_000;
    if let Some(entry) = spoofed_ds.blob_cache.get_mut("settled.txt") {
        entry.ctime_ns = disk_ct;
    }
    spoofed_ds.save(repo.common_dir(), "default").unwrap();

    // Settled cache HIT must skip `fs::read` and report `changed == false`.
    let rep_hit = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &policy,
    )
    .unwrap();
    assert!(
        !rep_hit.changed,
        "settled matching stat entry must hit DirstateV2 blob_cache and skip fs::read"
    );

    // Backward clock jump MUST invalidate cache and read `"bbbbbbbb"` from disk!
    let mut back_ds = DirstateV2::load(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    back_ds.racy_window_ns = DirstateV2::DEFAULT_RACY_WINDOW_NS;
    back_ds.scan_ts_ns = now_ns().saturating_add(60_000_000_000);
    back_ds.save(repo.common_dir(), "default").unwrap();

    let rep_back = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &policy,
    )
    .unwrap();
    assert!(
        rep_back.changed,
        "backward system-clock jump must invalidate DirstateV2 cache and re-read disk"
    );
    let flat_back = flatten_tree(
        &repo,
        OidKind::Sha1,
        Oid::from_hex(&rep_back.tree_oid).unwrap(),
    );
    assert_eq!(
        repo.get_object(&flat_back["settled.txt"].1)
            .unwrap()
            .payload,
        b"bbbbbbbb"
    );

    // Racy same-tick same-length overwrite detection (even with matching mtime and synced ctime!).
    let racy_path = dir.path().join("racy.txt");
    fs::write(&racy_path, b"alpha-1111").unwrap();
    set_file_mtime(&racy_path, SystemTime::now());
    let rep_r1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(103),
        &policy,
    )
    .unwrap();
    assert!(rep_r1.changed);

    let racy_mtime = fs::metadata(&racy_path).unwrap().modified().unwrap();
    rewrite_same_mtime(&racy_path, b"omega-9999", racy_mtime);
    let racy_ct = file_ctime_ns(&racy_path);
    let mut racy_ds = DirstateV2::load(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    racy_ds.racy_window_ns = 500_000_000;
    if let Some(entry) = racy_ds.blob_cache.get_mut("racy.txt") {
        entry.ctime_ns = racy_ct;
    }
    racy_ds.save(repo.common_dir(), "default").unwrap();

    let rep_r2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(104),
        &policy,
    )
    .unwrap();
    assert!(
        rep_r2.changed,
        "racy same-tick same-length overwrite must NEVER hit cache"
    );
    let flat_r2 = flatten_tree(
        &repo,
        OidKind::Sha1,
        Oid::from_hex(&rep_r2.tree_oid).unwrap(),
    );
    assert_eq!(
        repo.get_object(&flat_r2["racy.txt"].1).unwrap().payload,
        b"omega-9999"
    );

    // Corrupt `.dirstate.bin` must NOT break `snapshot_working_copy`; it must cleanly rebuild!
    fs::write(&bin_path, b"ARKSDIR2corrupt-truncated").unwrap();
    assert!(DirstateV2::load(repo.common_dir(), "default").is_err());

    let rep_heal = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(105),
        &policy,
    )
    .unwrap();
    assert!(!rep_heal.changed);
    let healed_view = DirstateV2View::open(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    assert_eq!(healed_view.version(), DirstateV2::FORMAT_VERSION);

    // When Kinetic Mode is disabled, snapshot must NOT recreate `.dirstate.bin`.
    disable_kinetic_marker(repo.common_dir()).unwrap();
    fs::remove_file(&bin_path).unwrap();
    assert!(!is_kinetic_enabled(repo.common_dir()));
    let _ = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(106),
        &policy,
    )
    .unwrap();
    assert!(
        !bin_path.exists(),
        "dirstate.bin must only be persisted when Kinetic Mode is enabled"
    );
}

#[test]
fn snapshot_policy_change_invalidates_blob_cache_autocrlf_and_filemode() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = ObjectFormat::Sha1;

    // Seed base commit with LF `doc.txt` and Executable `script.sh`.
    let lf_blob = put_blob(&mut repo, format, b"hello\nworld\n");
    let script_blob = put_blob(&mut repo, format, b"#!/bin/sh\necho hi\n");
    let mut base_flat = BTreeMap::new();
    base_flat.insert("doc.txt".into(), (TreeMode::File, lf_blob));
    base_flat.insert("script.sh".into(), (TreeMode::Executable, script_blob));
    let base_tree = write_flat_tree(&mut repo, format, &base_flat).unwrap();
    let base_commit = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: base_tree,
                    parents: vec![],
                    author: sig(10),
                    committer: sig(10),
                    gpgsig: None,
                    message: "base\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &base_commit, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Write CRLF `doc.txt` and non-executable (0o644) `script.sh`, then settle timestamps.
    let doc_path = dir.path().join("doc.txt");
    let script_path = dir.path().join("script.sh");
    fs::write(&doc_path, b"hello\r\nworld\r\n").unwrap();
    fs::write(&script_path, b"#!/bin/sh\necho hi\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(30))
        .unwrap();
    set_file_mtime(&doc_path, past);
    set_file_mtime(&script_path, past);
    std::thread::sleep(Duration::from_millis(35));

    // Policy 1: `autocrlf = true, respect_filemode = false` -> both match base commit!
    let pol_norm = SnapshotPolicy {
        autocrlf: true,
        respect_filemode: false,
        ..SnapshotPolicy::default()
    };
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(20),
        &pol_norm,
    )
    .unwrap();
    assert!(!rep1.changed);

    // Repeat under same policy -> still settled cache hit, no change.
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(21),
        &pol_norm,
    )
    .unwrap();
    assert!(!rep2.changed);

    // Toggle `autocrlf = false`: policy_fp changes -> cache MUST invalidate and record raw CRLF!
    let pol_no_crlf = SnapshotPolicy {
        autocrlf: false,
        respect_filemode: false,
        ..SnapshotPolicy::default()
    };
    let rep3 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(22),
        &pol_no_crlf,
    )
    .unwrap();
    assert!(
        rep3.changed,
        "changing autocrlf policy must invalidate DirstateV2 blob_cache"
    );
    let flat3 = flatten_tree(&repo, OidKind::Sha1, Oid::from_hex(&rep3.tree_oid).unwrap());
    assert_eq!(
        repo.get_object(&flat3["doc.txt"].1).unwrap().payload,
        b"hello\r\nworld\r\n"
    );
    assert_eq!(flat3["script.sh"].0, TreeMode::Executable);

    // Toggle `respect_filemode = true` on Unix: policy_fp changes -> cache MUST invalidate and
    // record `script.sh` as `100644` (`TreeMode::File`).
    #[cfg(unix)]
    {
        let pol_filemode = SnapshotPolicy {
            autocrlf: false,
            respect_filemode: true,
            ..SnapshotPolicy::default()
        };
        let rep4 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(23),
            &pol_filemode,
        )
        .unwrap();
        assert!(
            rep4.changed,
            "changing respect_filemode policy must invalidate DirstateV2 blob_cache"
        );
        let flat4 = flatten_tree(&repo, OidKind::Sha1, Oid::from_hex(&rep4.tree_oid).unwrap());
        assert_eq!(flat4["script.sh"].0, TreeMode::File);
    }
}

#[test]
fn incremental_tree_oid_matches_write_flat_tree_across_all_mutations() {
    for (format, oid_kind) in [
        (ObjectFormat::Sha1, OidKind::Sha1),
        (ObjectFormat::Sha256, OidKind::Sha256),
    ] {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo_with_format(dir.path(), format);

        let b1 = put_blob(&mut repo, format, b"v1");
        let b2 = put_blob(&mut repo, format, b"v2");
        let b3 = put_blob(&mut repo, format, b"v3");
        let b4 = put_blob(&mut repo, format, b"link_target");

        let mut prev_flat = BTreeMap::new();
        prev_flat.insert("root.txt".into(), (TreeMode::File, b1));
        prev_flat.insert("a/b/c.txt".into(), (TreeMode::File, b1));
        prev_flat.insert("a/b/d.txt".into(), (TreeMode::File, b2));
        prev_flat.insert("a/other.txt".into(), (TreeMode::File, b1));
        prev_flat.insert("sibling/x/y/z.txt".into(), (TreeMode::File, b3));
        prev_flat.insert("solo/only.txt".into(), (TreeMode::File, b1));
        prev_flat.insert("swap_file".into(), (TreeMode::File, b1));
        prev_flat.insert("swap_dir/inner.txt".into(), (TreeMode::File, b2));

        let mut prev_tree = write_flat_tree(&mut repo, format, &prev_flat).unwrap();

        let assert_step = |repo: &mut Repository,
                           prev_tree: &mut Oid,
                           prev_flat: &mut BTreeMap<String, (TreeMode, Oid)>,
                           next_flat: BTreeMap<String, (TreeMode, Oid)>,
                           label: &str| {
            let inc_oid =
                write_incremental_tree(repo, format, oid_kind, *prev_tree, prev_flat, &next_flat)
                    .unwrap();
            let full_oid = write_flat_tree(repo, format, &next_flat).unwrap();
            assert_eq!(
                inc_oid, full_oid,
                "[{format:?}] incremental tree OID diverged from write_flat_tree on step `{label}`"
            );
            assert_eq!(flatten_tree(repo, oid_kind, inc_oid), next_flat);
            *prev_tree = inc_oid;
            *prev_flat = next_flat;
        };

        // 1. Zero-change fast path returns exact previous OID.
        let same = prev_flat.clone();
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            same,
            "zero-change",
        );

        // 2. Single-file modify deep in `a/b/c.txt` reuses untouched `sibling` subtree OID.
        let sibling_before = Tree::decode(&repo.get_object(&prev_tree).unwrap().payload, oid_kind)
            .unwrap()
            .entries
            .into_iter()
            .find(|e| e.name == "sibling")
            .unwrap()
            .oid;
        let mut step2 = prev_flat.clone();
        step2.insert("a/b/c.txt".into(), (TreeMode::File, b2));
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step2,
            "modify-deep",
        );
        let sibling_after = Tree::decode(&repo.get_object(&prev_tree).unwrap().payload, oid_kind)
            .unwrap()
            .entries
            .into_iter()
            .find(|e| e.name == "sibling")
            .unwrap()
            .oid;
        assert_eq!(
            sibling_before, sibling_after,
            "untouched sibling subtree OID must remain identical"
        );

        // 3. Add brand-new deeply nested file.
        let mut step3 = prev_flat.clone();
        step3.insert("brand/new/deep/file.txt".into(), (TreeMode::File, b3));
        assert_step(&mut repo, &mut prev_tree, &mut prev_flat, step3, "add-deep");

        // 4. Delete one file leaving subdir non-empty.
        let mut step4 = prev_flat.clone();
        step4.remove("a/b/d.txt");
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step4,
            "delete-partial-dir",
        );

        // 5. Delete last file in `solo/` -> empty dir must be pruned.
        let mut step5 = prev_flat.clone();
        step5.remove("solo/only.txt");
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step5,
            "delete-empty-dir",
        );

        // 6. Rename across directories.
        let mut step6 = prev_flat.clone();
        let moved_val = step6.remove("a/other.txt").unwrap();
        step6.insert("moved/sub/other.txt".into(), moved_val);
        assert_step(&mut repo, &mut prev_tree, &mut prev_flat, step6, "rename");

        // 7. Mode transitions (`File` -> `Executable` -> `Symlink`).
        let mut step7a = prev_flat.clone();
        step7a.insert("root.txt".into(), (TreeMode::Executable, b1));
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step7a,
            "mode-exec",
        );

        let mut step7b = prev_flat.clone();
        step7b.insert("root.txt".into(), (TreeMode::Symlink, b4));
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step7b,
            "mode-symlink",
        );

        // 8. Simultaneous file -> dir AND dir -> file swaps.
        let mut step8 = prev_flat.clone();
        step8.remove("swap_file");
        step8.insert("swap_file/nested/leaf.txt".into(), (TreeMode::File, b3));
        step8.remove("swap_dir/inner.txt");
        step8.insert("swap_dir".into(), (TreeMode::File, b1));
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            step8,
            "file-dir-swap",
        );

        // 9. Delete ALL files -> canonical empty Git tree.
        assert_step(
            &mut repo,
            &mut prev_tree,
            &mut prev_flat,
            BTreeMap::new(),
            "delete-all-empty-tree",
        );
        if format == ObjectFormat::Sha1 {
            assert_eq!(
                prev_tree.to_hex(),
                "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
            );
        }
    }
}

#[test]
fn scale_2000_files_single_edit_snapshot_fast_path_and_correctness() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let policy = SnapshotPolicy::default();

    // Create 2,000 files across 40 packages (50 files per package) with settled timestamps.
    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(30))
        .unwrap();
    for pkg in 0..40usize {
        let pkg_dir = dir.path().join(format!("pkg_{pkg:02}"));
        fs::create_dir_all(&pkg_dir).unwrap();
        for f in 0..50usize {
            let file_path = pkg_dir.join(format!("mod_{f:02}.rs"));
            fs::write(
                &file_path,
                format!("pub const ID: usize = {};\n", pkg * 50 + f),
            )
            .unwrap();
            set_file_mtime(&file_path, past);
        }
    }
    std::thread::sleep(Duration::from_millis(35));

    // Snapshot 1: initial 2,000-file working copy snapshot + populate binary `DirstateV2`.
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);
    assert_eq!(rep1.tracked_files, 2_000);

    let ds1 = DirstateV2::load(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    assert_eq!(ds1.blob_cache.len(), 2_000);
    let tree1_oid = Oid::from_hex(&rep1.tree_oid).unwrap();
    let root1_entries: BTreeMap<String, Oid> =
        Tree::decode(&repo.get_object(&tree1_oid).unwrap().payload, OidKind::Sha1)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| (e.name, e.oid))
            .collect();
    assert_eq!(root1_entries.len(), 40);

    // Snapshot 2: settled no-op fast path (0 changes, 0 tree writes).
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &policy,
    )
    .unwrap();
    assert!(!rep2.changed);
    assert_eq!(rep2.tree_oid, rep1.tree_oid);

    // Snapshot 3: edit exactly 1 of 2,000 files (`pkg_17/mod_23.rs`).
    let edited_path = dir.path().join("pkg_17/mod_23.rs");
    fs::write(&edited_path, b"pub const ID: usize = 999999;\n").unwrap();

    let rep3 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &policy,
    )
    .unwrap();
    assert!(rep3.changed);
    assert_eq!(rep3.tracked_files, 2_000);

    let tree3_oid = Oid::from_hex(&rep3.tree_oid).unwrap();
    let flat3 = flatten_tree(&repo, OidKind::Sha1, tree3_oid);
    assert_eq!(flat3.len(), 2_000);
    assert_eq!(
        repo.get_object(&flat3["pkg_17/mod_23.rs"].1)
            .unwrap()
            .payload,
        b"pub const ID: usize = 999999;\n"
    );

    // Root tree OID MUST be bit-for-bit identical to a full `write_flat_tree`.
    let oracle_tree_oid = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat3).unwrap();
    assert_eq!(tree3_oid, oracle_tree_oid);

    // All 39 untouched package subtree OIDs MUST be preserved identically!
    let root3_entries: BTreeMap<String, Oid> =
        Tree::decode(&repo.get_object(&tree3_oid).unwrap().payload, OidKind::Sha1)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| (e.name, e.oid))
            .collect();
    assert_eq!(root3_entries.len(), 40);
    for pkg in 0..40usize {
        let name = format!("pkg_{pkg:02}");
        if pkg == 17 {
            assert_ne!(root3_entries[&name], root1_entries[&name]);
        } else {
            assert_eq!(
                root3_entries[&name], root1_entries[&name],
                "untouched subtree `{name}` must keep its exact OID"
            );
        }
    }

    // Updated binary `DirstateV2` must contain all 2,000 entries with the new blob OID.
    let ds3 = DirstateV2::load(repo.common_dir(), "default")
        .unwrap()
        .unwrap();
    assert_eq!(ds3.blob_cache.len(), 2_000);
    assert_eq!(
        ds3.blob_cache["pkg_17/mod_23.rs"].oid_hex,
        flat3["pkg_17/mod_23.rs"].1.to_hex()
    );
}
