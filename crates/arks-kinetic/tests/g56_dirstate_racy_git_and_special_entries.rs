//! Gate G56: `DirstateV2` racy-git smudge elimination, full stat identity,
//! special entries (symlinks, submodule gitlinks, executable modes),
//! cross-OS type transitions (`regular <-> symlink <-> dir <-> gitlink`),
//! 1,000+ seeded randomized mutations incremental-vs-full oracle, and
//! `snapshot_working_copy` parity with `.gitignore`, `core.autocrlf`,
//! submodules, and `KineticStore::verify_integrity()`.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §3.

use arks_hash::ObjectFormat;
use arks_kinetic::atomic::sha256_hex;
use arks_kinetic::dirstate_v2::{DirstateEntryKind, DirstateV2, FileStatRecord};
use arks_kinetic::{KineticStore, SnapshotPolicy, snapshot_working_copy};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

/// Deterministic zero-dependency xorshift64 PRNG for repeatable mutation fuzzing.
struct Xorshift64 {
    state: u64,
}

impl Xorshift64 {
    fn new(seed: u64) -> Self {
        assert_ne!(seed, 0, "xorshift64 seed must be non-zero");
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_usize(&mut self, upper: usize) -> usize {
        assert!(upper > 0);
        (self.next_u64() as usize) % upper
    }
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "G56 Tester".into(),
        email: "g56@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn rel_to_path(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for seg in rel.split('/').filter(|s| !s.is_empty()) {
        path.push(seg);
    }
    path
}

fn parent_rel(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

fn set_file_mtime(path: &Path, mtime: SystemTime) {
    let file = fs::File::options()
        .write(true)
        .open(path)
        .unwrap_or_else(|e| panic!("open {} for set_modified: {e}", path.display()));
    file.set_modified(mtime)
        .unwrap_or_else(|e| panic!("set_modified {}: {e}", path.display()));
}

fn system_time_to_ns(t: SystemTime) -> u128 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn remove_path_any(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_dir() {
                fs::remove_dir_all(path)
                    .unwrap_or_else(|e| panic!("remove_dir_all {}: {e}", path.display()));
            } else {
                fs::remove_file(path)
                    .unwrap_or_else(|e| panic!("remove_file {}: {e}", path.display()));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => panic!("symlink_metadata {}: {err}", path.display()),
    }
}

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .unwrap_or_else(|e| panic!("chmod {:o} {}: {e}", mode, path.display()));
}

#[cfg(unix)]
fn is_unix_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn init_git_dir(git_dir: &Path, autocrlf: bool) -> Repository {
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    fs::create_dir_all(git_dir.join("info")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let cfg = if autocrlf {
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n\tautocrlf = true\n"
    } else {
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n"
    };
    fs::write(git_dir.join("config"), cfg.as_bytes()).unwrap();
    Repository::open(git_dir).unwrap()
}

fn init_work_repo(work_dir: &Path, autocrlf: bool) -> Repository {
    init_git_dir(&work_dir.join(".git"), autocrlf)
}

fn commit_single_file(
    repo: &mut Repository,
    file_name: &str,
    content: &[u8],
    parent: Option<Oid>,
    ts: i64,
    message: &str,
) -> (Oid, Oid) {
    let blob_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, content),
        )
        .unwrap();
    let tree_bytes = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: file_name.to_string(),
        oid: blob_oid,
    }])
    .unwrap()
    .encode()
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree_bytes),
        )
        .unwrap();
    let commit_bytes = Commit {
        tree: tree_oid,
        parents: parent.into_iter().collect(),
        author: sig(ts),
        committer: sig(ts),
        gpgsig: None,
        message: message.to_string(),
    }
    .encode()
    .unwrap();
    let commit_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, commit_bytes),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    (commit_oid, blob_oid)
}

fn write_lightweight_submodule(sub_dir: &Path, oid_hex: &str, detached: bool) {
    let git_dir = sub_dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    if detached {
        fs::write(git_dir.join("HEAD"), format!("{oid_hex}\n")).unwrap();
    } else {
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git_dir.join("refs/heads/main"), format!("{oid_hex}\n")).unwrap();
    }
    fs::write(
        sub_dir.join("sub_internal.txt"),
        format!("internal payload for {oid_hex}\n"),
    )
    .unwrap();
}

fn flatten_git_tree(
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
                entry.name.clone()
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

fn normalized_record_tuple(rec: &FileStatRecord) -> (&DirstateEntryKind, &str, bool, u64) {
    (&rec.kind, rec.sha256.as_str(), rec.executable, rec.size)
}

fn assert_dirstate_oracle_eq(incremental: &DirstateV2, full: &DirstateV2, ctx: &str) {
    let inc_map = incremental.flattened_entries();
    let full_map = full.flattened_entries();

    let inc_keys: Vec<&String> = inc_map.keys().collect();
    let full_keys: Vec<&String> = full_map.keys().collect();
    assert_eq!(
        inc_keys, full_keys,
        "[{ctx}] flattened entry key sets differ (incremental vs full)"
    );

    for (path, full_rec) in &full_map {
        let inc_rec = inc_map
            .get(path)
            .unwrap_or_else(|| panic!("[{ctx}] incremental missing path `{path}`"));
        assert_eq!(
            normalized_record_tuple(inc_rec),
            normalized_record_tuple(full_rec),
            "[{ctx}] entry mismatch for `{path}`:\n  inc ={inc_rec:?}\n  full={full_rec:?}"
        );
    }

    assert_eq!(
        incremental.root.merkle_hash, full.root.merkle_hash,
        "[{ctx}] root merkle hash mismatch (incremental vs full)"
    );
}

#[test]
fn g56_racy_git_same_tick_same_length_rewrite_always_detected() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let a_path = root.join("a.txt");
    let sub_dir = root.join("sub");
    let b_path = sub_dir.join("b.txt");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(&a_path, b"AAAA-1111").unwrap();
    fs::write(&b_path, b"BBBB-2222").unwrap();

    let (mut ds, init_report) = DirstateV2::build_full(root).unwrap();
    assert_eq!(DirstateV2::FORMAT_VERSION, 3);
    assert_eq!(DirstateV2::DEFAULT_RACY_WINDOW_NS, 25_000_000);
    assert_eq!(ds.version, DirstateV2::FORMAT_VERSION);
    assert_eq!(ds.racy_window_ns, DirstateV2::DEFAULT_RACY_WINDOW_NS);
    assert!(ds.scan_ts_ns > 0, "build_full must record scan_ts_ns");
    assert_eq!(init_report.added, vec!["a.txt", "sub/b.txt"]);
    let mut ds2 = ds.clone();

    // Record exact original mtimes, then immediately overwrite `a.txt` with SAME BYTE LENGTH
    // and explicitly restore its exact original mtime (worst-case NTFS 15.6 ms / ext4 coarse tick).
    let orig_a_mtime = fs::metadata(&a_path).unwrap().modified().unwrap();
    let orig_b_mtime = fs::metadata(&b_path).unwrap().modified().unwrap();
    assert!(system_time_to_ns(orig_b_mtime) > 0);

    fs::write(&a_path, b"ZZZZ-9999").unwrap();
    set_file_mtime(&a_path, orig_a_mtime);
    assert_eq!(fs::metadata(&a_path).unwrap().len(), 9);
    assert_eq!(
        fs::metadata(&a_path).unwrap().modified().unwrap(),
        orig_a_mtime
    );

    let rep_full_inc = ds.scan_incremental(root, None).unwrap();
    let rep_targeted = ds2.scan_incremental(root, Some(&[String::new()])).unwrap();
    let (fresh_full, _) = DirstateV2::build_full(root).unwrap();

    let expected_a_hash = sha256_hex(b"ZZZZ-9999");
    let expected_b_hash = sha256_hex(b"BBBB-2222");

    for (label, report, state) in [
        ("scan_incremental(None)", &rep_full_inc, &ds),
        ("scan_incremental(Some([\"\"]))", &rep_targeted, &ds2),
    ] {
        assert_eq!(
            report.modified,
            vec!["a.txt"],
            "{label}: same-tick same-length rewrite must be detected with zero false positives"
        );
        assert!(report.added.is_empty(), "{label}: unexpected added files");
        assert!(
            report.deleted.is_empty(),
            "{label}: unexpected deleted files"
        );
        assert_eq!(
            report.root_merkle_hash, fresh_full.root.merkle_hash,
            "{label}: root merkle hash must match fresh build_full"
        );
        let flat = state.flattened_entries();
        assert_eq!(flat["a.txt"].kind, DirstateEntryKind::Regular);
        assert_eq!(flat["a.txt"].sha256, expected_a_hash);
        assert_eq!(flat["sub/b.txt"].sha256, expected_b_hash);
        assert_dirstate_oracle_eq(state, &fresh_full, label);
    }

    // Explicitly prove the racy-git smudge window itself triggers re-hashing even when
    // EVERY stat identity field (`size`, `mtime_ns`, `ctime_ns`, `ino`, `dev`, `kind`, `executable`)
    // is identical between cached record and disk (e.g., Windows NTFS / same-tick coarse ctime).
    fs::write(&a_path, b"QQQQ-7777").unwrap();
    set_file_mtime(&a_path, SystemTime::now());
    let (probe_same_stat, _) = DirstateV2::build_full(root).unwrap();
    let mut ds_smudge = probe_same_stat.clone().with_racy_window_ns(100_000_000);
    assert_eq!(ds_smudge.racy_window_ns, 100_000_000);
    ds_smudge.root.files.get_mut("a.txt").unwrap().sha256 = expected_a_hash;
    ds_smudge.root.recompute_merkle();

    let smudge_rep = ds_smudge.scan_incremental(root, None).unwrap();
    assert_eq!(
        smudge_rep.modified,
        vec!["a.txt"],
        "racy-window smudge guard must re-hash even when all stat fields match identically"
    );
    assert_eq!(
        ds_smudge.flattened_entries()["a.txt"].sha256,
        sha256_hex(b"QQQQ-7777")
    );
    assert_dirstate_oracle_eq(&ds_smudge, &probe_same_stat, "explicit smudge window");

    // Future-timestamp smudge guard: set `sub/b.txt` mtime to `now + 60s`, capture dirstate,
    // rewrite with same byte length `"YYYY-8888"` and identical future mtime, and assert
    // BOTH full incremental and targeted incremental scans detect the modification.
    let future_target = SystemTime::now() + Duration::from_secs(60);
    set_file_mtime(&b_path, future_target);
    let quantized_future = fs::metadata(&b_path).unwrap().modified().unwrap();

    let (mut ds_future_none, _) = DirstateV2::build_full(root).unwrap();
    let mut ds_future_targeted = ds_future_none.clone();
    assert_eq!(
        ds_future_none.flattened_entries()["sub/b.txt"].sha256,
        expected_b_hash
    );

    fs::write(&b_path, b"YYYY-8888").unwrap();
    set_file_mtime(&b_path, quantized_future);
    assert_eq!(fs::metadata(&b_path).unwrap().len(), 9);
    assert_eq!(
        fs::metadata(&b_path).unwrap().modified().unwrap(),
        quantized_future
    );

    let rep_fut_none = ds_future_none.scan_incremental(root, None).unwrap();
    let rep_fut_targeted = ds_future_targeted
        .scan_incremental(root, Some(&["sub".to_string()]))
        .unwrap();
    let (fresh_future, _) = DirstateV2::build_full(root).unwrap();
    let expected_b_new_hash = sha256_hex(b"YYYY-8888");

    for (label, report, state) in [
        (
            "future mtime scan_incremental(None)",
            &rep_fut_none,
            &ds_future_none,
        ),
        (
            "future mtime scan_incremental(Some([\"sub\"]))",
            &rep_fut_targeted,
            &ds_future_targeted,
        ),
    ] {
        assert_eq!(
            report.modified,
            vec!["sub/b.txt"],
            "{label}: future-timestamp same-length rewrite must NEVER be missed"
        );
        assert_eq!(
            state.flattened_entries()["sub/b.txt"].sha256,
            expected_b_new_hash
        );
        assert_eq!(report.root_merkle_hash, fresh_future.root.merkle_hash);
        assert_dirstate_oracle_eq(state, &fresh_future, label);
    }

    // Isolate the pure future-mtime branch (`mtime_ns >= prev_cutoff`) without setting
    // `scan_ts_ns` ahead of `now` (which would trigger the backward-clock branch instead):
    // write `sub/b.txt` with future `mtime = now + 60s`, sleep 40 ms (> `DEFAULT_RACY_WINDOW_NS`)
    // so `ctime_ns` settles strictly before `prev_cutoff`, build baseline `DirstateV2`, poison
    // only cached `sha256` with every stat field identical to disk, and confirm `scan_incremental`
    // re-hashes ONLY `sub/b.txt` (`files_hashed == 1`, leaving settled `a.txt` untouched).
    let pure_future_target = SystemTime::now() + Duration::from_secs(60);
    fs::write(&b_path, b"FUTR-6000").unwrap();
    set_file_mtime(&b_path, pure_future_target);
    let pure_future_hash = sha256_hex(b"FUTR-6000");

    std::thread::sleep(Duration::from_millis(40));

    let (baseline_future, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        baseline_future.racy_window_ns,
        DirstateV2::DEFAULT_RACY_WINDOW_NS
    );
    let prev_cutoff = baseline_future
        .scan_ts_ns
        .saturating_sub(baseline_future.racy_window_ns);
    let baseline_flat = baseline_future.flattened_entries();
    assert!(
        baseline_flat["a.txt"].mtime_ns < prev_cutoff
            && baseline_flat["a.txt"].ctime_ns < prev_cutoff,
        "a.txt must be strictly settled outside the racy window"
    );
    assert!(
        baseline_flat["sub/b.txt"].ctime_ns < prev_cutoff,
        "sub/b.txt ctime_ns ({}) must be strictly older than prev_cutoff ({prev_cutoff})",
        baseline_flat["sub/b.txt"].ctime_ns
    );
    assert!(
        baseline_flat["sub/b.txt"].mtime_ns >= prev_cutoff,
        "sub/b.txt future mtime_ns ({}) must be >= prev_cutoff ({prev_cutoff})",
        baseline_flat["sub/b.txt"].mtime_ns
    );

    let mut ds_future_pure_none = baseline_future.clone();
    {
        let sub_node = ds_future_pure_none.root.subdirs.get_mut("sub").unwrap();
        sub_node.files.get_mut("b.txt").unwrap().sha256 = expected_b_hash;
        sub_node.recompute_merkle();
    }
    ds_future_pure_none.root.recompute_merkle();
    let mut ds_future_pure_targeted = ds_future_pure_none.clone();

    let rep_fut_pure_none = ds_future_pure_none.scan_incremental(root, None).unwrap();
    assert!(
        ds_future_pure_none.scan_ts_ns >= baseline_future.scan_ts_ns,
        "pure future-mtime test must keep prev_scan_ts_ns <= current_scan_ts_ns"
    );
    let rep_fut_pure_targeted = ds_future_pure_targeted
        .scan_incremental(root, Some(&["sub".to_string()]))
        .unwrap();

    for (label, report, state) in [
        (
            "pure future mtime scan_incremental(None)",
            &rep_fut_pure_none,
            &ds_future_pure_none,
        ),
        (
            "pure future mtime scan_incremental(Some([\"sub\"]))",
            &rep_fut_pure_targeted,
            &ds_future_pure_targeted,
        ),
    ] {
        assert_eq!(
            report.files_hashed, 1,
            "{label}: must re-hash solely sub/b.txt via future-mtime branch (not backward-clock)"
        );
        assert_eq!(
            report.modified,
            vec!["sub/b.txt"],
            "{label}: future-mtime guard must trigger when ctime_ns < prev_cutoff"
        );
        assert_eq!(
            state.flattened_entries()["sub/b.txt"].sha256,
            pure_future_hash
        );
        assert_dirstate_oracle_eq(state, &baseline_future, label);
    }
}

#[test]
fn g56_special_entries_symlinks_gitlinks_exec_and_type_transitions() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // Initialize superproject `.git/` so absorbed `.git/modules/sub_file` lives cleanly under `.git`.
    let _super_repo = init_work_repo(root, false);
    fs::write(root.join("README.md"), b"superproject readme\n").unwrap();

    // 1. Submodule with `.git/` directory and HEAD pointing to `refs/heads/main`.
    let sub_dir = root.join("vendor/sub_dir");
    fs::create_dir_all(sub_dir.join("nested")).unwrap();
    let mut sub_dir_repo = init_work_repo(&sub_dir, false);
    let (sub_dir_oid_1, _) = commit_single_file(
        &mut sub_dir_repo,
        "inner.txt",
        b"sub_dir v1\n",
        None,
        100,
        "sub_dir init\n",
    );
    fs::write(sub_dir.join("inner.txt"), b"sub_dir v1\n").unwrap();
    fs::write(sub_dir.join("nested/hidden.txt"), b"never recurse here\n").unwrap();

    // 2. Submodule with `.git` file (`gitdir: ../../.git/modules/sub_file`) and HEAD -> ref.
    let sub_file = root.join("vendor/sub_file");
    let absorbed_gitdir = root.join(".git/modules/sub_file");
    fs::create_dir_all(sub_file.join("deep")).unwrap();
    let mut sub_file_repo = init_git_dir(&absorbed_gitdir, false);
    let (sub_file_oid_1, _) = commit_single_file(
        &mut sub_file_repo,
        "lib.rs",
        b"pub fn v1() {}\n",
        None,
        101,
        "sub_file init\n",
    );
    fs::write(
        sub_file.join(".git"),
        b"gitdir: ../../.git/modules/sub_file\n",
    )
    .unwrap();
    fs::write(sub_file.join("lib.rs"), b"pub fn v1() {}\n").unwrap();
    fs::write(sub_file.join("deep/secret.txt"), b"also never recurse\n").unwrap();

    let (mut ds, _) = DirstateV2::build_full(root).unwrap();
    let init_flat = ds.flattened_entries();
    assert_eq!(init_flat["vendor/sub_dir"].kind, DirstateEntryKind::Gitlink);
    assert_eq!(
        init_flat["vendor/sub_file"].kind,
        DirstateEntryKind::Gitlink
    );
    assert!(!init_flat["vendor/sub_dir"].sha256.is_empty());
    assert!(!init_flat["vendor/sub_file"].sha256.is_empty());
    assert!(
        !init_flat
            .keys()
            .any(|k| k.starts_with("vendor/sub_dir/") || k.starts_with("vendor/sub_file/")),
        "dirstate must NEVER recurse into submodule internal files: {:?}",
        init_flat.keys().collect::<Vec<_>>()
    );
    let sub_dir_sha_1 = init_flat["vendor/sub_dir"].sha256.clone();
    let sub_file_sha_1 = init_flat["vendor/sub_file"].sha256.clone();

    // Mutating internal files inside both submodules without changing HEAD must NOT recurse
    // or mark either gitlink modified.
    fs::write(sub_dir.join("inner.txt"), b"sub_dir dirty internal edit\n").unwrap();
    fs::write(sub_file.join("lib.rs"), b"pub fn dirty_internal() {}\n").unwrap();
    let noop_rep = ds
        .scan_incremental(root, Some(&["vendor".to_string()]))
        .unwrap();
    let (full_noop, _) = DirstateV2::build_full(root).unwrap();
    assert!(noop_rep.added.is_empty());
    assert!(noop_rep.modified.is_empty());
    assert!(noop_rep.deleted.is_empty());
    assert_dirstate_oracle_eq(&ds, &full_noop, "submodule internal file edit ignored");

    // Advance `.git/` submodule `refs/heads/main` OID and assert detection in targeted + full scans.
    let (sub_dir_oid_2, _) = commit_single_file(
        &mut sub_dir_repo,
        "inner.txt",
        b"sub_dir v2\n",
        Some(sub_dir_oid_1),
        102,
        "sub_dir bump\n",
    );
    assert_ne!(sub_dir_oid_2, sub_dir_oid_1);
    let rep_sub_dir = ds
        .scan_incremental(root, Some(&["vendor".to_string()]))
        .unwrap();
    let (full_sub_dir, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(rep_sub_dir.modified, vec!["vendor/sub_dir"]);
    assert_eq!(
        ds.flattened_entries()["vendor/sub_dir"].kind,
        DirstateEntryKind::Gitlink
    );
    assert_ne!(
        ds.flattened_entries()["vendor/sub_dir"].sha256,
        sub_dir_sha_1
    );
    assert_dirstate_oracle_eq(&ds, &full_sub_dir, "gitdir submodule HEAD ref advance");

    // Advance `.git` file submodule `refs/heads/main` OID, then test detached HEAD switch as well.
    let (sub_file_oid_2, _) = commit_single_file(
        &mut sub_file_repo,
        "lib.rs",
        b"pub fn v2() {}\n",
        Some(sub_file_oid_1),
        103,
        "sub_file bump\n",
    );
    assert_ne!(sub_file_oid_2, sub_file_oid_1);
    let rep_sub_file = ds
        .scan_incremental(root, Some(&["vendor".to_string()]))
        .unwrap();
    let (full_sub_file, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(rep_sub_file.modified, vec!["vendor/sub_file"]);
    let sub_file_sha_2 = ds.flattened_entries()["vendor/sub_file"].sha256.clone();
    assert_ne!(sub_file_sha_2, sub_file_sha_1);
    assert_dirstate_oracle_eq(&ds, &full_sub_file, "gitfile submodule HEAD ref advance");

    // Switch `.git` file submodule to a detached HEAD commit OID.
    let (sub_file_oid_3, _) = commit_single_file(
        &mut sub_file_repo,
        "lib.rs",
        b"pub fn v3() {}\n",
        Some(sub_file_oid_2),
        104,
        "sub_file detached\n",
    );
    fs::write(
        absorbed_gitdir.join("HEAD"),
        format!("{}\n", sub_file_oid_3.to_hex()),
    )
    .unwrap();
    let rep_sub_detached = ds
        .scan_incremental(root, Some(&["vendor".to_string()]))
        .unwrap();
    let (full_sub_detached, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(rep_sub_detached.modified, vec!["vendor/sub_file"]);
    assert_ne!(
        ds.flattened_entries()["vendor/sub_file"].sha256,
        sub_file_sha_2
    );
    assert_dirstate_oracle_eq(&ds, &full_sub_detached, "gitfile submodule detached HEAD");

    // 3. Unix-specific tests: symlinks (no dereferencing), executable bit flips, and full transitions.
    #[cfg(unix)]
    {
        let sym_dir = root.join("sym");
        fs::create_dir_all(&sym_dir).unwrap();
        let target_file = sym_dir.join("target.txt");
        let link_file = sym_dir.join("link.txt");
        let dangling_file = sym_dir.join("dangling.txt");
        fs::write(&target_file, b"target-v1\n").unwrap();
        std::os::unix::fs::symlink("target.txt", &link_file).unwrap();
        std::os::unix::fs::symlink("nonexistent/path.txt", &dangling_file).unwrap();

        let (mut ds_sym, _) = DirstateV2::build_full(root).unwrap();
        let sym_flat = ds_sym.flattened_entries();
        assert_eq!(sym_flat["sym/link.txt"].kind, DirstateEntryKind::Symlink);
        assert!(!sym_flat["sym/link.txt"].executable);
        assert_eq!(
            sym_flat["sym/dangling.txt"].kind,
            DirstateEntryKind::Symlink
        );
        let link_sha_v1 = sym_flat["sym/link.txt"].sha256.clone();

        // Modifying target file content must NOT mark symlink modified (proves no dereferencing!).
        fs::write(&target_file, b"target-v2-completely-different-length\n").unwrap();
        let rep_target = ds_sym
            .scan_incremental(root, Some(&["sym".to_string()]))
            .unwrap();
        let (full_target, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            rep_target.modified,
            vec!["sym/target.txt"],
            "editing symlink target file must NOT spuriously mark symlink modified"
        );
        assert_eq!(
            ds_sym.flattened_entries()["sym/link.txt"].sha256,
            link_sha_v1
        );
        assert_dirstate_oracle_eq(&ds_sym, &full_target, "symlink target file edited");

        // Changing symlink target itself MUST update sha256 and merkle_hash.
        let merkle_before_retarget = ds_sym.root.merkle_hash.clone();
        fs::remove_file(&link_file).unwrap();
        std::os::unix::fs::symlink("other-target.txt", &link_file).unwrap();
        let rep_retarget = ds_sym
            .scan_incremental(root, Some(&["sym".to_string()]))
            .unwrap();
        let (full_retarget, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(rep_retarget.modified, vec!["sym/link.txt"]);
        assert_eq!(
            ds_sym.flattened_entries()["sym/link.txt"].kind,
            DirstateEntryKind::Symlink
        );
        assert_ne!(
            ds_sym.flattened_entries()["sym/link.txt"].sha256,
            link_sha_v1
        );
        assert_ne!(ds_sym.root.merkle_hash, merkle_before_retarget);
        assert_dirstate_oracle_eq(&ds_sym, &full_retarget, "symlink retargeted");

        // Executable bit flip (`0o644 <-> 0o755`) detected in both targeted and full scans.
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let script = bin_dir.join("tool.sh");
        fs::write(&script, b"#!/bin/sh\necho ok\n").unwrap();
        set_unix_mode(&script, 0o644);

        let (mut ds_exec_targeted, _) = DirstateV2::build_full(root).unwrap();
        let mut ds_exec_full = ds_exec_targeted.clone();
        let merkle_644 = ds_exec_targeted.root.merkle_hash.clone();
        assert!(!ds_exec_targeted.flattened_entries()["bin/tool.sh"].executable);

        set_unix_mode(&script, 0o755);
        let rep_exec_t = ds_exec_targeted
            .scan_incremental(root, Some(&["bin".to_string()]))
            .unwrap();
        let rep_exec_f = ds_exec_full.scan_incremental(root, None).unwrap();
        let (full_755, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(rep_exec_t.modified, vec!["bin/tool.sh"]);
        assert_eq!(rep_exec_f.modified, vec!["bin/tool.sh"]);
        assert!(ds_exec_targeted.flattened_entries()["bin/tool.sh"].executable);
        assert!(ds_exec_full.flattened_entries()["bin/tool.sh"].executable);
        assert_ne!(ds_exec_targeted.root.merkle_hash, merkle_644);
        assert_dirstate_oracle_eq(&ds_exec_targeted, &full_755, "chmod 0644 -> 0755 targeted");
        assert_dirstate_oracle_eq(&ds_exec_full, &full_755, "chmod 0644 -> 0755 full");

        set_unix_mode(&script, 0o644);
        let rep_unexec_t = ds_exec_targeted
            .scan_incremental(root, Some(&["bin".to_string()]))
            .unwrap();
        let rep_unexec_f = ds_exec_full.scan_incremental(root, None).unwrap();
        let (full_644, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(rep_unexec_t.modified, vec!["bin/tool.sh"]);
        assert_eq!(rep_unexec_f.modified, vec!["bin/tool.sh"]);
        assert!(!ds_exec_targeted.flattened_entries()["bin/tool.sh"].executable);
        assert!(!ds_exec_full.flattened_entries()["bin/tool.sh"].executable);
        assert_eq!(ds_exec_targeted.root.merkle_hash, merkle_644);
        assert_dirstate_oracle_eq(&ds_exec_targeted, &full_644, "chmod 0755 -> 0644 targeted");
        assert_dirstate_oracle_eq(&ds_exec_full, &full_644, "chmod 0755 -> 0644 full");

        // Full Unix type transitions:
        // `regular -> symlink -> dir(with child) -> regular -> dir(with nested) -> regular`
        let morph_dir = root.join("morph_u");
        let morph_path = morph_dir.join("item");
        fs::create_dir_all(&morph_dir).unwrap();
        fs::write(&morph_path, b"regular-phase\n").unwrap();

        let (mut ds_tr, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item"].kind,
            DirstateEntryKind::Regular
        );

        // regular -> symlink
        remove_path_any(&morph_path);
        std::os::unix::fs::symlink("../README.md", &morph_path).unwrap();
        let _ = ds_tr
            .scan_incremental(root, Some(&["morph_u".to_string()]))
            .unwrap();
        let (full_tr1, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item"].kind,
            DirstateEntryKind::Symlink
        );
        assert_dirstate_oracle_eq(&ds_tr, &full_tr1, "unix regular -> symlink");

        // symlink -> dir(with child + nested leaf)
        remove_path_any(&morph_path);
        fs::create_dir_all(morph_path.join("deep")).unwrap();
        fs::write(morph_path.join("child.txt"), b"child-in-dir\n").unwrap();
        fs::write(morph_path.join("deep/leaf.txt"), b"deep-leaf\n").unwrap();
        let _ = ds_tr
            .scan_incremental(root, Some(&["morph_u".to_string()]))
            .unwrap();
        let (full_tr2, _) = DirstateV2::build_full(root).unwrap();
        assert!(!ds_tr.flattened_entries().contains_key("morph_u/item"));
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item/child.txt"].kind,
            DirstateEntryKind::Regular
        );
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item/deep/leaf.txt"].kind,
            DirstateEntryKind::Regular
        );
        assert_dirstate_oracle_eq(&ds_tr, &full_tr2, "unix symlink -> dir(with child)");

        // dir -> regular
        remove_path_any(&morph_path);
        fs::write(&morph_path, b"back-to-regular\n").unwrap();
        let _ = ds_tr
            .scan_incremental(root, Some(&["morph_u".to_string()]))
            .unwrap();
        let (full_tr3, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item"].kind,
            DirstateEntryKind::Regular
        );
        assert!(
            !ds_tr
                .flattened_entries()
                .keys()
                .any(|k| k.starts_with("morph_u/item/"))
        );
        assert_dirstate_oracle_eq(&ds_tr, &full_tr3, "unix dir -> regular");

        // file -> dir directly
        remove_path_any(&morph_path);
        fs::create_dir_all(&morph_path).unwrap();
        fs::write(morph_path.join("direct.txt"), b"direct\n").unwrap();
        let _ = ds_tr
            .scan_incremental(root, Some(&["morph_u".to_string()]))
            .unwrap();
        let (full_tr4, _) = DirstateV2::build_full(root).unwrap();
        assert_dirstate_oracle_eq(&ds_tr, &full_tr4, "unix file -> dir");

        // dir -> symlink directly
        remove_path_any(&morph_path);
        std::os::unix::fs::symlink("sym-after-dir", &morph_path).unwrap();
        let _ = ds_tr
            .scan_incremental(root, Some(&["morph_u".to_string()]))
            .unwrap();
        let (full_tr5, _) = DirstateV2::build_full(root).unwrap();
        assert_eq!(
            ds_tr.flattened_entries()["morph_u/item"].kind,
            DirstateEntryKind::Symlink
        );
        assert_dirstate_oracle_eq(&ds_tr, &full_tr5, "unix dir -> symlink");
    }

    // 4. Cross-OS transitions (Linux, macOS, Windows):
    //    - `regular file -> directory (with nested files) -> regular file`
    //    - `new nested subdir inside hinted dir`
    //    - `regular -> gitlink -> plain dir`
    let xform_dir = root.join("xform");
    let xform_node = xform_dir.join("node");
    fs::create_dir_all(&xform_dir).unwrap();
    fs::write(&xform_node, b"initial regular file\n").unwrap();

    let (mut ds_x, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        ds_x.flattened_entries()["xform/node"].kind,
        DirstateEntryKind::Regular
    );

    // regular -> directory (with nested files) using ONLY parent dir hint `"xform"`.
    remove_path_any(&xform_node);
    fs::create_dir_all(xform_node.join("nested")).unwrap();
    fs::write(xform_node.join("a.txt"), b"nested-a\n").unwrap();
    fs::write(xform_node.join("nested/b.txt"), b"nested-b\n").unwrap();
    let _ = ds_x
        .scan_incremental(root, Some(&["xform".to_string()]))
        .unwrap();
    let (full_x1, _) = DirstateV2::build_full(root).unwrap();
    assert!(!ds_x.flattened_entries().contains_key("xform/node"));
    assert!(ds_x.flattened_entries().contains_key("xform/node/a.txt"));
    assert!(
        ds_x.flattened_entries()
            .contains_key("xform/node/nested/b.txt")
    );
    assert_dirstate_oracle_eq(&ds_x, &full_x1, "cross-os regular -> dir(nested)");

    // directory -> regular file using ONLY parent dir hint `"xform"`.
    remove_path_any(&xform_node);
    fs::write(&xform_node, b"restored regular file\n").unwrap();
    let _ = ds_x
        .scan_incremental(root, Some(&["xform".to_string()]))
        .unwrap();
    let (full_x2, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        ds_x.flattened_entries()["xform/node"].kind,
        DirstateEntryKind::Regular
    );
    assert!(
        !ds_x
            .flattened_entries()
            .keys()
            .any(|k| k.starts_with("xform/node/"))
    );
    assert_dirstate_oracle_eq(&ds_x, &full_x2, "cross-os dir -> regular");

    // Brand-new multi-level nested subdir created inside hinted dir `"xform"`.
    fs::create_dir_all(xform_dir.join("brand_new/level2")).unwrap();
    fs::write(
        xform_dir.join("brand_new/level2/discovered.txt"),
        b"discovered via parent hint\n",
    )
    .unwrap();
    let rep_new_sub = ds_x
        .scan_incremental(root, Some(&["xform".to_string()]))
        .unwrap();
    let (full_x3, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        rep_new_sub.added,
        vec!["xform/brand_new/level2/discovered.txt"]
    );
    assert_dirstate_oracle_eq(
        &ds_x,
        &full_x3,
        "cross-os new nested subdir inside hinted dir",
    );

    // regular -> gitlink -> plain dir (by removing `.git`) using parent hint `"xform"`.
    remove_path_any(&xform_node);
    write_lightweight_submodule(
        &xform_node,
        "1111111111111111111111111111111111111111",
        false,
    );
    let _ = ds_x
        .scan_incremental(root, Some(&["xform".to_string()]))
        .unwrap();
    let (full_x4, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        ds_x.flattened_entries()["xform/node"].kind,
        DirstateEntryKind::Gitlink
    );
    assert!(
        !ds_x
            .flattened_entries()
            .contains_key("xform/node/sub_internal.txt")
    );
    assert_dirstate_oracle_eq(&ds_x, &full_x4, "cross-os regular -> gitlink");

    remove_path_any(&xform_node.join(".git"));
    let _ = ds_x
        .scan_incremental(root, Some(&["xform".to_string()]))
        .unwrap();
    let (full_x5, _) = DirstateV2::build_full(root).unwrap();
    assert!(!ds_x.flattened_entries().contains_key("xform/node"));
    assert_eq!(
        ds_x.flattened_entries()["xform/node/sub_internal.txt"].kind,
        DirstateEntryKind::Regular
    );
    assert_dirstate_oracle_eq(&ds_x, &full_x5, "cross-os gitlink -> plain dir");
}

#[derive(Debug, Default)]
struct MutationCounts {
    total: usize,
    create_file: usize,
    modify_file: usize,
    racy_rewrite: usize,
    delete_file: usize,
    #[cfg(unix)]
    toggle_exec: usize,
    #[cfg(unix)]
    symlink_ops: usize,
    nested_dir_ops: usize,
    file_to_dir: usize,
    dir_to_file: usize,
    gitlink_ops: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Absent,
    Regular,
    #[cfg(unix)]
    Symlink,
    NestedDir,
    Gitlink,
}

fn inspect_slot(root: &Path, slot_rel: &str) -> SlotState {
    let abs = rel_to_path(root, slot_rel);
    match fs::symlink_metadata(&abs) {
        Err(_) => SlotState::Absent,
        Ok(meta) => {
            let ft = meta.file_type();
            if ft.is_symlink() {
                #[cfg(unix)]
                {
                    SlotState::Symlink
                }
                #[cfg(not(unix))]
                {
                    SlotState::Absent
                }
            } else if ft.is_file() {
                SlotState::Regular
            } else if ft.is_dir() {
                if fs::symlink_metadata(abs.join(".git")).is_ok() {
                    SlotState::Gitlink
                } else {
                    SlotState::NestedDir
                }
            } else {
                SlotState::Absent
            }
        }
    }
}

fn collect_live_regular_files(root: &Path, slots: &[String]) -> Vec<String> {
    let mut files = Vec::new();
    for slot in slots {
        match inspect_slot(root, slot) {
            SlotState::Regular => files.push(slot.clone()),
            SlotState::NestedDir => {
                collect_regular_in_dir(root, slot, &mut files);
            }
            _ => {}
        }
    }
    files.sort();
    files
}

fn collect_regular_in_dir(root: &Path, dir_rel: &str, out: &mut Vec<String>) {
    let abs = rel_to_path(root, dir_rel);
    let Ok(rd) = fs::read_dir(&abs) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let child_rel = format!("{dir_rel}/{name}");
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_file() {
            out.push(child_rel);
        } else if meta.file_type().is_dir()
            && fs::symlink_metadata(entry.path().join(".git")).is_err()
        {
            collect_regular_in_dir(root, &child_rel, out);
        }
    }
}

#[test]
fn g56_seeded_1000_random_mutations_incremental_vs_full_oracle() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    const ANCHOR_DIRS: &[&str] = &["", "src", "src/a", "src/b", "docs", "sub"];
    for &anchor in ANCHOR_DIRS {
        if !anchor.is_empty() {
            fs::create_dir_all(rel_to_path(root, anchor)).unwrap();
        }
    }

    // Build deterministic bounded slots across the multi-level directory tree so the
    // working tree stays rich (~15-35 live entries) while remaining fast (<4s total).
    let mut slots: Vec<String> = Vec::new();
    for &anchor in ANCHOR_DIRS {
        for idx in 0..5usize {
            let rel = if anchor.is_empty() {
                format!("slot_{idx}")
            } else {
                format!("{anchor}/slot_{idx}")
            };
            slots.push(rel);
        }
    }

    // Seed one initial regular file per anchor directory.
    for (i, &anchor) in ANCHOR_DIRS.iter().enumerate() {
        let rel = if anchor.is_empty() {
            "slot_0".to_string()
        } else {
            format!("{anchor}/slot_0")
        };
        fs::write(rel_to_path(root, &rel), format!("seed-{i:04}-payload")).unwrap();
    }

    let (mut incremental, _) = DirstateV2::build_full(root).unwrap();
    let mut rng = Xorshift64::new(0x5EED_6560_A1B2_C3D4);
    let mut counts = MutationCounts::default();

    const BATCHES: usize = 105;
    const MUTS_PER_BATCH: usize = 10;

    for batch in 0..BATCHES {
        let mut dirty_hints: BTreeSet<String> = BTreeSet::new();
        let mut dirs_at_batch_start: BTreeSet<String> = slots
            .iter()
            .filter(|s| inspect_slot(root, s) == SlotState::NestedDir)
            .cloned()
            .collect();

        for step in 0..MUTS_PER_BATCH {
            let seq = batch * MUTS_PER_BATCH + step;
            let op = rng.next_usize(100);

            // Operation weights cover every required mutation type across 1,050 mutations.
            match op {
                // 0..15: create regular file
                0..=14 => {
                    let candidates: Vec<&String> = slots
                        .iter()
                        .filter(|s| inspect_slot(root, s) == SlotState::Absent)
                        .collect();
                    let target = if !candidates.is_empty() {
                        candidates[rng.next_usize(candidates.len())].clone()
                    } else {
                        // Also create a new file inside an existing NestedDir if all slots are occupied.
                        let dir_slots: Vec<&String> = slots
                            .iter()
                            .filter(|s| inspect_slot(root, s) == SlotState::NestedDir)
                            .collect();
                        if !dir_slots.is_empty() {
                            let d = dir_slots[rng.next_usize(dir_slots.len())];
                            format!("{d}/extra_{}.txt", rng.next_usize(4))
                        } else {
                            let s = slots[rng.next_usize(slots.len())].clone();
                            remove_path_any(&rel_to_path(root, &s));
                            s
                        }
                    };
                    let abs = rel_to_path(root, &target);
                    if let Some(p) = abs.parent() {
                        fs::create_dir_all(p).unwrap();
                    }
                    fs::write(&abs, format!("created-{seq:05}-len{}", rng.next_usize(64))).unwrap();
                    dirty_hints.insert(parent_rel(&target));
                    counts.create_file += 1;
                }
                // 15..29: modify existing regular file (varying length)
                15..=28 => {
                    let live = collect_live_regular_files(root, &slots);
                    if !live.is_empty() {
                        let rel = &live[rng.next_usize(live.len())];
                        let abs = rel_to_path(root, rel);
                        let extra = "x".repeat(rng.next_usize(32) + 1);
                        fs::write(&abs, format!("mod-{seq:05}-{extra}\n")).unwrap();
                        dirty_hints.insert(parent_rel(rel));
                        counts.modify_file += 1;
                    } else {
                        let rel = &slots[rng.next_usize(slots.len())];
                        remove_path_any(&rel_to_path(root, rel));
                        fs::write(rel_to_path(root, rel), format!("fallback-{seq:05}")).unwrap();
                        dirty_hints.insert(parent_rel(rel));
                        counts.create_file += 1;
                    }
                }
                // 29..43: same-length racy-git rewrite (with exact restored mtime!)
                29..=42 => {
                    let live = collect_live_regular_files(root, &slots);
                    if !live.is_empty() {
                        let rel = &live[rng.next_usize(live.len())];
                        let abs = rel_to_path(root, rel);
                        let parent = parent_rel(rel);

                        // Flush accumulated batch hints first so the cached dirstate is synchronized
                        // right at `orig_mtime` before performing the same-tick same-length rewrite.
                        let base_payload = format!("RACY-{seq:06}-AAAA");
                        fs::write(&abs, base_payload.as_bytes()).unwrap();
                        let orig_mtime = fs::metadata(&abs).unwrap().modified().unwrap();
                        dirty_hints.insert(parent.clone());
                        let pre_hints: Vec<String> = dirty_hints.iter().cloned().collect();
                        let _ = incremental
                            .scan_incremental(root, Some(&pre_hints))
                            .unwrap();
                        dirty_hints.clear();
                        dirs_at_batch_start = slots
                            .iter()
                            .filter(|s| inspect_slot(root, s) == SlotState::NestedDir)
                            .cloned()
                            .collect();

                        let mut mutated = base_payload.into_bytes();
                        let idx = mutated.len() - 1;
                        mutated[idx] = b'Z';
                        fs::write(&abs, &mutated).unwrap();
                        set_file_mtime(&abs, orig_mtime);
                        dirty_hints.insert(parent);
                        counts.racy_rewrite += 1;
                    } else {
                        let rel = &slots[rng.next_usize(slots.len())];
                        remove_path_any(&rel_to_path(root, rel));
                        fs::write(rel_to_path(root, rel), format!("seed-racy-{seq:05}")).unwrap();
                        dirty_hints.insert(parent_rel(rel));
                        counts.create_file += 1;
                    }
                }
                // 43..55: delete regular file (or symlink)
                43..=54 => {
                    let live = collect_live_regular_files(root, &slots);
                    if live.len() > 4 {
                        let rel = &live[rng.next_usize(live.len())];
                        remove_path_any(&rel_to_path(root, rel));
                        dirty_hints.insert(parent_rel(rel));
                        counts.delete_file += 1;
                    } else {
                        let rel = &slots[rng.next_usize(slots.len())];
                        if inspect_slot(root, rel) == SlotState::Absent {
                            fs::write(rel_to_path(root, rel), format!("refill-{seq:05}")).unwrap();
                            dirty_hints.insert(parent_rel(rel));
                            counts.create_file += 1;
                        } else {
                            let abs = rel_to_path(root, rel);
                            if inspect_slot(root, rel) == SlotState::Regular {
                                fs::write(&abs, format!("touch-{seq:05}")).unwrap();
                                dirty_hints.insert(parent_rel(rel));
                                counts.modify_file += 1;
                            } else {
                                remove_path_any(&abs);
                                fs::write(&abs, format!("replace-{seq:05}")).unwrap();
                                dirty_hints.insert(parent_rel(rel));
                                counts.dir_to_file += 1;
                            }
                        }
                    }
                }
                // 55..65: toggle executable bit (Unix) or modify regular file (non-Unix)
                55..=64 => {
                    let live = collect_live_regular_files(root, &slots);
                    if !live.is_empty() {
                        let rel = &live[rng.next_usize(live.len())];
                        let abs = rel_to_path(root, rel);
                        #[cfg(unix)]
                        {
                            let next_mode = if is_unix_executable(&abs) {
                                0o644
                            } else {
                                0o755
                            };
                            set_unix_mode(&abs, next_mode);
                            counts.toggle_exec += 1;
                        }
                        #[cfg(not(unix))]
                        {
                            fs::write(&abs, format!("win-mod-{seq:05}\n")).unwrap();
                            counts.modify_file += 1;
                        }
                        dirty_hints.insert(parent_rel(rel));
                    } else {
                        let rel = &slots[rng.next_usize(slots.len())];
                        remove_path_any(&rel_to_path(root, rel));
                        fs::write(rel_to_path(root, rel), format!("exec-seed-{seq:05}")).unwrap();
                        dirty_hints.insert(parent_rel(rel));
                        counts.create_file += 1;
                    }
                }
                // 65..74: create or retarget symlink (Unix) or nested dir op (non-Unix)
                65..=73 => {
                    #[cfg(unix)]
                    {
                        let sym_slots: Vec<&String> = slots
                            .iter()
                            .filter(|s| inspect_slot(root, s) == SlotState::Symlink)
                            .collect();
                        let rel = if !sym_slots.is_empty() && rng.next_usize(2) == 0 {
                            sym_slots[rng.next_usize(sym_slots.len())].clone()
                        } else {
                            slots[rng.next_usize(slots.len())].clone()
                        };
                        let abs = rel_to_path(root, &rel);
                        remove_path_any(&abs);
                        let target = format!("sym_target_{}_{}.txt", seq, rng.next_usize(8));
                        std::os::unix::fs::symlink(&target, &abs).unwrap();
                        dirty_hints.insert(parent_rel(&rel));
                        counts.symlink_ops += 1;
                    }
                    #[cfg(not(unix))]
                    {
                        let rel = slots[rng.next_usize(slots.len())].clone();
                        let abs = rel_to_path(root, &rel);
                        remove_path_any(&abs);
                        fs::create_dir_all(abs.join("deep")).unwrap();
                        fs::write(abs.join("deep/leaf.txt"), format!("nested-{seq:05}")).unwrap();
                        dirty_hints.insert(parent_rel(&rel));
                        if dirs_at_batch_start.contains(&rel) {
                            dirty_hints.insert(rel.clone());
                            dirty_hints.insert(format!("{rel}/deep"));
                        }
                        counts.nested_dir_ops += 1;
                    }
                }
                // 74..82: create or remove nested directory
                74..=81 => {
                    let dir_slots: Vec<&String> = slots
                        .iter()
                        .filter(|s| inspect_slot(root, s) == SlotState::NestedDir)
                        .collect();
                    if !dir_slots.is_empty() && rng.next_usize(2) == 0 {
                        let rel = dir_slots[rng.next_usize(dir_slots.len())].clone();
                        remove_path_any(&rel_to_path(root, &rel));
                        dirty_hints.insert(parent_rel(&rel));
                    } else {
                        let rel = slots[rng.next_usize(slots.len())].clone();
                        let abs = rel_to_path(root, &rel);
                        remove_path_any(&abs);
                        fs::create_dir_all(abs.join("inner")).unwrap();
                        fs::write(abs.join("a.txt"), format!("dir-a-{seq:05}")).unwrap();
                        fs::write(abs.join("inner/b.txt"), format!("dir-b-{seq:05}")).unwrap();
                        dirty_hints.insert(parent_rel(&rel));
                        if dirs_at_batch_start.contains(&rel) {
                            dirty_hints.insert(rel.clone());
                            dirty_hints.insert(format!("{rel}/inner"));
                        }
                    }
                    counts.nested_dir_ops += 1;
                }
                // 82..88: replace regular file with directory (containing nested files)
                82..=87 => {
                    let reg_slots: Vec<&String> = slots
                        .iter()
                        .filter(|s| inspect_slot(root, s) == SlotState::Regular)
                        .collect();
                    let rel = if !reg_slots.is_empty() {
                        reg_slots[rng.next_usize(reg_slots.len())].clone()
                    } else {
                        slots[rng.next_usize(slots.len())].clone()
                    };
                    let abs = rel_to_path(root, &rel);
                    remove_path_any(&abs);
                    fs::create_dir_all(abs.join("sub")).unwrap();
                    fs::write(abs.join("child.txt"), format!("f2d-{seq:05}")).unwrap();
                    fs::write(abs.join("sub/grand.txt"), format!("f2d-grand-{seq:05}")).unwrap();
                    dirty_hints.insert(parent_rel(&rel));
                    if dirs_at_batch_start.contains(&rel) {
                        dirty_hints.insert(rel.clone());
                        dirty_hints.insert(format!("{rel}/sub"));
                    }
                    counts.file_to_dir += 1;
                }
                // 88..94: replace directory with regular file
                88..=93 => {
                    let dir_slots: Vec<&String> = slots
                        .iter()
                        .filter(|s| inspect_slot(root, s) == SlotState::NestedDir)
                        .collect();
                    let rel = if !dir_slots.is_empty() {
                        dir_slots[rng.next_usize(dir_slots.len())].clone()
                    } else {
                        slots[rng.next_usize(slots.len())].clone()
                    };
                    let abs = rel_to_path(root, &rel);
                    remove_path_any(&abs);
                    fs::write(&abs, format!("d2f-{seq:05}\n")).unwrap();
                    dirty_hints.insert(parent_rel(&rel));
                    counts.dir_to_file += 1;
                }
                // 94..100: create or update submodule gitlink
                _ => {
                    let gitlink_slots: Vec<&String> = slots
                        .iter()
                        .filter(|s| inspect_slot(root, s) == SlotState::Gitlink)
                        .collect();
                    let rel = if !gitlink_slots.is_empty() && rng.next_usize(2) == 0 {
                        gitlink_slots[rng.next_usize(gitlink_slots.len())].clone()
                    } else {
                        let sub_slots: Vec<&String> =
                            slots.iter().filter(|s| s.starts_with("sub/")).collect();
                        sub_slots[rng.next_usize(sub_slots.len())].clone()
                    };
                    let abs = rel_to_path(root, &rel);
                    let oid_hex =
                        format!("{:040x}", (seq as u64).wrapping_mul(0x9E37_79B9) ^ 0xA55A);
                    if inspect_slot(root, &rel) != SlotState::Gitlink {
                        remove_path_any(&abs);
                    }
                    write_lightweight_submodule(&abs, &oid_hex, rng.next_usize(2) == 0);
                    dirty_hints.insert(parent_rel(&rel));
                    counts.gitlink_ops += 1;
                }
            }
            counts.total += 1;
        }

        let hints_vec: Vec<String> = dirty_hints.into_iter().collect();
        let _ = incremental
            .scan_incremental(root, Some(&hints_vec))
            .unwrap();
        let (full, _) = DirstateV2::build_full(root).unwrap();
        assert_dirstate_oracle_eq(&incremental, &full, &format!("random oracle batch {batch}"));
    }

    assert!(
        counts.total >= 1_000,
        "must execute at least 1,000 mutations, executed {}",
        counts.total
    );
    assert!(counts.create_file >= 30, "counts={counts:?}");
    assert!(counts.modify_file >= 30, "counts={counts:?}");
    assert!(counts.racy_rewrite >= 50, "counts={counts:?}");
    assert!(counts.delete_file >= 20, "counts={counts:?}");
    assert!(counts.nested_dir_ops >= 20, "counts={counts:?}");
    assert!(counts.file_to_dir >= 20, "counts={counts:?}");
    assert!(counts.dir_to_file >= 20, "counts={counts:?}");
    assert!(counts.gitlink_ops >= 20, "counts={counts:?}");
    #[cfg(unix)]
    {
        assert!(counts.toggle_exec >= 30, "counts={counts:?}");
        assert!(counts.symlink_ops >= 30, "counts={counts:?}");
    }

    // Ensure every entry kind is present before testing persistence round-trip (`save` + `load`).
    fs::write(root.join("docs/persist_regular.txt"), b"persist-me\n").unwrap();
    let persist_sub = root.join("sub/persist_gitlink");
    remove_path_any(&persist_sub);
    write_lightweight_submodule(
        &persist_sub,
        "abcdef0123456789abcdef0123456789abcdef01",
        false,
    );
    let persist_hints = vec!["docs".to_string(), "sub".to_string()];
    #[cfg(unix)]
    {
        let persist_sym = root.join("docs/persist_symlink");
        remove_path_any(&persist_sym);
        std::os::unix::fs::symlink("persist_regular.txt", &persist_sym).unwrap();
    }
    let _ = incremental
        .scan_incremental(root, Some(&persist_hints))
        .unwrap();
    let (final_full, _) = DirstateV2::build_full(root).unwrap();
    assert_dirstate_oracle_eq(&incremental, &final_full, "pre-persistence final sync");

    // Persistence round-trip: verify `save` + `load` preserves `version`, `scan_ts_ns`,
    // `racy_window_ns`, entry `kind`, and `merkle_hash`.
    let common_dir = TempDir::new().unwrap();
    let custom_window = incremental.clone().with_racy_window_ns(42_000_000);
    assert_eq!(custom_window.racy_window_ns, 42_000_000);
    custom_window.save(common_dir.path(), "g56-oracle").unwrap();

    let loaded = DirstateV2::load(common_dir.path(), "g56-oracle")
        .unwrap()
        .expect("saved dirstate must reload cleanly");
    assert_eq!(loaded.version, DirstateV2::FORMAT_VERSION);
    assert_eq!(loaded.scan_ts_ns, custom_window.scan_ts_ns);
    assert!(loaded.scan_ts_ns > 0);
    assert_eq!(loaded.racy_window_ns, 42_000_000);
    assert_eq!(loaded.root.merkle_hash, custom_window.root.merkle_hash);
    assert_eq!(
        loaded.flattened_entries(),
        custom_window.flattened_entries()
    );
    assert_eq!(
        loaded.flattened_entries()["docs/persist_regular.txt"].kind,
        DirstateEntryKind::Regular
    );
    assert_eq!(
        loaded.flattened_entries()["sub/persist_gitlink"].kind,
        DirstateEntryKind::Gitlink
    );
    #[cfg(unix)]
    assert_eq!(
        loaded.flattened_entries()["docs/persist_symlink"].kind,
        DirstateEntryKind::Symlink
    );
}

fn assert_snapshot_dirstate_parity(
    repo: &Repository,
    root: &Path,
    tree_oid: Oid,
    dirstate: &DirstateV2,
    expected_ignored: &[&str],
    autocrlf: bool,
    ctx: &str,
) {
    let git_flat = flatten_git_tree(repo, OidKind::Sha1, tree_oid);
    let ds_flat = dirstate.flattened_entries();
    let ignored_set: BTreeSet<&str> = expected_ignored.iter().copied().collect();

    // 1. Zero ignored files may leak into the Git snapshot tree.
    for &ign in &ignored_set {
        assert!(
            !git_flat.contains_key(ign),
            "[{ctx}] ignored file `{ign}` leaked into snapshot_working_copy tree"
        );
    }

    // 2. Every tracked Git entry MUST exist in DirstateV2 with matching kind, mode, and content.
    for (path, &(mode, oid)) in &git_flat {
        let rec = ds_flat
            .get(path)
            .unwrap_or_else(|| panic!("[{ctx}] tracked path `{path}` missing from DirstateV2"));
        let disk_path = rel_to_path(root, path);
        match mode {
            TreeMode::Gitlink => {
                assert_eq!(
                    rec.kind,
                    DirstateEntryKind::Gitlink,
                    "[{ctx}] gitlink `{path}` kind mismatch"
                );
            }
            TreeMode::Symlink => {
                assert_eq!(
                    rec.kind,
                    DirstateEntryKind::Symlink,
                    "[{ctx}] symlink `{path}` kind mismatch"
                );
                assert!(!rec.executable, "[{ctx}] symlink `{path}` must not be exec");
                let target_bytes = fs::read_link(&disk_path)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes();
                let blob = repo.get_object(&oid).unwrap().payload;
                assert_eq!(
                    blob, target_bytes,
                    "[{ctx}] symlink `{path}` blob target mismatch"
                );
            }
            TreeMode::Executable => {
                assert_eq!(
                    rec.kind,
                    DirstateEntryKind::Regular,
                    "[{ctx}] executable `{path}` kind mismatch"
                );
                assert!(rec.executable, "[{ctx}] executable `{path}` flag mismatch");
                let disk_bytes = fs::read(&disk_path).unwrap();
                assert_eq!(
                    rec.sha256,
                    sha256_hex(&disk_bytes),
                    "[{ctx}] executable `{path}` dirstate sha256 mismatch"
                );
                let blob = repo.get_object(&oid).unwrap().payload;
                let expected_blob = normalize_expected_blob(&disk_bytes, autocrlf);
                assert_eq!(
                    blob, expected_blob,
                    "[{ctx}] executable `{path}` blob mismatch"
                );
            }
            TreeMode::File => {
                assert_eq!(
                    rec.kind,
                    DirstateEntryKind::Regular,
                    "[{ctx}] regular `{path}` kind mismatch"
                );
                assert!(
                    !rec.executable,
                    "[{ctx}] regular `{path}` unexpectedly marked executable"
                );
                let disk_bytes = fs::read(&disk_path).unwrap();
                assert_eq!(
                    rec.sha256,
                    sha256_hex(&disk_bytes),
                    "[{ctx}] regular `{path}` dirstate sha256 mismatch"
                );
                let blob = repo.get_object(&oid).unwrap().payload;
                let expected_blob = normalize_expected_blob(&disk_bytes, autocrlf);
                assert_eq!(
                    blob, expected_blob,
                    "[{ctx}] regular `{path}` blob mismatch"
                );
            }
            TreeMode::Tree => unreachable!("flatten_git_tree omits intermediate Tree nodes"),
        }
    }

    // 3. Every DirstateV2 entry absent from the Git snapshot MUST be an explicitly ignored path.
    for path in ds_flat.keys() {
        if !git_flat.contains_key(path) {
            assert!(
                ignored_set.contains(path.as_str()),
                "[{ctx}] non-ignored DirstateV2 path `{path}` missing from snapshot_working_copy"
            );
        }
    }
}

fn normalize_expected_blob(disk_bytes: &[u8], autocrlf: bool) -> Vec<u8> {
    if !autocrlf || disk_bytes[..disk_bytes.len().min(8000)].contains(&0) {
        return disk_bytes.to_vec();
    }
    let mut out = Vec::with_capacity(disk_bytes.len());
    let mut i = 0;
    while i < disk_bytes.len() {
        if disk_bytes[i] == b'\r' && i + 1 < disk_bytes.len() && disk_bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(disk_bytes[i]);
            i += 1;
        }
    }
    out
}

#[test]
fn g56_dirstate_and_snapshot_working_copy_parity() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let mut repo = init_work_repo(root, true);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let policy = SnapshotPolicy {
        autocrlf: true,
        ..SnapshotPolicy::default()
    };

    // Configure `.gitignore` with wildcard, `!` negation, ignored parent dir, and anchored pattern.
    fs::write(
        root.join(".gitignore"),
        b"*.log\n!keep.log\nignored_dir/\nbuild/*.tmp\n",
    )
    .unwrap();

    // Create regular files (CRLF text, binary with CRLF+NUL, same-length racy target, ignored files).
    let same_len_path = root.join("same_len.txt");
    fs::write(root.join("README.md"), b"hello\r\nworld\r\n").unwrap();
    fs::write(root.join("data.bin"), b"\x00\x01\r\n\x02").unwrap();
    fs::write(&same_len_path, b"ALPHA-0001").unwrap();
    fs::write(root.join("keep.log"), b"negated keep log\n").unwrap();
    fs::write(root.join("drop.log"), b"ignored log\n").unwrap();
    fs::create_dir_all(root.join("ignored_dir/sub")).unwrap();
    fs::write(root.join("ignored_dir/secret.txt"), b"do not track\n").unwrap();
    fs::write(root.join("ignored_dir/sub/deep.txt"), b"deep ignored\n").unwrap();
    fs::create_dir_all(root.join("build")).unwrap();
    fs::write(root.join("build/scratch.tmp"), b"ignored tmp\n").unwrap();
    fs::write(root.join("build/keep.txt"), b"kept build artifact\n").unwrap();

    // Type-transition targets: `morph_a` (file -> dir) and `morph_b` (dir -> file).
    fs::write(root.join("morph_a"), b"file-before-dir\n").unwrap();
    fs::create_dir_all(root.join("morph_b")).unwrap();
    fs::write(root.join("morph_b/child.txt"), b"dir-before-file\n").unwrap();

    // Submodule gitlink (`deps/submod`) with real commit + internal files that must NOT recurse.
    let sub_dir = root.join("deps/submod");
    fs::create_dir_all(&sub_dir).unwrap();
    let mut sub_repo = init_work_repo(&sub_dir, false);
    let (sub_oid_1, sub_blob_1) = commit_single_file(
        &mut sub_repo,
        "internal.txt",
        b"submodule internal v1\n",
        None,
        500,
        "submod v1\n",
    );
    fs::write(sub_dir.join("internal.txt"), b"submodule internal v1\n").unwrap();

    #[cfg(unix)]
    {
        fs::create_dir_all(root.join("scripts")).unwrap();
        let run_sh = root.join("scripts/run.sh");
        fs::write(&run_sh, b"#!/bin/sh\necho v1\n").unwrap();
        set_unix_mode(&run_sh, 0o755);

        fs::create_dir_all(root.join("links")).unwrap();
        std::os::unix::fs::symlink("../README.md", root.join("links/readme_link")).unwrap();

        fs::write(root.join("morph_c"), b"file-before-symlink\n").unwrap();
    }

    // Phase 1: Initial snapshot + full dirstate build.
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        root,
        "default",
        "g56-agent",
        sig(1000),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);
    let tree1_oid = Oid::from_hex(&rep1.tree_oid).unwrap();
    // Refresh `same_len.txt`'s mtime immediately before `build_full` (AFTER `snapshot_working_copy`
    // and submodule setup) and widen the racy window to 100 ms so `orig_same_mtime` is guaranteed
    // strictly inside the racy window even under Windows NTFS 15.625 ms ticks / CI Defender latency.
    set_file_mtime(&same_len_path, SystemTime::now());
    let orig_same_mtime = fs::metadata(&same_len_path).unwrap().modified().unwrap();
    let (ds_base, _) = DirstateV2::build_full(root).unwrap();
    let mut ds = ds_base.with_racy_window_ns(100_000_000);

    let ignored_phase1 = [
        "drop.log",
        "ignored_dir/secret.txt",
        "ignored_dir/sub/deep.txt",
        "build/scratch.tmp",
    ];
    assert_snapshot_dirstate_parity(
        &repo,
        root,
        tree1_oid,
        &ds,
        &ignored_phase1,
        true,
        "phase 1 initial snapshot",
    );

    let git_flat1 = flatten_git_tree(&repo, OidKind::Sha1, tree1_oid);
    assert_eq!(
        git_flat1.get("deps/submod"),
        Some(&(TreeMode::Gitlink, sub_oid_1))
    );
    assert!(!git_flat1.keys().any(|k| k.starts_with("deps/submod/")));
    assert!(
        !ds.flattened_entries()
            .keys()
            .any(|k| k.starts_with("deps/submod/"))
    );
    assert!(
        repo.get_object(&sub_blob_1).is_err(),
        "submodule internal blob must never enter superproject ODB"
    );
    assert_eq!(
        repo.get_object(&git_flat1["README.md"].1).unwrap().payload,
        b"hello\nworld\n",
        "core.autocrlf=true must normalize CRLF text to LF"
    );
    assert_eq!(
        repo.get_object(&git_flat1["data.bin"].1).unwrap().payload,
        b"\x00\x01\r\n\x02",
        "core.autocrlf=true must preserve binary CRLF bytes untouched"
    );
    assert!(git_flat1.contains_key("keep.log"));
    assert!(git_flat1.contains_key("build/keep.txt"));

    // Phase 2: Same-tick same-length edit, type transitions, submodule advance, and Unix mode/symlink changes.
    fs::write(&same_len_path, b"OMEGA-9999").unwrap();
    set_file_mtime(&same_len_path, orig_same_mtime);

    // `file -> dir` transition on `morph_a`.
    remove_path_any(&root.join("morph_a"));
    fs::create_dir_all(root.join("morph_a")).unwrap();
    fs::write(root.join("morph_a/nested.txt"), b"now a dir\r\n").unwrap();

    // `dir -> file` transition on `morph_b`.
    remove_path_any(&root.join("morph_b"));
    fs::write(root.join("morph_b"), b"now a file\n").unwrap();

    // Advance submodule HEAD OID and edit its internal file.
    let (sub_oid_2, sub_blob_2) = commit_single_file(
        &mut sub_repo,
        "internal.txt",
        b"submodule internal v2\n",
        Some(sub_oid_1),
        501,
        "submod v2\n",
    );
    fs::write(sub_dir.join("internal.txt"), b"submodule internal v2\n").unwrap();

    // Add newly ignored files to confirm ignored leakage stays 0.
    fs::write(root.join("another.log"), b"also ignored\n").unwrap();
    fs::write(root.join("ignored_dir/extra.txt"), b"extra ignored\n").unwrap();

    let mut dirty_hints = vec![String::new(), "deps".to_string(), "ignored_dir".to_string()];

    #[cfg(unix)]
    {
        // `file -> symlink` transition on `morph_c`.
        remove_path_any(&root.join("morph_c"));
        std::os::unix::fs::symlink("keep.log", root.join("morph_c")).unwrap();

        // Flip executable script `scripts/run.sh` from 0755 to 0644 and update content.
        let run_sh = root.join("scripts/run.sh");
        fs::write(&run_sh, b"#!/bin/sh\necho v2\n").unwrap();
        set_unix_mode(&run_sh, 0o644);

        // Retarget symlink `links/readme_link`.
        let link = root.join("links/readme_link");
        remove_path_any(&link);
        std::os::unix::fs::symlink("../keep.log", &link).unwrap();

        dirty_hints.push("scripts".to_string());
        dirty_hints.push("links".to_string());
    }
    dirty_hints.sort();

    // Re-run `snapshot_working_copy`, `DirstateV2::scan_incremental`, and fresh `DirstateV2::build_full`.
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        root,
        "default",
        "g56-agent",
        sig(1001),
        &policy,
    )
    .unwrap();
    assert!(rep2.changed);
    assert_eq!(rep2.change_uid, rep1.change_uid);
    let tree2_oid = Oid::from_hex(&rep2.tree_oid).unwrap();

    let inc_rep = ds.scan_incremental(root, Some(&dirty_hints)).unwrap();
    let (full2, _) = DirstateV2::build_full(root).unwrap();
    assert_dirstate_oracle_eq(&ds, &full2, "phase 2 incremental vs build_full");

    assert!(
        inc_rep.modified.iter().any(|p| p == "same_len.txt"),
        "same-tick same-length rewrite must be detected by scan_incremental: {:?}",
        inc_rep.modified
    );
    assert!(
        inc_rep.modified.iter().any(|p| p == "deps/submod"),
        "submodule HEAD update must be detected by scan_incremental: {:?}",
        inc_rep.modified
    );

    let ignored_phase2 = [
        "drop.log",
        "another.log",
        "ignored_dir/secret.txt",
        "ignored_dir/extra.txt",
        "ignored_dir/sub/deep.txt",
        "build/scratch.tmp",
    ];
    assert_snapshot_dirstate_parity(
        &repo,
        root,
        tree2_oid,
        &ds,
        &ignored_phase2,
        true,
        "phase 2 incremental dirstate vs snapshot",
    );
    assert_snapshot_dirstate_parity(
        &repo,
        root,
        tree2_oid,
        &full2,
        &ignored_phase2,
        true,
        "phase 2 full dirstate vs snapshot",
    );

    let git_flat2 = flatten_git_tree(&repo, OidKind::Sha1, tree2_oid);
    assert_eq!(
        repo.get_object(&git_flat2["same_len.txt"].1)
            .unwrap()
            .payload,
        b"OMEGA-9999"
    );
    assert!(!git_flat2.contains_key("morph_a"));
    assert_eq!(
        repo.get_object(&git_flat2["morph_a/nested.txt"].1)
            .unwrap()
            .payload,
        b"now a dir\n"
    );
    assert!(!git_flat2.contains_key("morph_b/child.txt"));
    assert_eq!(
        repo.get_object(&git_flat2["morph_b"].1).unwrap().payload,
        b"now a file\n"
    );
    assert_eq!(
        git_flat2.get("deps/submod"),
        Some(&(TreeMode::Gitlink, sub_oid_2))
    );
    assert!(!git_flat2.keys().any(|k| k.starts_with("deps/submod/")));
    assert!(repo.get_object(&sub_blob_2).is_err());
    #[cfg(unix)]
    {
        assert_eq!(git_flat2["morph_c"].0, TreeMode::Symlink);
        assert_eq!(
            repo.get_object(&git_flat2["morph_c"].1).unwrap().payload,
            b"keep.log"
        );
        assert_eq!(git_flat2["scripts/run.sh"].0, TreeMode::File);
        assert_eq!(
            repo.get_object(&git_flat2["links/readme_link"].1)
                .unwrap()
                .payload,
            b"../keep.log"
        );
    }

    // Idempotency check: immediately re-snapshotting without disk edits produces zero phantom diffs.
    let rep3 = snapshot_working_copy(
        &mut repo,
        &kstore,
        root,
        "default",
        "g56-agent",
        sig(1002),
        &policy,
    )
    .unwrap();
    assert!(
        !rep3.changed,
        "unchanged worktree must not trigger phantom snapshot diff"
    );

    // Persist dirstate-v2 into `.git/arks/kinetic/workspaces/` and verify full sidecar integrity.
    ds.save(repo.common_dir(), "default").unwrap();
    let integrity = kstore.verify_integrity().unwrap();
    assert!(
        integrity.ok,
        "KineticStore::verify_integrity() failed: {:?}",
        integrity.findings
    );
    assert!(integrity.findings.is_empty());
    assert!(integrity.orphan_tmp_files.is_empty());
    assert!(
        integrity.checked_workspaces >= 1,
        "verify_integrity must audit persisted dirstate-v2 workspace file"
    );
}
