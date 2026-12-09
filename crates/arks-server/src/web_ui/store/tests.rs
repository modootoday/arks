use super::*;
use tempfile::TempDir;

#[test]
fn corrupt_store_json_fails_closed_and_refuses_overwrite() {
    let dir = TempDir::new().unwrap();
    let path = store_path(dir.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let corrupt_payload = b"{not valid json!!!";
    fs::write(&path, corrupt_payload).unwrap();

    let loaded = ForgeStore::load_shared(dir.path());
    assert!(loaded.corrupt, "corrupt JSON must mark ForgeStore::corrupt");

    let tx = ForgeStore::lock_mut(dir.path());
    assert!(tx.corrupt);
    let commit_err = tx.commit().unwrap_err();
    assert_eq!(commit_err.kind(), std::io::ErrorKind::InvalidData);

    let update_err = ForgeStore::update(dir.path(), |s| {
        s.create_issue("nope".into(), "".into(), "alice".into(), vec![], None);
    })
    .unwrap_err();
    assert_eq!(update_err.kind(), std::io::ErrorKind::InvalidData);

    // Original corrupted bytes must remain untouched for operator inspection/recovery.
    assert_eq!(fs::read(&path).unwrap(), corrupt_payload);
}

#[test]
fn store_tx_holds_and_releases_sibling_lockfile_and_reclaims_stale() {
    let dir = TempDir::new().unwrap();
    let lock_path = store_lock_path(dir.path());
    {
        let mut tx = ForgeStore::lock_mut(dir.path());
        assert!(
            lock_path.is_file(),
            "store.json.lock must exist while ForgeStoreTx is held"
        );
        tx.create_issue("locked".into(), "".into(), "alice".into(), vec![], None);
        tx.commit().unwrap();
    }
    assert!(
        !lock_path.exists(),
        "store.json.lock must be removed after ForgeStoreTx commit"
    );

    // Pre-seed a stale lockfile and verify immediate reclaim with short stale window.
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    fs::write(&lock_path, b"pid=999999\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(15));
    let fl = acquire_store_file_lock_with(
        &lock_path,
        std::time::Duration::from_millis(5),
        std::time::Duration::from_secs(2),
    )
    .expect("stale lockfile must be reclaimed");
    assert!(lock_path.is_file());
    drop(fl);
    assert!(!lock_path.exists());
}

#[test]
fn store_tx_startup_gc_sweeps_dead_pid_lockfile_and_preserves_live_pid() {
    let dir = TempDir::new().unwrap();
    let fdir = forge_dir(dir.path());
    fs::create_dir_all(&fdir).unwrap();
    let lock_path = fdir.join("store.json.lock");

    // Live PID lockfile must NOT be swept.
    fs::write(&lock_path, format!("pid={}\n", 424_242)).unwrap();
    assert_eq!(
        sweep_stale_temps_in_dir_with(&fdir, |pid, _| pid == 424_242),
        0
    );
    assert!(lock_path.is_file());

    // Dead PID lockfile MUST be swept immediately by startup GC.
    fs::write(&lock_path, b"pid=999999999\n").unwrap();
    assert_eq!(
        sweep_stale_temps_in_dir_with(&fdir, |pid, _| pid == 424_242),
        1
    );
    assert!(!lock_path.exists());

    // Canonical `arks/locks/ref-gate.lock` dead PID is swept while live PID is preserved.
    let ref_lock = dir.path().join("arks").join("locks").join("ref-gate.lock");
    fs::create_dir_all(ref_lock.parent().unwrap()).unwrap();
    fs::write(&ref_lock, format!("pid={}\n", 424_242)).unwrap();
    assert_eq!(
        sweep_stale_ref_gate_lock(dir.path(), |pid, _| pid == 424_242),
        0
    );
    assert!(ref_lock.is_file());
    fs::write(&ref_lock, b"pid=999999999\n").unwrap();
    assert_eq!(
        sweep_stale_ref_gate_lock(dir.path(), |pid, _| pid == 424_242),
        1
    );
    assert!(!ref_lock.exists());

    // On Linux (/proc), acquire_store_file_lock_with must reclaim dead PID even under a long stale window.
    #[cfg(target_os = "linux")]
    {
        fs::write(&lock_path, b"pid=999999999\n").unwrap();
        let fl = acquire_store_file_lock_with(
            &lock_path,
            std::time::Duration::from_secs(300),
            std::time::Duration::from_secs(2),
        )
        .expect("dead-PID store.json.lock must be reclaimed immediately");
        drop(fl);
        assert!(!lock_path.exists());
    }
}

#[test]
fn canonical_forge_dir_writes_under_arks_forge_and_reads_v1_legacy_fallback() {
    // 1. Fresh repository uses canonical `arks/forge/store.json` without creating `arks-forge/`.
    let fresh = TempDir::new().unwrap();
    assert_eq!(
        forge_dir(fresh.path()),
        fresh.path().join("arks").join("forge")
    );
    assert_eq!(
        resolve_forge_dir_for_read(fresh.path()),
        fresh.path().join("arks").join("forge")
    );
    assert_eq!(
        server_leases_dir(fresh.path()),
        fresh.path().join("arks").join("leases").join("server")
    );
    assert_eq!(
        legacy_server_leases_dir(fresh.path()),
        fresh.path().join("arks-leases")
    );

    ForgeStore::update(fresh.path(), |s| {
        s.create_issue(
            "canonical".into(),
            "body".into(),
            "alice".into(),
            vec![],
            None,
        );
    })
    .unwrap();
    assert!(fresh.path().join("arks/forge/store.json").is_file());
    assert!(!fresh.path().join("arks-forge").exists());
    let loaded_fresh = ForgeStore::load_shared(fresh.path());
    assert_eq!(loaded_fresh.issues.len(), 1);
    assert_eq!(loaded_fresh.issues[0].title, "canonical");

    // 2. Existing GA v1.x repository with `arks-forge/store.json` seamlessly loads and updates
    //    without splitting state across two store files.
    let legacy = TempDir::new().unwrap();
    let legacy_dir = legacy.path().join("arks-forge");
    fs::create_dir_all(&legacy_dir).unwrap();
    let mut seed = ForgeStore::default();
    seed.create_issue(
        "v1-issue".into(),
        "from v1.3".into(),
        "bob".into(),
        vec![],
        None,
    );
    fs::write(
        legacy_dir.join("store.json"),
        serde_json::to_vec_pretty(&seed).unwrap(),
    )
    .unwrap();

    assert_eq!(resolve_forge_dir_for_read(legacy.path()), legacy_dir);
    assert_eq!(active_forge_dir(legacy.path()), legacy_dir);
    let loaded_legacy = ForgeStore::load_shared(legacy.path());
    assert_eq!(loaded_legacy.issues.len(), 1);
    assert_eq!(loaded_legacy.issues[0].title, "v1-issue");

    ForgeStore::update(legacy.path(), |s| {
        s.create_issue(
            "v2-added".into(),
            "no split".into(),
            "alice".into(),
            vec![],
            None,
        );
    })
    .unwrap();
    assert!(!legacy.path().join("arks/forge/store.json").exists());
    let reloaded = ForgeStore::load_shared(legacy.path());
    assert_eq!(reloaded.issues.len(), 2);
    assert_eq!(reloaded.issues[1].title, "v2-added");

    // 3. Once canonical `arks/forge/` exists, `resolve_forge_dir_for_read` prefers canonical.
    fs::create_dir_all(forge_dir(legacy.path())).unwrap();
    assert_eq!(
        resolve_forge_dir_for_read(legacy.path()),
        forge_dir(legacy.path())
    );
}

#[test]
fn schema_version_migrates_v0_and_fails_closed_on_future_version() {
    let dir = tempfile::TempDir::new().unwrap();
    let forge_dir = dir.path().join("arks-forge");
    fs::create_dir_all(&forge_dir).unwrap();
    let path = forge_dir.join("store.json");

    // Legacy v0 store without schema_version field.
    fs::write(&path, r#"{"next_id":0,"issues":[]}"#).unwrap();
    let loaded = ForgeStore::load_shared(dir.path());
    assert!(!loaded.corrupt);
    assert_eq!(loaded.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(loaded.next_id, 1);
    let bak = forge_dir.join("store.json.pre-migrate-v0.bak");
    assert!(bak.is_file(), "pre-migration backup must be written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&bak).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // Saving stamps schema_version = CURRENT_SCHEMA_VERSION.
    ForgeStore::update(dir.path(), |s| {
        s.create_issue(
            "Migrated".into(),
            "ok".into(),
            "alice".into(),
            Vec::new(),
            None,
        );
    })
    .unwrap();
    let saved_raw = fs::read_to_string(&path).unwrap();
    assert!(saved_raw.contains(&format!("\"schema_version\": {CURRENT_SCHEMA_VERSION}")));

    // Future schema_version must fail closed and refuse mutations without touching disk.
    let future_json = format!(
        r#"{{"schema_version":{},"next_id":1,"issues":[]}}"#,
        CURRENT_SCHEMA_VERSION + 99
    );
    let dir2 = tempfile::TempDir::new().unwrap();
    let forge_dir2 = dir2.path().join("arks-forge");
    fs::create_dir_all(&forge_dir2).unwrap();
    let path2 = forge_dir2.join("store.json");
    fs::write(&path2, &future_json).unwrap();

    let future_loaded = ForgeStore::load_shared(dir2.path());
    assert!(
        future_loaded.corrupt,
        "future schema_version must fail closed"
    );
    let err = ForgeStore::update(dir2.path(), |s| {
        s.create_issue(
            "Should fail".into(),
            "".into(),
            "bob".into(),
            Vec::new(),
            None,
        );
    })
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        fs::read_to_string(&path2).unwrap(),
        future_json,
        "fail-closed must not overwrite future store.json"
    );
}
