use super::*;
use std::fs::OpenOptions;
use std::io::Write;
use std::time::Duration;
use tempfile::TempDir;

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

fn assert_matches_full_build(root: &Path, ds: &DirstateV2) {
    let (fresh, _) = DirstateV2::build_full(root).unwrap();
    assert_eq!(
        ds.root.merkle_hash, fresh.root.merkle_hash,
        "incremental root merkle hash diverged from build_full"
    );
    assert_eq!(
        ds.flattened_entries(),
        fresh.flattened_entries(),
        "incremental flattened entries diverged from build_full"
    );
}

#[test]
fn racy_git_same_tick_same_length_rewrite_always_detected() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("racy.txt");
    fs::write(&file, b"aaaa").unwrap();
    let orig_mtime = fs::metadata(&file).unwrap().modified().unwrap();

    let (mut ds, full_rep) = DirstateV2::build_full(dir.path()).unwrap();
    assert_eq!(ds.version, DirstateV2::FORMAT_VERSION);
    assert!(ds.scan_ts_ns > 0);
    assert_eq!(full_rep.files_hashed, 1);

    // Rewrite exact same byte length and explicitly restore the original mtime.
    rewrite_same_mtime(&file, b"bbbb", orig_mtime);

    // Also match cached ctime_ns to simulate same-tick coarse ctime or non-Unix platforms
    // where ctime_ns is 0, proving the racy-git smudge window alone catches the edit.
    let disk_ct = ctime_ns(&fs::symlink_metadata(&file).unwrap());
    if let Some(rec) = ds.root.files.get_mut("racy.txt") {
        rec.ctime_ns = disk_ct;
    }

    let inc = ds
        .scan_incremental(dir.path(), Some(&[String::new()]))
        .unwrap();
    assert_eq!(inc.modified, vec!["racy.txt"]);
    assert_eq!(inc.files_hashed, 1);
    assert_eq!(
        ds.root.files.get("racy.txt").unwrap().sha256,
        sha256_hex(b"bbbb")
    );
    assert_matches_full_build(dir.path(), &ds);
}

#[test]
fn racy_git_future_mtime_and_backward_clock_always_rehash() {
    let dir = TempDir::new().unwrap();
    let settled = dir.path().join("settled.txt");
    let future = dir.path().join("future.txt");
    fs::write(&settled, b"old-content").unwrap();
    fs::write(&future, b"future-content").unwrap();

    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap();
    let ahead = SystemTime::now() + Duration::from_secs(60);
    set_file_mtime(&settled, past);
    set_file_mtime(&future, ahead);

    // Allow `settled.txt`'s Unix ctime (updated by `set_modified`) to age strictly past
    // the 10 ms test racy window before taking the baseline scan.
    std::thread::sleep(Duration::from_millis(25));

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
    ds = ds.with_racy_window_ns(10_000_000);

    // `settled.txt` hits the stat cache (0 hashes), while `future.txt` MUST re-hash.
    let rep = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(
        rep.files_hashed, 1,
        "only the future-mtime file must be re-hashed"
    );
    assert!(rep.modified.is_empty());

    // Same-length rewrite keeping the exact future mtime MUST be detected.
    let future_mtime = fs::metadata(&future).unwrap().modified().unwrap();
    rewrite_same_mtime(&future, b"FUTURE-CONTENT", future_mtime);
    let future_ct = ctime_ns(&fs::symlink_metadata(&future).unwrap());
    if let Some(rec) = ds.root.files.get_mut("future.txt") {
        rec.ctime_ns = future_ct;
    }
    let mod_rep = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(mod_rep.modified, vec!["future.txt"]);

    // Simulate a backward system-clock jump: every visited entry must be re-hashed.
    ds.scan_ts_ns = now_ns().saturating_add(60_000_000_000);
    let back_rep = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(
        back_rep.files_hashed, 2,
        "backward clock jump must re-hash all visited files"
    );
}

#[test]
fn racy_git_survives_unrelated_targeted_scan() {
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("dir_a")).unwrap();
    fs::create_dir_all(dir.path().join("dir_b")).unwrap();
    let file_a = dir.path().join("dir_a/a.txt");
    let file_b = dir.path().join("dir_b/b.txt");
    fs::write(&file_a, b"aaaa").unwrap();
    fs::write(&file_b, b"bbbb").unwrap();
    let orig_mtime_a = fs::metadata(&file_a).unwrap().modified().unwrap();

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();

    // Racily rewrite dir_a/a.txt with identical length & original mtime right after build_full.
    rewrite_same_mtime(&file_a, b"xxxx", orig_mtime_a);
    let ct_a = ctime_ns(&fs::symlink_metadata(&file_a).unwrap());
    if let Some(rec) = ds
        .root
        .subdirs
        .get_mut("dir_a")
        .and_then(|d| d.files.get_mut("a.txt"))
    {
        rec.ctime_ns = ct_a;
    }

    // Wait longer than the racy window and run a targeted scan on unrelated `dir_b`.
    std::thread::sleep(Duration::from_millis(35));
    let b_rep = ds
        .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
        .unwrap();
    assert_eq!(b_rep.dirs_inspected, 1);

    // Subsequent full scan MUST still detect the racy edit in `dir_a/a.txt`!
    let full_rep = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(full_rep.modified, vec!["dir_a/a.txt"]);
    assert_matches_full_build(dir.path(), &ds);
}

#[test]
fn settled_files_hit_stat_cache_with_zero_rehash() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("stable.txt");
    fs::write(&file, b"stable payload\n").unwrap();
    // Explicitly set mtime to wall-clock `now()` immediately before `build_full` so coarse
    // Windows NTFS write ticks (15.625 ms) never backdate the entry out of the racy window.
    set_file_mtime(&file, SystemTime::now());

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
    ds = ds.with_racy_window_ns(40_000_000); // 40 ms (> NTFS 15.625 ms tick)

    // Immediately inside the racy window, the entry must be re-hashed.
    let rep1 = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(rep1.files_hashed, 1);
    assert!(rep1.modified.is_empty());

    // Sleep past the 40 ms racy window, clear the prior in-window smudge on the first
    // post-settlement scan, and verify the settled scan hits the stat cache with zero hashes.
    std::thread::sleep(Duration::from_millis(65));
    let rep_clear = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(rep_clear.files_hashed, 1);
    assert!(rep_clear.modified.is_empty());

    let rep2 = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(rep2.files_hashed, 0);
    assert!(rep2.modified.is_empty());
}

#[cfg(unix)]
#[test]
fn unix_full_stat_identity_exec_bit_and_inode_replacement() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let script = dir.path().join("run.sh");
    fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
    let rec = ds.root.files.get("run.sh").unwrap();
    assert_eq!(rec.kind, DirstateEntryKind::Regular);
    assert!(!rec.executable);
    assert_ne!(rec.ino, 0);
    assert_ne!(rec.ctime_ns, 0);
    let merkle_before = ds.root.merkle_hash.clone();

    // Flip executable bit without changing file contents.
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let exec_rep = ds
        .scan_incremental(dir.path(), Some(&[String::new()]))
        .unwrap();
    assert_eq!(exec_rep.modified, vec!["run.sh"]);
    assert!(ds.root.files.get("run.sh").unwrap().executable);
    assert_ne!(exec_rep.root_merkle_hash, merkle_before);

    // Replace via rename with a fresh inode having the exact same size and backdated mtime.
    let orig_mtime = fs::metadata(&script).unwrap().modified().unwrap();
    let tmp = dir.path().join("run.sh.replacement");
    fs::write(&tmp, b"#!/bin/sh\necho NO\n").unwrap();
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
    set_file_mtime(&tmp, orig_mtime);
    fs::rename(&tmp, &script).unwrap();

    // Even with racy_window_ns == 0 and old scan_ts_ns, inode/ctime change catches the swap.
    ds = ds.with_racy_window_ns(0);
    let swap_rep = ds
        .scan_incremental(dir.path(), Some(&[String::new()]))
        .unwrap();
    assert_eq!(swap_rep.modified, vec!["run.sh"]);
    assert_matches_full_build(dir.path(), &ds);
}

#[cfg(unix)]
#[test]
fn symlinks_regular_dangling_and_dir_loop_never_dereferenced() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let target = dir.path().join("real.txt");
    fs::write(&target, b"target v1").unwrap();
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("sub/inside.txt"), b"inside").unwrap();

    let link_file = dir.path().join("link_file");
    let link_dangling = dir.path().join("link_dangling");
    let link_dir = dir.path().join("link_dir");
    let link_self = dir.path().join("link_self");
    symlink("real.txt", &link_file).unwrap();
    symlink("does/not/exist", &link_dangling).unwrap();
    symlink("sub", &link_dir).unwrap();
    symlink(".", &link_self).unwrap();

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
    let flat = ds.flattened_entries();
    assert_eq!(flat.len(), 6);
    assert_eq!(flat["real.txt"].kind, DirstateEntryKind::Regular);
    assert_eq!(flat["sub/inside.txt"].kind, DirstateEntryKind::Regular);
    for (name, expected_target) in [
        ("link_file", "real.txt"),
        ("link_dangling", "does/not/exist"),
        ("link_dir", "sub"),
        ("link_self", "."),
    ] {
        let rec = &flat[name];
        assert_eq!(rec.kind, DirstateEntryKind::Symlink);
        assert!(!rec.executable);
        assert_eq!(rec.size, expected_target.len() as u64);
        assert_eq!(rec.sha256, hash_symlink_target(expected_target.as_bytes()));
    }
    assert!(
        !flat.contains_key("link_dir/inside.txt"),
        "must never recurse through directory symlink"
    );
    assert!(
        !flat.contains_key("link_self/real.txt"),
        "must never recurse through cyclic self symlink"
    );

    // Editing target file must NOT mark `link_file` modified.
    fs::write(&target, b"target v2").unwrap();
    let rep1 = ds
        .scan_incremental(dir.path(), Some(&[String::new()]))
        .unwrap();
    assert_eq!(rep1.modified, vec!["real.txt"]);

    // Retargeting `link_dangling` to a same-length target MUST be detected.
    fs::remove_file(&link_dangling).unwrap();
    symlink("does/not/match", &link_dangling).unwrap();
    let rep2 = ds
        .scan_incremental(dir.path(), Some(&[String::new()]))
        .unwrap();
    assert_eq!(rep2.modified, vec!["link_dangling"]);
    assert_matches_full_build(dir.path(), &ds);
}

#[test]
fn submodule_gitlink_tracks_head_without_recursing_dir_and_gitfile() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // Submodule 1: embedded `.git/` directory.
    let sub1 = root.join("deps/sub_dir");
    fs::create_dir_all(sub1.join(".git/refs/heads")).unwrap();
    fs::write(sub1.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
    let oid_a = "1111111111111111111111111111111111111111";
    let oid_b = "2222222222222222222222222222222222222222";
    fs::write(sub1.join(".git/refs/heads/main"), format!("{oid_a}\n")).unwrap();
    fs::write(sub1.join("inner.rs"), b"fn inner() {}\n").unwrap();

    // Submodule 2: `.git` gitfile pointing to `../../.git/modules/sub_file`.
    let modules_dir = root.join(".git/modules/sub_file");
    fs::create_dir_all(&modules_dir).unwrap();
    let oid_c = "3333333333333333333333333333333333333333";
    let oid_d = "4444444444444444444444444444444444444444";
    fs::write(modules_dir.join("HEAD"), format!("{oid_c}\n")).unwrap();
    let sub2 = root.join("deps/sub_file");
    fs::create_dir_all(&sub2).unwrap();
    fs::write(sub2.join(".git"), b"gitdir: ../../.git/modules/sub_file\n").unwrap();
    fs::write(sub2.join("nested.rs"), b"fn nested() {}\n").unwrap();

    let (mut ds, _) = DirstateV2::build_full(root).unwrap();
    let flat = ds.flattened_entries();
    assert_eq!(flat.len(), 2);
    assert_eq!(flat["deps/sub_dir"].kind, DirstateEntryKind::Gitlink);
    assert_eq!(flat["deps/sub_dir"].sha256, hash_gitlink_marker(oid_a));
    assert_eq!(flat["deps/sub_file"].kind, DirstateEntryKind::Gitlink);
    assert_eq!(flat["deps/sub_file"].sha256, hash_gitlink_marker(oid_c));
    assert!(!flat.contains_key("deps/sub_dir/inner.rs"));
    assert!(!flat.contains_key("deps/sub_file/nested.rs"));

    // Editing working files inside submodules does not alter gitlink digest.
    fs::write(sub1.join("inner.rs"), b"fn changed_inner() {}\n").unwrap();
    let untouched_rep = ds
        .scan_incremental(root, Some(&["deps".to_string()]))
        .unwrap();
    assert!(untouched_rep.modified.is_empty());

    // Advance both submodule HEAD commits and scan via parent dir hint & direct submodule hint.
    fs::write(sub1.join(".git/refs/heads/main"), format!("{oid_b}\n")).unwrap();
    let move1 = ds
        .scan_incremental(root, Some(&["deps".to_string()]))
        .unwrap();
    assert_eq!(move1.modified, vec!["deps/sub_dir"]);
    assert_eq!(
        ds.flattened_entries()["deps/sub_dir"].sha256,
        hash_gitlink_marker(oid_b)
    );

    fs::write(modules_dir.join("HEAD"), format!("{oid_d}\n")).unwrap();
    let move2 = ds
        .scan_incremental(root, Some(&["deps/sub_file".to_string()]))
        .unwrap();
    assert_eq!(move2.modified, vec!["deps/sub_file"]);
    assert_eq!(
        ds.flattened_entries()["deps/sub_file"].sha256,
        hash_gitlink_marker(oid_d)
    );
    assert_matches_full_build(root, &ds);
}

#[test]
fn type_transitions_and_new_nested_subdirs_match_build_full() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    fs::write(root.join("alpha"), b"file alpha").unwrap();
    fs::create_dir_all(root.join("beta/sub")).unwrap();
    fs::write(root.join("beta/sub/deep.txt"), b"deep").unwrap();
    fs::create_dir_all(root.join("gamma")).unwrap();
    fs::write(root.join("gamma/g.txt"), b"g").unwrap();

    let (mut ds, _) = DirstateV2::build_full(root).unwrap();

    // 1. File `alpha` -> RegularDir `alpha/nested/leaf.txt` (hinted via parent `""` and `"alpha"`).
    fs::remove_file(root.join("alpha")).unwrap();
    fs::create_dir_all(root.join("alpha/nested")).unwrap();
    fs::write(root.join("alpha/nested/leaf.txt"), b"leaf").unwrap();

    // 2. RegularDir `beta` -> RegularFile `beta` (hinted via nested child `"beta/sub"`!).
    fs::remove_dir_all(root.join("beta")).unwrap();
    fs::write(root.join("beta"), b"now a file").unwrap();

    // 3. RegularDir `gamma` -> Gitlink `gamma` (hinted via `"gamma"`).
    fs::create_dir_all(root.join("gamma/.git")).unwrap();
    fs::write(
        root.join("gamma/.git/HEAD"),
        b"5555555555555555555555555555555555555555\n",
    )
    .unwrap();

    // 4. Brand-new nested subdir `delta/x/y/z.txt` under root + overlapping/Windows hints + `.git`.
    fs::create_dir_all(root.join("delta/x/y")).unwrap();
    fs::write(root.join("delta/x/y/z.txt"), b"z").unwrap();

    let hints = vec![
        ".git".to_string(),
        ".\\".to_string(),
        "alpha".to_string(),
        "alpha\\nested\\".to_string(),
        "beta/sub".to_string(),
        "gamma".to_string(),
        "delta".to_string(),
        "delta//x/y".to_string(),
    ];
    let rep = ds.scan_incremental(root, Some(&hints)).unwrap();
    assert_eq!(
        rep.added,
        vec!["alpha/nested/leaf.txt", "beta", "delta/x/y/z.txt", "gamma"]
    );
    assert_eq!(
        rep.deleted,
        vec!["alpha", "beta/sub/deep.txt", "gamma/g.txt"]
    );
    assert_matches_full_build(root, &ds);

    // 5. Gitlink `gamma` -> RegularDir `gamma/g.txt` (remove `.git` inside `gamma`).
    fs::remove_dir_all(root.join("gamma/.git")).unwrap();
    let rep2 = ds
        .scan_incremental(root, Some(&["gamma".to_string()]))
        .unwrap();
    assert_eq!(rep2.deleted, vec!["gamma"]);
    assert_eq!(rep2.added, vec!["gamma/g.txt"]);
    assert_matches_full_build(root, &ds);

    // 6. Delete `alpha/nested/leaf.txt` leaving empty `alpha/nested/` -> pruned identically.
    fs::remove_file(root.join("alpha/nested/leaf.txt")).unwrap();
    let rep3 = ds
        .scan_incremental(root, Some(&["alpha/nested".to_string()]))
        .unwrap();
    assert_eq!(rep3.deleted, vec!["alpha/nested/leaf.txt"]);
    assert_matches_full_build(root, &ds);

    // 7. File `beta` -> RegularDir `beta/child.txt` via direct hint `"beta"` (without hinting `""`).
    fs::remove_file(root.join("beta")).unwrap();
    fs::create_dir_all(root.join("beta")).unwrap();
    fs::write(root.join("beta/child.txt"), b"child").unwrap();
    let rep4 = ds
        .scan_incremental(root, Some(&["beta".to_string()]))
        .unwrap();
    assert_eq!(rep4.deleted, vec!["beta"]);
    assert_eq!(rep4.added, vec!["beta/child.txt"]);
    assert_matches_full_build(root, &ds);
}

#[cfg(unix)]
#[test]
fn dir_replaced_by_symlink_to_dir_transitions_cleanly() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("real_dir")).unwrap();
    fs::write(root.join("real_dir/r.txt"), b"r").unwrap();
    fs::create_dir_all(root.join("swap_me/inner")).unwrap();
    fs::write(root.join("swap_me/inner/old.txt"), b"old").unwrap();

    let (mut ds, _) = DirstateV2::build_full(root).unwrap();

    // Replace `swap_me/` directory with a symlink pointing to `real_dir`!
    fs::remove_dir_all(root.join("swap_me")).unwrap();
    symlink("real_dir", root.join("swap_me")).unwrap();

    // Hint passes through old nested path `swap_me/inner` — must NOT follow the symlink!
    let rep = ds
        .scan_incremental(root, Some(&["swap_me/inner".to_string()]))
        .unwrap();
    assert_eq!(rep.deleted, vec!["swap_me/inner/old.txt"]);
    assert_eq!(rep.added, vec!["swap_me"]);
    assert_eq!(
        ds.flattened_entries()["swap_me"].kind,
        DirstateEntryKind::Symlink
    );
    assert_matches_full_build(root, &ds);

    // Transition symlink `swap_me` -> regular file `swap_me`.
    fs::remove_file(root.join("swap_me")).unwrap();
    fs::write(root.join("swap_me"), b"plain").unwrap();
    let rep2 = ds
        .scan_incremental(root, Some(&["swap_me".to_string()]))
        .unwrap();
    assert_eq!(rep2.modified, vec!["swap_me"]);
    assert_eq!(
        ds.flattened_entries()["swap_me"].kind,
        DirstateEntryKind::Regular
    );
    assert_matches_full_build(root, &ds);
}

#[test]
fn legacy_v2_json_upgrades_and_future_version_rejected_fail_closed() {
    let dir = TempDir::new().unwrap();
    let wt = dir.path().join("wt");
    let git_dir = dir.path().join("git");
    fs::create_dir_all(&wt).unwrap();
    fs::write(wt.join("hello.txt"), b"hello").unwrap();

    // Write a legacy v2 JSON missing `scan_ts_ns`, `racy_window_ns`, `ctime_ns`, `ino`, `dev`, `kind`.
    ensure_kinetic_layout(&git_dir).unwrap();
    let legacy_json = serde_json::json!({
        "version": 2,
        "root": {
            "dir_mtime_ns": 1,
            "merkle_hash": "0".repeat(64),
            "files": {
                "hello.txt": {
                    "size": 5,
                    "mtime_ns": 1,
                    "sha256": sha256_hex(b"hello"),
                    "executable": false
                }
            },
            "subdirs": {}
        }
    });
    fs::write(
        workspaces_dir(&git_dir).join("default.dirstate.json"),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let mut loaded = DirstateV2::load(&git_dir, "default").unwrap().unwrap();
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.racy_window_ns, DirstateV2::DEFAULT_RACY_WINDOW_NS);
    assert_eq!(
        loaded.root.files["hello.txt"].kind,
        DirstateEntryKind::Regular
    );

    let rep = loaded.scan_incremental(&wt, None).unwrap();
    assert_eq!(loaded.version, DirstateV2::FORMAT_VERSION);
    assert!(loaded.scan_ts_ns > 0);
    assert_eq!(rep.files_hashed, 1);
    assert!(rep.modified.is_empty());
    assert_matches_full_build(&wt, &loaded);

    // Reject unsupported future schema version fail-closed.
    let future_json = serde_json::json!({
        "version": 99,
        "root": {
            "dir_mtime_ns": 0,
            "merkle_hash": "",
            "files": {},
            "subdirs": {}
        }
    });
    fs::write(
        workspaces_dir(&git_dir).join("future.dirstate.json"),
        serde_json::to_vec(&future_json).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        DirstateV2::load(&git_dir, "future"),
        Err(KineticError::InvalidFormat(_))
    ));
}

#[test]
fn targeted_scan_after_backward_clock_or_legacy_v2_preserves_rehash_for_unvisited_dirs() {
    // Part 1: Backward clock jump before an unrelated targeted scan on `dir_b`.
    let dir = TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("dir_a")).unwrap();
    fs::create_dir_all(dir.path().join("dir_b")).unwrap();
    let file_a = dir.path().join("dir_a/a.txt");
    let file_b = dir.path().join("dir_b/b.txt");
    fs::write(&file_a, b"aaaa").unwrap();
    fs::write(&file_b, b"bbbb").unwrap();

    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap();
    set_file_mtime(&file_a, past);
    set_file_mtime(&file_b, past);
    let orig_mtime_a = fs::metadata(&file_a).unwrap().modified().unwrap();

    let (mut ds, _) = DirstateV2::build_full(dir.path()).unwrap();
    ds = ds.with_racy_window_ns(10_000_000); // 10 ms

    // Rewrite `dir_a/a.txt` with identical length and mtime, syncing cached ctime so only
    // global watermark invalidation (`scan_ts_ns == 0`) forces re-hashing once settled.
    rewrite_same_mtime(&file_a, b"xxxx", orig_mtime_a);
    let ct_a = ctime_ns(&fs::symlink_metadata(&file_a).unwrap());
    if let Some(rec) = ds
        .root
        .subdirs
        .get_mut("dir_a")
        .and_then(|d| d.files.get_mut("a.txt"))
    {
        rec.ctime_ns = ct_a;
    }
    std::thread::sleep(Duration::from_millis(25));

    // Simulate a backward system-clock jump followed by an unrelated targeted scan on `dir_b`.
    ds.scan_ts_ns = now_ns().saturating_add(60_000_000_000);
    let b_rep = ds
        .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
        .unwrap();
    assert_eq!(b_rep.dirs_inspected, 1);
    assert_eq!(
        ds.scan_ts_ns, 0,
        "backward clock jump during targeted scan must invalidate global watermark to 0"
    );

    // Another targeted scan while `scan_ts_ns == 0` must leave `scan_ts_ns == 0`.
    let _ = ds
        .scan_incremental(dir.path(), Some(&["dir_b".to_string()]))
        .unwrap();
    assert_eq!(
        ds.scan_ts_ns, 0,
        "targeted scan must keep scan_ts_ns == 0 until a full scan completes"
    );

    // Subsequent full scan MUST still catch the same-length, same-mtime edit in `dir_a/a.txt`.
    let full_rep = ds.scan_incremental(dir.path(), None).unwrap();
    assert_eq!(full_rep.modified, vec!["dir_a/a.txt"]);
    assert!(ds.scan_ts_ns > 0);
    assert_matches_full_build(dir.path(), &ds);

    // Part 2: Legacy v2 load followed by an unrelated targeted scan on `dir_b`.
    let legacy_dir = TempDir::new().unwrap();
    let wt = legacy_dir.path().join("wt");
    let git_dir = legacy_dir.path().join("git");
    fs::create_dir_all(wt.join("dir_a")).unwrap();
    fs::create_dir_all(wt.join("dir_b")).unwrap();
    let leg_a = wt.join("dir_a/a.txt");
    let leg_b = wt.join("dir_b/b.txt");
    fs::write(&leg_a, b"aaaa").unwrap();
    fs::write(&leg_b, b"bbbb").unwrap();
    set_file_mtime(&leg_a, past);
    set_file_mtime(&leg_b, past);
    let leg_meta_a = fs::metadata(&leg_a).unwrap();
    let leg_mtime_a = leg_meta_a.modified().unwrap();
    let leg_mt_ns_a = u64::try_from(mtime_ns(&leg_meta_a)).unwrap();
    let leg_mt_ns_b = u64::try_from(mtime_ns(&fs::metadata(&leg_b).unwrap())).unwrap();

    ensure_kinetic_layout(&git_dir).unwrap();
    let legacy_json = serde_json::json!({
        "version": 2,
        "root": {
            "dir_mtime_ns": 1,
            "merkle_hash": "0".repeat(64),
            "files": {},
            "subdirs": {
                "dir_a": {
                    "dir_mtime_ns": 1,
                    "merkle_hash": "0".repeat(64),
                    "files": {
                        "a.txt": {
                            "size": 4,
                            "mtime_ns": leg_mt_ns_a,
                            "sha256": sha256_hex(b"aaaa"),
                            "executable": false
                        }
                    },
                    "subdirs": {}
                },
                "dir_b": {
                    "dir_mtime_ns": 1,
                    "merkle_hash": "0".repeat(64),
                    "files": {
                        "b.txt": {
                            "size": 4,
                            "mtime_ns": leg_mt_ns_b,
                            "sha256": sha256_hex(b"bbbb"),
                            "executable": false
                        }
                    },
                    "subdirs": {}
                }
            }
        }
    });
    fs::write(
        workspaces_dir(&git_dir).join("legacy.dirstate.json"),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let mut loaded = DirstateV2::load(&git_dir, "legacy").unwrap().unwrap();
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.scan_ts_ns, 0);

    rewrite_same_mtime(&leg_a, b"zzzz", leg_mtime_a);

    let leg_b_rep = loaded
        .scan_incremental(&wt, Some(&["dir_b".to_string()]))
        .unwrap();
    assert_eq!(leg_b_rep.dirs_inspected, 1);
    assert_eq!(
        loaded.version, 2,
        "targeted scan must keep legacy version unchanged until a full scan upgrades the tree"
    );
    assert_eq!(
        loaded.scan_ts_ns, 0,
        "targeted scan on legacy v2 must keep scan_ts_ns == 0"
    );

    let leg_full_rep = loaded.scan_incremental(&wt, None).unwrap();
    assert_eq!(loaded.version, DirstateV2::FORMAT_VERSION);
    assert!(loaded.scan_ts_ns > 0);
    assert_eq!(leg_full_rep.modified, vec!["dir_a/a.txt"]);
    assert_matches_full_build(&wt, &loaded);
}

#[test]
fn join_rel_normalized_splits_separators_and_guards_parent_traversal() {
    let base = Path::new("/repo/.git/worktrees/wt1");
    assert_eq!(
        join_rel_normalized(base, ""),
        PathBuf::from("/repo/.git/worktrees/wt1")
    );
    assert_eq!(
        join_rel_normalized(base, "."),
        PathBuf::from("/repo/.git/worktrees/wt1")
    );
    assert_eq!(
        join_rel_normalized(base, "refs/heads/main"),
        base.join("refs").join("heads").join("main")
    );
    assert_eq!(
        join_rel_normalized(base, r"refs\heads\./main"),
        base.join("refs").join("heads").join("main")
    );
    assert_eq!(
        join_rel_normalized(base, "../.."),
        PathBuf::from("/repo/.git")
    );
    assert_eq!(
        join_rel_normalized(base, r"..\..\objects\pack"),
        PathBuf::from("/repo/.git").join("objects").join("pack")
    );
    assert_eq!(
        join_rel_normalized(Path::new("/repo"), "../../../../etc"),
        PathBuf::from("/etc")
    );
    assert_eq!(
        join_rel_normalized(Path::new("sub"), "../../common"),
        PathBuf::from("..").join("common")
    );

    #[cfg(windows)]
    {
        use std::ffi::OsStr;

        let verbatim = Path::new(r"\\?\C:\repo\.git\worktrees\wt1");
        assert_eq!(
            join_rel_normalized(verbatim, "../..").as_os_str(),
            OsStr::new(r"\\?\C:\repo\.git")
        );
        assert_eq!(
            join_rel_normalized(verbatim, "refs/heads/main").as_os_str(),
            OsStr::new(r"\\?\C:\repo\.git\worktrees\wt1\refs\heads\main")
        );
        assert_eq!(
            join_rel_normalized(Path::new(r"\\?\C:\repo"), "../../../../etc").as_os_str(),
            OsStr::new(r"\\?\C:\etc")
        );
    }

    // Verify lightweight submodule HEAD resolution across a relative `commondir` (`../..`).
    let dir = TempDir::new().unwrap();
    let common_git = dir.path().join("common_git");
    let wt_git = common_git.join("worktrees").join("sub_wt");
    fs::create_dir_all(common_git.join("refs").join("heads")).unwrap();
    fs::create_dir_all(&wt_git).unwrap();
    let oid = "6666666666666666666666666666666666666666";
    fs::write(
        common_git.join("refs").join("heads").join("main"),
        format!("{oid}\n"),
    )
    .unwrap();
    fs::write(wt_git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(wt_git.join("commondir"), b"../..\n").unwrap();
    assert_eq!(resolve_head_lightweight(&wt_git).as_deref(), Some(oid));
}

#[test]
fn dirstate_v2_normalizes_windows_symlink_targets() {
    let expected = hash_symlink_target(b"../../skills");
    let norm = crate::atomic::normalize_windows_symlink_target(r"..\..\skills");
    assert_eq!(norm, "../../skills");
    assert_eq!(hash_symlink_target(norm.as_bytes()), expected);

    let abs_norm = crate::atomic::normalize_windows_symlink_target(r"\\?\C:\workspace\skills");
    assert_eq!(abs_norm, "C:/workspace/skills");

    #[cfg(windows)]
    {
        assert_eq!(
            symlink_target_bytes(Path::new(r"..\..\skills")),
            b"../../skills"
        );
        assert_eq!(
            symlink_target_bytes(Path::new(r"\\?\C:\workspace\skills")),
            b"C:/workspace/skills"
        );

        let dir = TempDir::new().unwrap();
        let link = dir.path().join("sym");
        if std::os::windows::fs::symlink_file(r"..\..\skills", &link).is_ok() {
            let (ds, _) = DirstateV2::build_full(dir.path()).unwrap();
            let rec = ds.root.files.get("sym").expect("symlink entry");
            assert_eq!(rec.kind, DirstateEntryKind::Symlink);
            assert_eq!(rec.size, 12);
            assert_eq!(rec.sha256, expected);
        }
    }
}
