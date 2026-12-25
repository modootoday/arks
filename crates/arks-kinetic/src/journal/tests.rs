use super::gc::{GcLockGuard, quarantine_for_gc, restore_quarantined_file};
use super::*;
use crate::atomic::write_content_addressed;
use crate::format::{kinetic_root, list_object_files, sharded_object_path};
use tempfile::TempDir;

#[test]
fn open_readonly_creates_zero_directories_or_files() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open_readonly(dir.path()).unwrap();
    assert!(journal.head_op_ids().unwrap().is_empty());
    assert!(journal.op_log(0).unwrap().is_empty());
    assert!(journal.collect_retained_commit_oids().unwrap().is_empty());
    assert!(!kinetic_root(dir.path()).exists());
}

/// The names of `ops`, given as name, time and parents, in the order of the log.
fn log_order(ops: &[(&str, u64, &[&str])]) -> String {
    let op = |&(id, timestamp_ms, parents): &(&str, u64, &[&str])| Operation {
        op_id: id.into(),
        parent_ops: parents.iter().map(|p| p.to_string()).collect(),
        view_id: String::new(),
        timestamp_ms,
        actor: String::new(),
        workspace_id: String::new(),
        command: Vec::new(),
        description: String::new(),
        is_checkpoint: false,
    };
    let sorted = children_first(ops.iter().map(op).collect());
    sorted.iter().map(|op| op.op_id.as_str()).collect()
}

#[test]
fn the_log_names_an_operation_before_its_parents() {
    // The same millisecond, with names in either order.
    assert_eq!(log_order(&[("a", 5, &[]), ("b", 5, &["a"])]), "ba");
    assert_eq!(log_order(&[("b", 5, &[]), ("a", 5, &["b"])]), "ab");
    // A clock that was set back.
    assert_eq!(
        log_order(&[("a", 9, &[]), ("b", 3, &["a"]), ("c", 4, &["b"])]),
        "cba"
    );
    // Two heads: by time, as long as no parent comes first.
    let fork: &[(&str, u64, &[&str])] = &[
        ("a", 1, &[]),
        ("b", 2, &["a"]),
        ("c", 4, &["a"]),
        ("d", 3, &["b"]),
    ];
    assert_eq!(log_order(fork), "cdba");
    // A merge, a parent named twice, and one that is no longer stored.
    let merge: &[(&str, u64, &[&str])] = &[
        ("a", 7, &["gone"]),
        ("b", 7, &["a", "a"]),
        ("c", 7, &["a"]),
        ("d", 7, &["b", "c"]),
    ];
    assert_eq!(log_order(merge), "dcba");
}

#[test]
fn gc_journal_preserves_immutable_op_json_and_retains_skewed_heads() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut prev: Vec<String> = Vec::new();
    let mut chain = Vec::new();
    for i in 0..8usize {
        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        let op = journal
            .commit_op(
                prev,
                &v,
                "tester",
                "default",
                vec!["arks".into(), "commit".into()],
                format!("step {i}"),
            )
            .unwrap();
        prev = vec![op.op_id.clone()];
        chain.push(op);
    }

    // Inject a legacy-flat concurrent head with heavily skewed old wall-clock timestamp (ts = 1).
    let skewed_view = RepoView {
        head_oid: Some(format!("{:040x}", 999)),
        ..RepoView::default()
    };
    let view_bytes = serde_json::to_vec(&skewed_view).unwrap();
    let view_id = sha256_hex(&view_bytes);
    write_content_addressed(
        &journal_views_dir(dir.path()),
        &view_id,
        "json",
        &view_bytes,
    )
    .unwrap();
    let skewed_body = OperationBody {
        parent_ops: vec![chain[0].op_id.clone()],
        view_id: view_id.clone(),
        timestamp_ms: 1,
        actor: "skewed".into(),
        workspace_id: "ws-skew".into(),
        command: vec!["arks".into(), "commit".into()],
        description: "clock-skewed head".into(),
        is_checkpoint: false,
    };
    let skewed_op_id = sha256_hex(&serde_json::to_vec(&skewed_body).unwrap());
    let skewed_op = Operation {
        op_id: skewed_op_id.clone(),
        parent_ops: skewed_body.parent_ops,
        view_id,
        timestamp_ms: skewed_body.timestamp_ms,
        actor: skewed_body.actor,
        workspace_id: skewed_body.workspace_id,
        command: skewed_body.command,
        description: skewed_body.description,
        is_checkpoint: false,
    };
    let skewed_bytes = serde_json::to_vec(&skewed_op).unwrap();
    write_content_addressed(
        &journal_ops_dir(dir.path()),
        &skewed_op_id,
        "json",
        &skewed_bytes,
    )
    .unwrap();
    write_atomic(
        &journal_heads_dir(dir.path()).join(&skewed_op_id),
        format!("{skewed_op_id}\n").as_bytes(),
    )
    .unwrap();

    // Snapshot exact raw bytes of every op before GC to assert zero in-place mutation.
    let ops_dir = journal_ops_dir(dir.path());
    let mut before_bytes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for op in chain.iter().chain(std::iter::once(&skewed_op)) {
        let p = resolve_object_path(&ops_dir, &op.op_id, "json").unwrap();
        before_bytes.insert(op.op_id.clone(), fs::read(p).unwrap());
    }

    let report = journal.gc_journal(3).unwrap();
    assert_eq!(report.retained_ops, 3);
    assert!(report.pruned_ops >= 5);
    assert!(report.checkpoint_op_id.is_some());
    assert!(!journal_dir(dir.path()).join("gc.lock").exists());

    // Skewed active head MUST still exist and be loadable!
    assert!(journal.load_op(&skewed_op_id).is_ok());
    assert_eq!(journal.head_op_ids().unwrap().len(), 2);

    // Every surviving op file (sharded or legacy flat) must remain byte-for-byte identical.
    for (stem, path) in list_object_files(&ops_dir, "json").unwrap() {
        let after = fs::read(path).unwrap();
        assert_eq!(
            before_bytes.get(&stem).map(Vec::as_slice),
            Some(after.as_slice()),
            "gc_journal mutated op file {stem} in place!"
        );
    }

    // `op_log` must gracefully stop at pruned parent boundaries.
    let log = journal.op_log(0).unwrap();
    assert_eq!(log.len(), 3);
}

#[test]
fn collect_retained_commit_oids_scans_all_view_fields() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let o_head = format!("{:040x}", 1);
    let o_ref = format!("{:040x}", 2);
    let o_conf_a = format!("{:040x}", 3);
    let o_conf_b = format!("{:040x}", 4);
    let o_ws = format!("{:040x}", 5);
    let o_vis = format!("{:040x}", 6);
    let o_chg = format!("{:040x}", 7);

    let mut view = RepoView {
        head_oid: Some(o_head.clone()),
        ..RepoView::default()
    };
    view.refs
        .insert("refs/heads/main".into(), RefState::resolved(o_ref.clone()));
    view.refs.insert(
        "refs/heads/conf".into(),
        RefState::Conflicted(vec![o_conf_a.clone(), o_conf_b.clone()]),
    );
    view.workspaces.insert(
        "ws1".into(),
        WorkspaceView {
            workspace_id: "ws1".into(),
            commit_oid: o_ws.clone(),
            change_uid: None,
        },
    );
    view.visible_heads.insert(o_vis.clone());
    view.change_index
        .insert("00000000000000000000000001".into(), vec![o_chg.clone()]);

    journal
        .commit_op(vec![], &view, "tester", "default", vec![], "seed")
        .unwrap();

    let retained = journal.collect_retained_commit_oids().unwrap();
    for expected in [&o_head, &o_ref, &o_conf_a, &o_conf_b, &o_ws, &o_vis, &o_chg] {
        assert!(retained.contains(expected), "missing {expected}");
    }
}

#[test]
fn load_view_and_load_op_fail_closed_on_bitflip_and_id_mismatch() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut view = RepoView::default();
    view.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved("0000000000000000000000000000000000000001"),
    );
    let op = journal
        .commit_op(vec![], &view, "tester", "default", vec![], "seed")
        .unwrap();

    // Bitflip inside sharded view JSON while keeping valid JSON syntax -> must fail SHA-256 check.
    let view_path =
        resolve_object_path(&journal_views_dir(dir.path()), &op.view_id, "json").unwrap();
    assert_eq!(
        view_path,
        sharded_object_path(&journal_views_dir(dir.path()), &op.view_id, "json").unwrap()
    );
    let orig_view = fs::read_to_string(&view_path).unwrap();
    let flipped_view = orig_view.replacen(
        "0000000000000000000000000000000000000001",
        "0000000000000000000000000000000000000002",
        1,
    );
    assert_ne!(orig_view, flipped_view);
    fs::write(&view_path, flipped_view.as_bytes()).unwrap();
    assert!(matches!(
        journal.load_view(&op.view_id),
        Err(KineticError::InvalidFormat(_))
    ));
    fs::write(&view_path, orig_view.as_bytes()).unwrap();
    assert!(journal.load_view(&op.view_id).is_ok());

    // Bitflip inside sharded op JSON while keeping valid JSON syntax -> must fail body SHA-256 check.
    let op_path = resolve_object_path(&journal_ops_dir(dir.path()), &op.op_id, "json").unwrap();
    assert_eq!(
        op_path,
        sharded_object_path(&journal_ops_dir(dir.path()), &op.op_id, "json").unwrap()
    );
    let orig_op = fs::read_to_string(&op_path).unwrap();
    let flipped_op = orig_op.replacen("\"seed\"", "\"tampered\"", 1);
    assert_ne!(orig_op, flipped_op);
    fs::write(&op_path, flipped_op.as_bytes()).unwrap();
    assert!(matches!(
        journal.load_op(&op.op_id),
        Err(KineticError::InvalidOp(_))
    ));

    // Embedded op_id mismatch against filename stem -> must fail closed.
    let mut forged = op.clone();
    forged.op_id = "f".repeat(64);
    fs::write(&op_path, serde_json::to_vec(&forged).unwrap()).unwrap();
    assert!(matches!(
        journal.load_op(&op.op_id),
        Err(KineticError::InvalidOp(_))
    ));
}

#[test]
fn writer_pin_protects_stalled_writer_across_gc_and_reclaims_dead_pin() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut prev = Vec::new();
    let mut chain = Vec::new();
    for i in 0..6usize {
        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        let op = journal
            .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
            .unwrap();
        prev = vec![op.op_id.clone()];
        chain.push(op);
    }

    // Simulate a stalled writer that has pinned parent `chain[1]`, computed & written
    // its view and op, and has not yet published `heads/<op_inflight>`.
    let inflight_view = RepoView {
        head_oid: Some(format!("{:040x}", 777)),
        ..RepoView::default()
    };
    let inflight_view_bytes = serde_json::to_vec(&inflight_view).unwrap();
    let inflight_view_id = sha256_hex(&inflight_view_bytes);
    let inflight_body = OperationBody {
        parent_ops: vec![chain[1].op_id.clone()],
        view_id: inflight_view_id.clone(),
        timestamp_ms: now_ms(),
        actor: "stalled".into(),
        workspace_id: "ws-stalled".into(),
        command: vec!["arks".into(), "commit".into()],
        description: "stalled writer".into(),
        is_checkpoint: false,
    };
    let inflight_op_id = sha256_hex(&serde_json::to_vec(&inflight_body).unwrap());
    let inflight_op = Operation {
        op_id: inflight_op_id.clone(),
        parent_ops: inflight_body.parent_ops,
        view_id: inflight_view_id.clone(),
        timestamp_ms: inflight_body.timestamp_ms,
        actor: inflight_body.actor,
        workspace_id: inflight_body.workspace_id,
        command: inflight_body.command,
        description: inflight_body.description,
        is_checkpoint: false,
    };

    let mut pin = journal
        .pin_writer(vec![chain[1].op_id.clone()], None, None)
        .unwrap();
    pin.update_view(inflight_view_id.clone()).unwrap();
    pin.update_op(inflight_op_id.clone()).unwrap();
    let pin_path = pin.path().to_path_buf();
    assert!(pin_path.is_file());

    write_content_addressed(
        &journal_views_dir(dir.path()),
        &inflight_view_id,
        "json",
        &inflight_view_bytes,
    )
    .unwrap();
    write_content_addressed(
        &journal_ops_dir(dir.path()),
        &inflight_op_id,
        "json",
        &serde_json::to_vec(&inflight_op).unwrap(),
    )
    .unwrap();

    let report = journal.gc_journal(1).unwrap();
    assert!(report.pruned_ops >= 3);
    assert!(journal.load_at_op(&chain[5].op_id).is_ok());
    assert!(journal.load_at_op(&chain[1].op_id).is_ok());
    assert!(journal.load_at_op(&inflight_op_id).is_ok());
    assert!(journal.load_view(&inflight_view_id).is_ok());

    drop(pin);
    assert!(!pin_path.exists());

    #[cfg(target_os = "linux")]
    {
        // Plant a dead-PID pin and dead-PID gc.lock; Linux `/proc/<pid>` check must
        // reclaim both immediately and allow pruning of the unreferenced op/view.
        let dead_pin_path = journal_dir(dir.path()).join("pins").join("999999999-0.pin");
        let dead_record = WriterPinRecord {
            pid: 999_999_999,
            started_ms: now_ms(),
            parent_ops: vec![chain[1].op_id.clone()],
            view_id: Some(inflight_view_id.clone()),
            op_id: Some(inflight_op_id.clone()),
        };
        write_atomic(&dead_pin_path, &serde_json::to_vec(&dead_record).unwrap()).unwrap();
        let lock_path = journal_dir(dir.path()).join("gc.lock");
        fs::write(&lock_path, b"pid=999999999\n").unwrap();

        let report2 = journal.gc_journal(1).unwrap();
        assert!(report2.pruned_ops >= 2);
        assert!(!dead_pin_path.exists());
        assert!(!lock_path.exists());
        assert!(journal.load_op(&inflight_op_id).is_err());
        assert!(journal.load_view(&inflight_view_id).is_err());
        assert!(journal.load_at_op(&chain[5].op_id).is_ok());
    }
}

#[test]
fn gc_journal_fails_closed_on_corrupt_head_without_pruning() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut prev = Vec::new();
    let mut chain = Vec::new();
    for i in 0..4usize {
        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        let op = journal
            .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
            .unwrap();
        prev = vec![op.op_id.clone()];
        chain.push(op);
    }

    let head_op_path =
        resolve_object_path(&journal_ops_dir(dir.path()), &chain[3].op_id, "json").unwrap();
    fs::write(&head_op_path, b"{truncated").unwrap();

    assert!(journal.gc_journal(1).is_err());
    // Nothing underneath the corrupt head may be pruned.
    for op in &chain[..3] {
        assert!(journal.load_at_op(&op.op_id).is_ok());
    }
}

#[test]
fn verify_integrity_clean_orphan_temps_and_recover_dangling_heads() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut v0 = RepoView::default();
    v0.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved(format!("{:040x}", 1)),
    );
    let root = journal
        .commit_op(vec![], &v0, "tester", "default", vec![], "root")
        .unwrap();

    let mut v1 = v0.clone();
    v1.refs.insert(
        "refs/heads/a".into(),
        RefState::resolved(format!("{:040x}", 2)),
    );
    let h1 = journal
        .commit_op(
            vec![root.op_id.clone()],
            &v1,
            "a",
            "ws-a",
            vec![],
            "branch a",
        )
        .unwrap();

    let mut v2 = v0.clone();
    v2.refs.insert(
        "refs/heads/b".into(),
        RefState::resolved(format!("{:040x}", 3)),
    );
    let h2 = journal
        .commit_op(
            vec![root.op_id.clone()],
            &v2,
            "b",
            "ws-b",
            vec![],
            "branch b",
        )
        .unwrap();

    let clean = journal.verify_integrity().unwrap();
    assert!(clean.findings.is_empty(), "{:?}", clean.findings);
    assert!(clean.orphan_tmp_files.is_empty());
    assert_eq!(clean.checked_heads, 2);
    assert_eq!(clean.checked_ops, 3);
    assert_eq!(clean.checked_views, 3);

    // Seed orphan `.tmp` files across all five journal subdirectories AND inside 2-hex buckets.
    let jdir = journal_dir(dir.path());
    for sub in JOURNAL_SUBDIRS {
        let sub_dir = jdir.join(sub);
        fs::create_dir_all(&sub_dir).unwrap();
        fs::write(sub_dir.join(".orphan.123.0.tmp"), b"partial").unwrap();
    }
    let sharded_op_bucket = journal_ops_dir(dir.path()).join(&root.op_id[..2]);
    let sharded_view_bucket = journal_views_dir(dir.path()).join(&root.view_id[..2]);
    fs::write(sharded_op_bucket.join(".sharded.123.1.tmp"), b"torn").unwrap();
    fs::write(sharded_view_bucket.join(".sharded.123.2.tmp"), b"torn").unwrap();

    let with_tmps = journal.verify_integrity().unwrap();
    assert_eq!(with_tmps.orphan_tmp_files.len(), 7);
    assert!(with_tmps.findings.is_empty());
    assert_eq!(journal.clean_orphan_temps().unwrap(), 7);
    assert!(
        journal
            .verify_integrity()
            .unwrap()
            .orphan_tmp_files
            .is_empty()
    );

    // Plant a dangling head alongside the two valid heads.
    let dangling_id = "d".repeat(64);
    write_atomic(
        &journal_heads_dir(dir.path()).join(&dangling_id),
        format!("{dangling_id}\n").as_bytes(),
    )
    .unwrap();
    let with_dangling = journal.verify_integrity().unwrap();
    assert!(!with_dangling.findings.is_empty());

    let recovered = journal.recover_dangling_heads().unwrap();
    assert_eq!(recovered, vec![dangling_id.clone()]);
    assert!(journal.recover_dangling_heads().unwrap().is_empty());
    assert_eq!(journal.head_op_ids().unwrap().len(), 2);
    assert!(journal.verify_integrity().unwrap().findings.is_empty());

    // If ALL heads are dangling, `recover_dangling_heads` MUST fail closed.
    remove_file_if_exists(&journal_heads_dir(dir.path()).join(&h1.op_id)).unwrap();
    remove_file_if_exists(&journal_heads_dir(dir.path()).join(&h2.op_id)).unwrap();
    write_atomic(
        &journal_heads_dir(dir.path()).join(&dangling_id),
        format!("{dangling_id}\n").as_bytes(),
    )
    .unwrap();
    assert!(matches!(
        journal.recover_dangling_heads(),
        Err(KineticError::InvalidOp(_))
    ));
    assert!(journal_heads_dir(dir.path()).join(&dangling_id).is_file());
}

#[test]
fn quarantine_and_restore_handles_revival_and_concurrent_rewrite() {
    let dir = TempDir::new().unwrap();
    let orig = dir.path().join("view.json");
    let payload = br#"{"head_oid":null}"#;
    fs::write(&orig, payload).unwrap();

    // Standard quarantine + restore returns file cleanly with zero leftover `.tmp`.
    let q1 = quarantine_for_gc(dir.path(), &orig).unwrap().unwrap();
    assert!(!orig.exists());
    assert!(q1.is_file());
    restore_quarantined_file(&q1, &orig).unwrap();
    assert_eq!(fs::read(&orig).unwrap(), payload);
    assert!(!q1.exists());

    // Quarantine + concurrent re-materialization at `orig` still succeeds and cleans `.tmp`.
    let q2 = quarantine_for_gc(dir.path(), &orig).unwrap().unwrap();
    assert!(!orig.exists());
    fs::write(&orig, payload).unwrap();
    restore_quarantined_file(&q2, &orig).unwrap();
    assert_eq!(fs::read(&orig).unwrap(), payload);
    assert!(!q2.exists());

    // Missing candidate returns `Ok(None)`.
    let missing = dir.path().join("absent.json");
    assert!(quarantine_for_gc(dir.path(), &missing).unwrap().is_none());
}

#[test]
fn gc_journal_unwritten_inflight_pins_do_not_consume_retain_count_budget() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut prev = Vec::new();
    let mut chain = Vec::new();
    for i in 0..6usize {
        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        let op = journal
            .commit_op(prev, &v, "tester", "default", vec![], format!("step {i}"))
            .unwrap();
        prev = vec![op.op_id.clone()];
        chain.push(op);
    }

    // Hold 4 live pins referencing unwritten in-flight `op_id`s.
    let mut pins = Vec::new();
    for k in 1..=4usize {
        let fake_op = format!("{k:064x}");
        pins.push(journal.pin_writer(vec![], None, Some(fake_op)).unwrap());
    }

    let report = journal.gc_journal(4).unwrap();
    assert_eq!(
        report.retained_ops, 4,
        "unwritten pinned op_ids must not consume committed retain_count budget"
    );
    assert_eq!(report.pruned_ops, 2);
    for op in &chain[2..] {
        assert!(journal.load_at_op(&op.op_id).is_ok());
    }
    for op in &chain[..2] {
        assert!(journal.load_op(&op.op_id).is_err());
    }
    drop(pins);
}

#[test]
fn gc_lock_reclaim_serialization_enforces_mutual_exclusion() {
    use std::sync::{Arc, Barrier, atomic::AtomicUsize};

    let dir = TempDir::new().unwrap();
    let lock_path = Arc::new(dir.path().join("gc.lock"));
    let reclaim_path = lock_path.with_extension("reclaim.lock");

    #[cfg(target_os = "linux")]
    {
        fs::write(lock_path.as_path(), b"pid=999999999\n").unwrap();
        fs::write(&reclaim_path, b"pid=999999998\n").unwrap();
    }

    let workers = 6usize;
    let barrier = Arc::new(Barrier::new(workers));
    let active = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(workers);

    for _ in 0..workers {
        let lp = Arc::clone(&lock_path);
        let b = Arc::clone(&barrier);
        let act = Arc::clone(&active);
        handles.push(std::thread::spawn(move || {
            b.wait();
            let guard = GcLockGuard::acquire(&lp).unwrap();
            let prev = act.fetch_add(1, Ordering::SeqCst);
            assert_eq!(prev, 0, "GcLockGuard violated mutual exclusion!");
            std::thread::sleep(std::time::Duration::from_millis(2));
            act.fetch_sub(1, Ordering::SeqCst);
            drop(guard);
        }));
    }

    for h in handles {
        h.join().unwrap();
    }
    assert!(!lock_path.exists());
    assert!(!reclaim_path.exists());
}

#[test]
fn recover_dangling_heads_propagates_io_errors_fail_closed() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut v = RepoView::default();
    v.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved(format!("{:040x}", 1)),
    );
    let healthy = journal
        .commit_op(vec![], &v, "tester", "default", vec![], "healthy")
        .unwrap();

    // Plant a head whose `ops/<id>.json` is a directory so reading it yields a real I/O error.
    let io_err_id = "e".repeat(64);
    let io_head_path = journal_heads_dir(dir.path()).join(&io_err_id);
    write_atomic(&io_head_path, format!("{io_err_id}\n").as_bytes()).unwrap();
    fs::create_dir_all(journal_ops_dir(dir.path()).join(format!("{io_err_id}.json"))).unwrap();

    assert!(matches!(
        journal.recover_dangling_heads(),
        Err(KineticError::Io(_))
    ));
    assert!(io_head_path.is_file());
    assert!(journal_heads_dir(dir.path()).join(&healthy.op_id).is_file());
    assert!(!journal_dir(dir.path()).join("gc.lock").exists());
}

#[test]
fn sharded_ops_views_prefix_resolution_and_non_hex_dir_findings() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut view = RepoView::default();
    view.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved(format!("{:040x}", 42)),
    );
    let op1 = journal
        .commit_op(vec![], &view, "tester", "default", vec![], "op 1")
        .unwrap();
    // Second commit with identical view reuses existing immutable CAS view file cleanly.
    let op2 = journal
        .commit_op(
            vec![op1.op_id.clone()],
            &view,
            "tester",
            "default",
            vec![],
            "op 2",
        )
        .unwrap();
    assert_eq!(op1.view_id, op2.view_id);

    // Prefix resolution works across 1-char (when unique), 2-char, 8-char, and full IDs.
    assert_eq!(journal.resolve_op_id(&op1.op_id[..8]).unwrap(), op1.op_id);
    assert_eq!(journal.resolve_op_id(&op2.op_id[..8]).unwrap(), op2.op_id);
    if op1.op_id.as_bytes()[0] != op2.op_id.as_bytes()[0] {
        assert_eq!(journal.resolve_op_id(&op1.op_id[..1]).unwrap(), op1.op_id);
    }

    // Non-2-hex directories and nested subdirs inside 2-hex buckets MUST be flagged.
    fs::create_dir_all(journal_ops_dir(dir.path()).join("zz")).unwrap();
    fs::create_dir_all(journal_views_dir(dir.path()).join("nothex")).unwrap();
    fs::create_dir_all(
        journal_ops_dir(dir.path())
            .join(&op1.op_id[..2])
            .join("nested"),
    )
    .unwrap();

    let rep = journal.verify_integrity().unwrap();
    assert!(
        rep.findings
            .iter()
            .any(|(_, msg)| msg.contains("unexpected non-2-hex directory `zz`")),
        "expected non-2-hex dir finding in ops/, got {:?}",
        rep.findings
    );
    assert!(
        rep.findings
            .iter()
            .any(|(_, msg)| msg.contains("unexpected non-2-hex directory `nothex`")),
        "expected non-2-hex dir finding in views/, got {:?}",
        rep.findings
    );
    assert!(
        rep.findings
            .iter()
            .any(|(_, msg)| msg.contains("unexpected non-file entry `nested`")),
        "expected nested subdir finding inside 2-hex bucket, got {:?}",
        rep.findings
    );
}

#[test]
fn resolve_op_id_handles_multibyte_utf8_prefix_and_commit_heals_same_len_bitflip() {
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();
    let view = RepoView::default();
    let op1 = journal
        .commit_op(
            Vec::new(),
            &view,
            "tester",
            "default",
            vec!["draft".into()],
            "first",
        )
        .unwrap();

    // Byte index 2 falls inside the 2-byte UTF-8 character U+00E9; must return Err, never panic.
    let multibyte = "a\u{00e9}";
    assert!(!multibyte.is_char_boundary(2));
    let err = journal.resolve_op_id(multibyte).unwrap_err();
    assert!(
        matches!(err, KineticError::NotFound(_) | KineticError::InvalidOp(_)),
        "unexpected error for multibyte prefix: {err:?}"
    );

    // Corrupt a single byte in the sharded view file (same length) and verify a subsequent
    // commit referencing the same view heals the corrupted bytes atomically.
    let view_path =
        sharded_object_path(&journal_views_dir(dir.path()), &op1.view_id, "json").unwrap();
    let mut corrupted = fs::read(&view_path).unwrap();
    assert!(!corrupted.is_empty());
    corrupted[0] ^= 0xff;
    fs::write(&view_path, &corrupted).unwrap();
    assert!(!journal.verify_integrity().unwrap().findings.is_empty());

    let _op2 = journal
        .commit_op(
            vec![op1.op_id],
            &view,
            "tester",
            "default",
            vec!["draft".into()],
            "heal",
        )
        .unwrap();
    let healed = journal.verify_integrity().unwrap();
    assert!(
        healed.findings.is_empty(),
        "commit_op must atomically overwrite and heal same-length corrupted view files: {:?}",
        healed.findings
    );
}
