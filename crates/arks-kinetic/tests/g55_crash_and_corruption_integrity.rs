//! Gate G55: Storage durability, fail-closed corruption detection across all
//! `.git/arks/kinetic/` sidecar directories, content-addressed self-healing,
//! dangling-head safe recovery, active-writer-pin GC protection, 32-worker
//! concurrent commit / GC / converge / undo / restore stress, and cross-PID
//! multi-process commit + GC zero-loss verification.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §2.

use arks_hash::ObjectFormat;
use arks_kinetic::atomic::{
    clean_orphan_tmp_files, sha256_hex, write_atomic, write_content_addressed,
};
use arks_kinetic::attest::{
    AttestationSpec, VerificationAttestation, load_attestation, record_attestation,
    verify_attestation_chain,
};
use arks_kinetic::conflict::{
    ConflictExpr, ConflictManifest, SameChangePolicy, merge_trees_algebraic,
};
use arks_kinetic::cow_ws::{load_workspace_record, spawn_in_memory_workspace};
use arks_kinetic::dag::KineticDag;
use arks_kinetic::dirstate_v2::DirstateV2;
use arks_kinetic::envelope::{ChangeUid, Visibility};
use arks_kinetic::error::KineticError;
use arks_kinetic::format::{
    attestations_dir, conflicts_dir, dag_dir, ensure_kinetic_layout, format_path,
    is_kinetic_enabled, journal_dir, journal_heads_dir, journal_ops_dir, journal_views_dir,
    meta_dir, workspaces_dir,
};
use arks_kinetic::journal::{
    JournalIntegrityReport, Operation, OperationJournal, RefState, RepoView, WorkspaceView,
    WriterPinGuard,
};
use arks_kinetic::resolvers::ResolverRegistry;
use arks_kinetic::store::{
    IntegrityFinding, KineticCommitSpec, KineticStore, StoreIntegrityReport,
};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

/// Canonical pre-hash layout mirroring `OperationBody` in `journal.rs` so
/// synthetic in-flight operations carry authentic SHA-256 `op_id` digests.
#[derive(Debug, Clone, Serialize)]
struct SyntheticOpBody {
    parent_ops: Vec<String>,
    view_id: String,
    timestamp_ms: u64,
    actor: String,
    workspace_id: String,
    command: Vec<String>,
    description: String,
    is_checkpoint: bool,
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "G55 Tester".into(),
        email: "g55@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("refs/tags")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn put_blob(repo: &mut Repository, content: &[u8]) -> Oid {
    let fmt = repo.object_format();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Blob, content))
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let fmt = repo.object_format();
    let payload = Tree::new(entries).unwrap().encode().unwrap();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, payload))
        .unwrap()
}

fn count_files_with_suffix(dir: &Path, suffix: &str) -> usize {
    if !dir.is_dir() {
        return 0;
    }
    let mut total = 0usize;
    for entry in fs::read_dir(dir).unwrap().filter_map(|e| e.ok()) {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() && arks_kinetic::is_two_hex_dir_name(&name_str) {
            total += count_files_with_suffix(&path, suffix);
        } else if name_str.ends_with(suffix) {
            total += 1;
        }
    }
    total
}

fn count_tmp_files(dir: &Path) -> usize {
    count_files_with_suffix(dir, ".tmp")
}

fn flip_single_bit_at_needle(bytes: &[u8], needle: &[u8], offset_in_needle: usize) -> Vec<u8> {
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap_or_else(|| {
            panic!(
                "needle `{}` not found in JSON payload",
                String::from_utf8_lossy(needle)
            )
        });
    let mut flipped = bytes.to_vec();
    flipped[pos + offset_in_needle] ^= 0x01;
    assert_eq!(flipped.len(), bytes.len());
    let bit_diffs: u32 = bytes
        .iter()
        .zip(flipped.iter())
        .map(|(a, b)| (a ^ b).count_ones())
        .sum();
    assert_eq!(bit_diffs, 1, "expected an exact single-bit flip");
    flipped
}

fn with_mutated_file<F>(kstore: &KineticStore, path: &Path, mutated: &[u8], check: F)
where
    F: FnOnce(&StoreIntegrityReport),
{
    let original = fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    fs::write(path, mutated).unwrap_or_else(|e| panic!("write corrupt {}: {e}", path.display()));

    let report: StoreIntegrityReport = kstore.verify_integrity().unwrap();
    check(&report);

    fs::write(path, &original).unwrap_or_else(|e| panic!("restore {}: {e}", path.display()));
    let restored: StoreIntegrityReport = kstore.verify_integrity().unwrap();
    assert!(
        restored.ok && restored.findings.is_empty(),
        "restoring {} must return store to healthy baseline, got: {restored:?}",
        path.display()
    );
}

fn build_synthetic_inflight_op(
    common_dir: &Path,
    parent_ops: Vec<String>,
    view: &RepoView,
    timestamp_ms: u64,
    description: &str,
) -> (String, String) {
    let view_bytes = serde_json::to_vec(view).unwrap();
    let view_id = sha256_hex(&view_bytes);
    write_content_addressed(
        &journal_views_dir(common_dir),
        &view_id,
        "json",
        &view_bytes,
    )
    .unwrap();

    let body = SyntheticOpBody {
        parent_ops: parent_ops.clone(),
        view_id: view_id.clone(),
        timestamp_ms,
        actor: "stalled-writer".into(),
        workspace_id: "ws-stalled".into(),
        command: vec!["arks".into(), "commit".into()],
        description: description.into(),
        is_checkpoint: false,
    };
    let op_id = sha256_hex(&serde_json::to_vec(&body).unwrap());
    let op = Operation {
        op_id: op_id.clone(),
        parent_ops,
        view_id: view_id.clone(),
        timestamp_ms,
        actor: body.actor,
        workspace_id: body.workspace_id,
        command: body.command,
        description: body.description,
        is_checkpoint: false,
    };
    let op_bytes = serde_json::to_vec(&op).unwrap();
    write_content_addressed(&journal_ops_dir(common_dir), &op_id, "json", &op_bytes).unwrap();
    (op_id, view_id)
}

fn is_transient_not_found(err: &KineticError) -> bool {
    if matches!(
        err,
        KineticError::InvalidFormat(_) | KineticError::InvalidOp(_) | KineticError::Json(_)
    ) {
        return false;
    }
    match err {
        KineticError::NotFound(_) => true,
        KineticError::Io(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("no such file")
                || lower.contains("not found")
                || lower.contains("cannot find the file")
                || lower.contains("os error 2")
                || lower.contains("os error 3")
            {
                return true;
            }
            #[cfg(windows)]
            {
                if lower.contains("delete pending")
                    || lower.contains("access is denied")
                    || lower.contains("os error 5")
                    || lower.contains("os error 32")
                    || lower.contains("sharing violation")
                {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn assert_all_live_heads_loadable(journal: &OperationJournal, context: &str) {
    let live_heads = journal.head_op_ids().unwrap();
    assert!(
        !live_heads.is_empty(),
        "{context}: journal must retain at least one live head"
    );
    for head_id in &live_heads {
        let op = journal
            .load_op(head_id)
            .unwrap_or_else(|err| panic!("{context}: live head `{head_id}` failed load_op: {err}"));
        let _view = journal.load_view(&op.view_id).unwrap_or_else(|err| {
            panic!(
                "{context}: live head `{head_id}` failed load_view(`{}`): {err}",
                op.view_id
            )
        });
    }
}

fn assert_journal_healthy_and_clean(common_dir: &Path, journal: &OperationJournal, context: &str) {
    let pins_dir = journal_dir(common_dir).join("pins");
    for sub_dir in [
        journal_ops_dir(common_dir),
        journal_views_dir(common_dir),
        journal_heads_dir(common_dir),
        pins_dir.clone(),
    ] {
        assert_eq!(
            count_tmp_files(&sub_dir),
            0,
            "{context}: orphan .tmp file leaked in {}",
            sub_dir.display()
        );
    }
    assert_eq!(
        count_files_with_suffix(&pins_dir, ".pin"),
        0,
        "{context}: leaked writer .pin file in {}",
        pins_dir.display()
    );
    assert!(
        !journal_dir(common_dir).join("gc.lock").exists(),
        "{context}: leaked gc.lock in {}",
        journal_dir(common_dir).display()
    );
    assert_eq!(journal.clean_orphan_temps().unwrap(), 0);

    let report: JournalIntegrityReport = journal.verify_integrity().unwrap();
    assert!(
        report.findings.is_empty(),
        "{context}: journal verify_integrity findings MUST be empty: {:?}",
        report.findings
    );
    assert!(
        report.orphan_tmp_files.is_empty(),
        "{context}: journal orphan_tmp_files MUST be empty: {:?}",
        report.orphan_tmp_files
    );
}

#[test]
fn g55_fault_injection_matrix_all_sidecar_dirs_fail_closed() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let common = repo.common_dir().to_path_buf();
    let kstore = KineticStore::open(&common).unwrap();

    // Populate real Git objects + an algebraic conflict manifest on `conflict-b.txt`.
    let b_base = put_blob(&mut repo, b"line1\nbase\nline3\n");
    let b_ours = put_blob(&mut repo, b"line1\nours\nline3\n");
    let b_theirs = put_blob(&mut repo, b"line1\ntheirs\nline3\n");
    let t_base = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "conflict-b.txt".into(),
            oid: b_base,
        }],
    );
    let t_ours = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "conflict-b.txt".into(),
            oid: b_ours,
        }],
    );
    let t_theirs = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "conflict-b.txt".into(),
            oid: b_theirs,
        }],
    );
    let merge_out = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    assert!(merge_out.conflict_manifest.is_some());

    // 1. Write envelope (`meta/`) + conflict manifest (`conflicts/`).
    let change_uid = ChangeUid::generate();
    let (commit_oid, envelope) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: merge_out.git_tree_oid,
                parents: vec![],
                author: sig(1000),
                committer: sig(1000),
                message: "g55 seeded conflicted commit\n".into(),
                change_uid,
                predecessors: vec![],
                conflict_manifest: merge_out.conflict_manifest,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    let conflict_id = envelope
        .conflict_ref
        .clone()
        .expect("conflicted commit must persist a conflict manifest");

    // 2. Write verification attestation (`attestations/`).
    let attest = record_attestation(
        &common,
        AttestationSpec {
            change_uid: change_uid.to_base32(),
            commit_oid: commit_oid.to_hex(),
            tree_oid: merge_out.git_tree_oid.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: sha256_hex(b"ok\n"),
            policy_id: "default-ci".into(),
            actor: "g55-tester".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();

    // 3. Write workspace record + Merkle dirstate-v2 (`workspaces/`).
    let ws_id = "ws-alpha";
    let _ws = spawn_in_memory_workspace(&repo, ws_id, commit_oid).unwrap();
    fs::write(dir.path().join("tracked.txt"), b"hello g55\n").unwrap();
    let (dirstate, _) = DirstateV2::build_full(dir.path()).unwrap();
    dirstate.save(&common, ws_id).unwrap();

    // 4. Write K-DAG index (`dag/index.json`).
    let dag = KineticDag::build_from_repo(&repo, &[commit_oid]).unwrap();
    assert_eq!(dag.len(), 1);
    dag.save(&common).unwrap();

    // 5. Write journal op, view, and head (`journal/{ops,views,heads}/`).
    let mut view = RepoView {
        head_ref: Some("refs/heads/main".into()),
        head_oid: Some(commit_oid.to_hex()),
        ..RepoView::default()
    };
    view.refs.insert(
        "refs/heads/branch-b".into(),
        RefState::resolved(commit_oid.to_hex()),
    );
    view.workspaces.insert(
        ws_id.into(),
        WorkspaceView {
            workspace_id: ws_id.into(),
            commit_oid: commit_oid.to_hex(),
            change_uid: Some(change_uid.to_base32()),
        },
    );
    let op = kstore
        .journal()
        .commit_op(
            vec![],
            &view,
            "g55-tester",
            ws_id,
            vec!["arks".into(), "commit".into()],
            "g55 seed op",
        )
        .unwrap();

    // Baseline integrity MUST be 100% clean.
    let baseline: StoreIntegrityReport = kstore.verify_integrity().unwrap();
    assert!(baseline.ok, "baseline must be healthy: {baseline:?}");
    assert!(
        baseline.findings.is_empty(),
        "baseline must have zero findings: {:?}",
        baseline.findings
    );
    assert!(
        baseline.orphan_tmp_files.is_empty(),
        "baseline must have zero orphan tmp files: {:?}",
        baseline.orphan_tmp_files
    );

    let format_marker_path = format_path(&common);
    let dag_index_path = dag_dir(&common).join("index.bin");
    let head_path = journal_heads_dir(&common).join(&op.op_id);
    let view_path =
        arks_kinetic::sharded_object_path(&journal_views_dir(&common), &op.view_id, "json")
            .unwrap();
    let op_path =
        arks_kinetic::sharded_object_path(&journal_ops_dir(&common), &op.op_id, "json").unwrap();
    let meta_path =
        arks_kinetic::sharded_object_path(&meta_dir(&common), &commit_oid.to_hex(), "json")
            .unwrap();
    let conflict_path =
        arks_kinetic::sharded_object_path(&conflicts_dir(&common), &conflict_id, "json").unwrap();
    let attest_path =
        arks_kinetic::sharded_object_path(&attestations_dir(&common), &attest.attest_oid, "json")
            .unwrap();
    let ws_rec_path = workspaces_dir(&common).join(format!("{ws_id}.json"));
    let ws_dirstate_path = workspaces_dir(&common).join(format!("{ws_id}.dirstate.bin"));

    // --- Matrix A: Truncated (mid-write crash), 0-byte & corrupt files across EVERY sidecar dir ---
    struct FaultCase<'a> {
        label: &'static str,
        path: &'a Path,
        loader_fails_closed: Box<dyn Fn() -> bool + 'a>,
    }

    let truncated_cases = [
        FaultCase {
            label: "format",
            path: &format_marker_path,
            loader_fails_closed: Box::new(|| {
                !is_kinetic_enabled(&common) && ensure_kinetic_layout(&common).is_err()
            }),
        },
        FaultCase {
            label: "dag/index",
            path: &dag_index_path,
            loader_fails_closed: Box::new(|| KineticDag::load(&common).is_err()),
        },
        FaultCase {
            label: "journal/heads",
            path: &head_path,
            loader_fails_closed: Box::new(|| kstore.journal().gc_journal(1).is_err()),
        },
        FaultCase {
            label: "journal/views",
            path: &view_path,
            loader_fails_closed: Box::new(|| kstore.journal().load_view(&op.view_id).is_err()),
        },
        FaultCase {
            label: "journal/ops",
            path: &op_path,
            loader_fails_closed: Box::new(|| kstore.journal().load_op(&op.op_id).is_err()),
        },
        FaultCase {
            label: "meta",
            path: &meta_path,
            loader_fails_closed: Box::new(|| kstore.get_envelope(&commit_oid).is_err()),
        },
        FaultCase {
            label: "conflicts",
            path: &conflict_path,
            loader_fails_closed: Box::new(|| kstore.get_conflict_manifest(&conflict_id).is_err()),
        },
        FaultCase {
            label: "attestations",
            path: &attest_path,
            loader_fails_closed: Box::new(|| {
                load_attestation(&common, &attest.attest_oid).is_err()
            }),
        },
        FaultCase {
            label: "workspaces/record",
            path: &ws_rec_path,
            loader_fails_closed: Box::new(|| load_workspace_record(&common, ws_id).is_err()),
        },
        FaultCase {
            label: "workspaces/dirstate",
            path: &ws_dirstate_path,
            loader_fails_closed: Box::new(|| DirstateV2::load(&common, ws_id).is_err()),
        },
    ];

    for case in &truncated_cases {
        let label = case.label;
        let path = case.path;
        let orig = fs::read(path).unwrap();
        let half = &orig[..orig.len() / 2];
        with_mutated_file(&kstore, path, half, |report| {
            let findings: &[IntegrityFinding] = &report.findings;
            assert!(
                (case.loader_fails_closed)(),
                "truncated `{label}` must fail closed on direct load"
            );
            assert!(
                !report.ok,
                "truncated `{label}` must set verify_integrity().ok = false"
            );
            assert!(
                !findings.is_empty(),
                "truncated `{label}` must emit at least one IntegrityFinding"
            );
        });

        // Also assert 0-byte empty truncation fails closed cleanly with zero panics.
        with_mutated_file(&kstore, path, b"", |report| {
            assert!(
                (case.loader_fails_closed)(),
                "0-byte `{label}` must fail closed on direct load"
            );
            assert!(
                !report.ok && !report.findings.is_empty(),
                "0-byte `{label}` must fail verify_integrity()"
            );
        });
    }

    // Explicit `format` marker corruption with invalid schema version.
    with_mutated_file(
        &kstore,
        &format_marker_path,
        b"arks-kinetic\nschema=99\nstate=enabled\n",
        |report| {
            assert!(!is_kinetic_enabled(&common));
            assert!(ensure_kinetic_layout(&common).is_err());
            assert!(
                !report.ok && report.findings.iter().any(|f| f.subsystem == "format"),
                "corrupt format schema must emit a `format` finding: {report:?}"
            );
        },
    );

    // Explicit `journal/heads/<id>` mismatched op ID and invalid UTF-8 corruption.
    let mismatched_head = format!("{}\n", "0".repeat(64));
    assert_ne!(mismatched_head.trim(), op.op_id);
    with_mutated_file(&kstore, &head_path, mismatched_head.as_bytes(), |report| {
        assert!(
            kstore.journal().gc_journal(1).is_err(),
            "mismatched head file content must fail closed in gc_journal"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "mismatched head file content must fail verify_integrity: {report:?}"
        );
    });
    with_mutated_file(&kstore, &head_path, b"\xff\xfe\xfd", |report| {
        assert!(
            kstore.journal().gc_journal(1).is_err(),
            "non-UTF-8 head file content must fail closed in gc_journal"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "non-UTF-8 head file content must fail verify_integrity: {report:?}"
        );
    });

    // Explicit malformed `journal/pins/corrupt.pin`: verify `verify_integrity` handles it
    // gracefully without panicking and `gc_journal` does not panic or leak `gc.lock`.
    let pins_dir = journal_dir(&common).join("pins");
    fs::create_dir_all(&pins_dir).unwrap();
    let corrupt_pin_path = pins_dir.join("corrupt.pin");
    for payload in [b"{corrupt-pin-json".as_slice(), b"".as_slice()] {
        fs::write(&corrupt_pin_path, payload).unwrap();
        let pin_report: StoreIntegrityReport = kstore.verify_integrity().unwrap();
        assert!(
            !pin_report.ok && !pin_report.findings.is_empty(),
            "malformed `journal/pins/corrupt.pin` must be reported cleanly without panicking: {pin_report:?}"
        );
        assert!(
            pin_report
                .findings
                .iter()
                .any(|f| f.path.contains("corrupt.pin")),
            "expected finding referencing `corrupt.pin`, got: {:?}",
            pin_report.findings
        );
        let gc_res = kstore.journal().gc_journal(1);
        assert!(
            matches!(
                gc_res,
                Ok(_) | Err(KineticError::InvalidFormat(_)) | Err(KineticError::Json(_))
            ),
            "gc_journal must handle malformed pin gracefully without unexpected error: {gc_res:?}"
        );
        assert!(
            !journal_dir(&common).join("gc.lock").exists(),
            "gc_journal must not leak gc.lock when encountering a malformed pin"
        );
        assert!(kstore.journal().load_op(&op.op_id).is_ok());
        assert!(kstore.journal().load_view(&op.view_id).is_ok());
        let _ = fs::remove_file(&corrupt_pin_path);
    }
    let after_pin_cleanup = kstore.verify_integrity().unwrap();
    assert!(
        after_pin_cleanup.ok && after_pin_cleanup.findings.is_empty(),
        "removing corrupt.pin must restore healthy baseline: {after_pin_cleanup:?}"
    );

    // --- Matrix B: Single-bit flip (valid JSON & valid schema!) in content-addressed files ---
    // 1. `views/<id>.json`: flip 1 bit in "refs/heads/branch-b" -> "refs/heads/branch-c"
    let orig_view_bytes = fs::read(&view_path).unwrap();
    let flipped_view = flip_single_bit_at_needle(
        &orig_view_bytes,
        b"refs/heads/branch-b",
        "refs/heads/branch-".len(),
    );
    assert!(
        serde_json::from_slice::<RepoView>(&flipped_view).is_ok(),
        "bitflipped view must remain syntactically valid RepoView JSON"
    );
    with_mutated_file(&kstore, &view_path, &flipped_view, |report| {
        assert!(
            kstore.journal().load_view(&op.view_id).is_err(),
            "load_view MUST catch single-bit flip via SHA-256 content-address check"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "verify_integrity MUST catch bitflipped view: {report:?}"
        );
    });

    // 2. `conflicts/<id>.json`: flip 1 bit in "conflict-b.txt" -> "conflict-c.txt"
    let orig_conflict_bytes = fs::read(&conflict_path).unwrap();
    let flipped_conflict =
        flip_single_bit_at_needle(&orig_conflict_bytes, b"conflict-b.txt", "conflict-".len());
    assert!(
        serde_json::from_slice::<ConflictManifest>(&flipped_conflict).is_ok(),
        "bitflipped conflict manifest must remain syntactically valid ConflictManifest JSON"
    );
    with_mutated_file(&kstore, &conflict_path, &flipped_conflict, |report| {
        assert!(
            kstore.get_conflict_manifest(&conflict_id).is_err(),
            "get_conflict_manifest MUST catch single-bit flip via SHA-256 content-address check"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "verify_integrity MUST catch bitflipped conflict manifest: {report:?}"
        );
    });

    // 3. `journal/ops/<id>.json`: flip 1 bit in "g55 seed op" -> "f55 seed op"
    let orig_op_bytes = fs::read(&op_path).unwrap();
    let flipped_op = flip_single_bit_at_needle(&orig_op_bytes, b"g55 seed op", 0);
    let parsed_flipped_op: Operation = serde_json::from_slice(&flipped_op)
        .expect("bitflipped operation must remain syntactically valid Operation JSON");
    assert_eq!(parsed_flipped_op.op_id, op.op_id);
    with_mutated_file(&kstore, &op_path, &flipped_op, |report| {
        assert!(
            matches!(
                kstore.journal().load_op(&op.op_id),
                Err(KineticError::InvalidOp(_))
            ),
            "load_op MUST fail closed on single-bit flip via OperationBody SHA-256 check"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "verify_integrity MUST catch bitflipped operation: {report:?}"
        );
    });

    // 4. `attestations/<id>.json`: flip 1 bit in "default-ci" -> "eefault-ci"
    let orig_attest_bytes = fs::read(&attest_path).unwrap();
    let flipped_attest = flip_single_bit_at_needle(&orig_attest_bytes, b"default-ci", 0);
    let parsed_flipped_attest: VerificationAttestation = serde_json::from_slice(&flipped_attest)
        .expect(
            "bitflipped attestation must remain syntactically valid VerificationAttestation JSON",
        );
    assert_eq!(parsed_flipped_attest.attest_oid, attest.attest_oid);
    assert!(
        !parsed_flipped_attest.verify_integrity().unwrap(),
        "VerificationAttestation::verify_integrity MUST catch single-bit flip"
    );
    with_mutated_file(&kstore, &attest_path, &flipped_attest, |report| {
        assert!(
            verify_attestation_chain(&common, &attest.attest_oid).is_err(),
            "verify_attestation_chain MUST fail closed on single-bit flip"
        );
        assert!(
            !report.ok && !report.findings.is_empty(),
            "verify_integrity MUST catch bitflipped attestation: {report:?}"
        );
    });

    // --- Matrix C: Orphan `.tmp` files across meta, conflicts, ops, views, heads ---
    let orphan_paths = [
        meta_dir(&common).join(".orphan-meta.99999.0.tmp"),
        conflicts_dir(&common).join(".orphan-conflict.99999.1.tmp"),
        journal_ops_dir(&common).join(".orphan-op.99999.2.tmp"),
        journal_views_dir(&common).join(".orphan-view.99999.3.tmp"),
        journal_heads_dir(&common).join(".orphan-head.99999.4.tmp"),
    ];
    for p in &orphan_paths {
        fs::write(p, b"partial-crashed-write").unwrap();
    }

    let with_tmps: StoreIntegrityReport = kstore.verify_integrity().unwrap();
    assert!(
        with_tmps.ok,
        "orphan .tmp files must NOT mark healthy canonical records as corrupt: {with_tmps:?}"
    );
    assert!(
        with_tmps.findings.is_empty(),
        "orphan .tmp files should be tracked in orphan_tmp_files, not corruption findings: {:?}",
        with_tmps.findings
    );
    assert_eq!(
        with_tmps.orphan_tmp_files.len(),
        orphan_paths.len(),
        "expected all {} orphan .tmp files reported, got: {:?}",
        orphan_paths.len(),
        with_tmps.orphan_tmp_files
    );
    let reported_debug = format!("{:?}", with_tmps.orphan_tmp_files);
    for p in &orphan_paths {
        let fname = p.file_name().unwrap().to_string_lossy();
        assert!(
            reported_debug.contains(fname.as_ref()),
            "orphan file `{fname}` missing from report: {reported_debug}"
        );
    }

    let cleaned = kstore.clean_orphan_temps().unwrap();
    assert_eq!(cleaned, orphan_paths.len());
    for p in &orphan_paths {
        assert!(!p.exists(), "orphan temp {} must be deleted", p.display());
    }

    // All canonical committed artifacts MUST remain 100% intact and loadable.
    assert!(is_kinetic_enabled(&common));
    assert!(KineticDag::load(&common).unwrap().is_some());
    assert!(kstore.get_envelope(&commit_oid).unwrap().is_some());
    assert!(kstore.get_conflict_manifest(&conflict_id).is_ok());
    assert!(load_attestation(&common, &attest.attest_oid).is_ok());
    assert!(load_workspace_record(&common, ws_id).is_ok());
    assert!(DirstateV2::load(&common, ws_id).unwrap().is_some());
    assert!(kstore.journal().load_op(&op.op_id).is_ok());
    assert!(kstore.journal().load_view(&op.view_id).is_ok());
    assert_eq!(
        kstore.journal().head_op_ids().unwrap(),
        vec![op.op_id.clone()]
    );

    let after_clean: StoreIntegrityReport = kstore.verify_integrity().unwrap();
    assert!(after_clean.ok && after_clean.findings.is_empty());
    assert!(after_clean.orphan_tmp_files.is_empty());
}

#[test]
fn g55_active_writer_pin_protects_stalled_commit_from_gc_journal() {
    // Part A: Explicit WriterPinGuard protects old parent + stalled in-flight op & view.
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let mut prev: Vec<String> = Vec::new();
    let mut chain: Vec<Operation> = Vec::with_capacity(10);
    for i in 0..10usize {
        let mut v = RepoView::default();
        v.refs.insert(
            format!("refs/heads/step-{i:02}"),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(format!("{:040x}", i + 1)),
        );
        let op = journal
            .commit_op(
                prev,
                &v,
                "g55-tester",
                "default",
                vec!["arks".into(), "commit".into()],
                format!("chain step {i}"),
            )
            .unwrap();
        prev = vec![op.op_id.clone()];
        chain.push(op);
    }

    let op_3 = &chain[3];
    let mut inflight_view = RepoView::default();
    inflight_view.refs.insert(
        "refs/heads/stalled-inflight".into(),
        RefState::resolved("dddddddddddddddddddddddddddddddddddddddd"),
    );
    let (inflight_op_id, inflight_view_id) = build_synthetic_inflight_op(
        dir.path(),
        vec![op_3.op_id.clone()],
        &inflight_view,
        op_3.timestamp_ms.saturating_add(1),
        "stalled writer before head publication",
    );

    // Acquire explicit writer pin covering `op_3` (parent), the in-flight view, and the in-flight op.
    let pin: WriterPinGuard = journal
        .pin_writer(
            vec![op_3.op_id.clone()],
            Some(inflight_view_id.clone()),
            Some(inflight_op_id.clone()),
        )
        .unwrap();

    // Simulate a writer stalled >250ms BEFORE publishing its head (also exceeds NTFS 15.6ms ticks).
    thread::sleep(Duration::from_millis(260));

    // Aggressive GC (`retain = 1`) while pin is held MUST prune unpinned old history
    // while keeping `op_3`, `op_3`'s view, AND the pinned in-flight op & view intact!
    let gc_pinned = journal.gc_journal(1).unwrap();
    assert!(
        gc_pinned.pruned_ops >= 1,
        "GC should prune unpinned old ops while preserving pinned roots: {gc_pinned:?}"
    );
    assert!(
        journal.load_op(&chain[6].op_id).is_err(),
        "unpinned intermediate op_6 must be pruned by gc_journal(1)"
    );
    assert!(
        journal.load_op(&op_3.op_id).is_ok(),
        "pinned parent op_3 MUST survive gc_journal(1)"
    );
    assert!(
        journal.load_view(&op_3.view_id).is_ok(),
        "view of pinned parent op_3 MUST survive gc_journal(1)"
    );
    assert!(
        journal.load_op(&inflight_op_id).is_ok(),
        "pinned in-flight op MUST survive gc_journal(1)"
    );
    assert!(
        journal.load_view(&inflight_view_id).is_ok(),
        "pinned in-flight view MUST survive gc_journal(1)"
    );

    // Drop the pin and run GC again -> unreferenced old parent & abandoned in-flight artifacts prune cleanly.
    drop(pin);
    let gc_unpinned = journal.gc_journal(1).unwrap();
    assert!(
        gc_unpinned.pruned_ops >= 2,
        "after dropping pin, op_3 and unreferenced in-flight op must be pruned: {gc_unpinned:?}"
    );
    assert!(journal.load_op(&op_3.op_id).is_err());
    assert!(journal.load_view(&op_3.view_id).is_err());
    assert!(journal.load_op(&inflight_op_id).is_err());
    assert!(journal.load_view(&inflight_view_id).is_err());
    assert!(journal.load_op(&chain[9].op_id).is_ok());
    assert!(journal.load_view(&chain[9].view_id).is_ok());
    let after_a: JournalIntegrityReport = journal.verify_integrity().unwrap();
    assert!(
        after_a.findings.is_empty() && after_a.orphan_tmp_files.is_empty(),
        "{after_a:?}"
    );

    // Part B: Real background thread stalling 250ms while holding a pin across repeated `gc_journal(2)` passes.
    let dir_b = TempDir::new().unwrap();
    let journal_b = Arc::new(OperationJournal::open(dir_b.path()).unwrap());

    let mut prev_b: Vec<String> = Vec::new();
    let mut ops_b: Vec<Operation> = Vec::with_capacity(6);
    let mut base_view_b = RepoView::default();
    for i in 0..6usize {
        let mut v = RepoView::default();
        v.refs.insert(
            format!("refs/heads/tip-{i:02}"),
            RefState::resolved(format!("{:040x}", i + 50)),
        );
        let op = journal_b
            .commit_op(
                prev_b,
                &v,
                "g55-tester",
                "default",
                vec!["arks".into(), "commit".into()],
                format!("part-b step {i}"),
            )
            .unwrap();
        if i == 1 {
            base_view_b = v;
        }
        prev_b = vec![op.op_id.clone()];
        ops_b.push(op);
    }

    let base_op_id = ops_b[1].op_id.clone();
    let (pin_ready_tx, pin_ready_rx) = mpsc::channel::<()>();
    let writer_done = Arc::new(AtomicBool::new(false));

    let j_bg = Arc::clone(&journal_b);
    let done_bg = Arc::clone(&writer_done);
    let base_op_bg = base_op_id.clone();
    let stalled_oid = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string();
    let stalled_oid_bg = stalled_oid.clone();

    let handle = thread::spawn(move || {
        let mut stalled_view = base_view_b;
        stalled_view.refs.insert(
            "refs/heads/stalled-thread-commit".into(),
            RefState::resolved(stalled_oid_bg),
        );
        let view_bytes = serde_json::to_vec(&stalled_view).unwrap();
        let view_id = sha256_hex(&view_bytes);
        write_content_addressed(
            &journal_views_dir(j_bg.common_dir()),
            &view_id,
            "json",
            &view_bytes,
        )
        .unwrap();

        let pin: WriterPinGuard = j_bg
            .pin_writer(vec![base_op_bg.clone()], Some(view_id), None)
            .unwrap();
        pin_ready_tx.send(()).unwrap();

        thread::sleep(Duration::from_millis(250));

        let committed = j_bg
            .commit_op(
                vec![base_op_bg],
                &stalled_view,
                "stalled-agent",
                "ws-stalled",
                vec!["arks".into(), "commit".into()],
                "stalled background commit",
            )
            .unwrap();
        drop(pin);
        done_bg.store(true, Ordering::Release);
        committed
    });

    // Wait until background thread has acquired its pin, then hammer `gc_journal(2)`.
    pin_ready_rx.recv().unwrap();
    let mut gc_passes = 0usize;
    while (!writer_done.load(Ordering::Acquire) && gc_passes < 100) || gc_passes < 4 {
        journal_b.gc_journal(2).unwrap();
        gc_passes += 1;
        thread::sleep(Duration::from_millis(20));
    }

    let committed_op = handle.join().unwrap();
    assert!(
        journal_b.load_op(&committed_op.op_id).is_ok(),
        "stalled thread's committed op MUST survive concurrent gc_journal(2) passes"
    );
    assert!(
        journal_b.load_view(&committed_op.view_id).is_ok(),
        "stalled thread's committed view MUST survive concurrent gc_journal(2) passes"
    );

    let _ = journal_b.converge_heads("integrator", "default").unwrap();
    let (_, converged_b) = journal_b.current_view().unwrap();
    assert_eq!(
        converged_b.refs.get("refs/heads/stalled-thread-commit"),
        Some(&RefState::resolved(stalled_oid)),
        "stalled thread's ref MUST survive GC and head convergence"
    );
    assert!(
        converged_b.refs.contains_key("refs/heads/tip-05"),
        "existing tip ref MUST also survive convergence"
    );
    let after_b: JournalIntegrityReport = journal_b.verify_integrity().unwrap();
    assert!(
        after_b.findings.is_empty() && after_b.orphan_tmp_files.is_empty(),
        "{after_b:?}"
    );
}

#[test]
fn g55_write_content_addressed_heals_truncated_corrupt_file() {
    let dir = TempDir::new().unwrap();
    let payload = br#"{"schema":2,"kind":"g55-heal-check","entries":["alpha","beta"]}"#;
    let id = sha256_hex(payload);
    let target = dir.path().join(format!("{id}.json"));

    // 1. 0-byte file planted at target path -> must heal atomically.
    fs::write(&target, b"").unwrap();
    assert_eq!(fs::metadata(&target).unwrap().len(), 0);
    write_content_addressed(dir.path(), &id, "json", payload).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert_eq!(count_tmp_files(dir.path()), 0);

    // 2. Truncated partial file planted at target path -> must heal atomically.
    fs::write(&target, &payload[..12]).unwrap();
    assert_eq!(fs::metadata(&target).unwrap().len(), 12);
    write_content_addressed(dir.path(), &id, "json", payload).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert_eq!(count_tmp_files(dir.path()), 0);

    // 3. Same-length single-bit corrupt file -> must detect byte mismatch and heal atomically.
    let corrupt = flip_single_bit_at_needle(payload, b"beta", 0);
    assert_ne!(corrupt.as_slice(), payload);
    fs::write(&target, &corrupt).unwrap();
    write_content_addressed(dir.path(), &id, "json", payload).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert_eq!(count_tmp_files(dir.path()), 0);

    // 4. Already-intact file -> idempotent no-op with zero `.tmp` residue.
    write_content_addressed(dir.path(), &id, "json", payload).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);
    assert_eq!(count_tmp_files(dir.path()), 0);

    // 5. Direct `clean_orphan_tmp_files` removes only `.tmp` orphans without harming canonical JSON.
    let orphan = dir.path().join(".crashed-write.4242.0.tmp");
    fs::write(&orphan, b"partial").unwrap();
    assert_eq!(clean_orphan_tmp_files(dir.path()).unwrap(), 1);
    assert!(!orphan.exists());
    assert_eq!(fs::read(&target).unwrap(), payload);
}

#[test]
fn g55_dangling_head_detection_and_safe_recovery() {
    // Scenario A: Dangling head alongside a healthy head -> detect & safely remove ONLY dangling head.
    let dir = TempDir::new().unwrap();
    let journal = OperationJournal::open(dir.path()).unwrap();

    let main_oid = "1111111111111111111111111111111111111111".to_string();
    let mut seed_view = RepoView::default();
    seed_view.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved(main_oid.clone()),
    );
    let healthy_op = journal
        .commit_op(
            vec![],
            &seed_view,
            "g55-tester",
            "default",
            vec!["arks".into(), "commit".into()],
            "healthy head",
        )
        .unwrap();

    let baseline: JournalIntegrityReport = journal.verify_integrity().unwrap();
    assert!(
        baseline.findings.is_empty() && baseline.orphan_tmp_files.is_empty(),
        "{baseline:?}"
    );

    let dangling_id = "f".repeat(64);
    let dangling_head_path = journal_heads_dir(dir.path()).join(&dangling_id);
    write_atomic(&dangling_head_path, format!("{dangling_id}\n").as_bytes()).unwrap();

    let flagged: JournalIntegrityReport = journal.verify_integrity().unwrap();
    assert!(
        !flagged.findings.is_empty(),
        "dangling head must emit integrity findings: {flagged:?}"
    );
    assert!(
        !KineticStore::open(dir.path())
            .unwrap()
            .verify_integrity()
            .unwrap()
            .ok,
        "store verify_integrity().ok must be false when journal has a dangling head"
    );

    let removed = journal.recover_dangling_heads().unwrap();
    assert_eq!(removed, vec![dangling_id.clone()]);
    assert!(!dangling_head_path.exists());
    assert_eq!(
        journal.head_op_ids().unwrap(),
        vec![healthy_op.op_id.clone()]
    );

    let (heads, current_view) = journal.current_view().unwrap();
    assert_eq!(heads, vec![healthy_op.op_id.clone()]);
    assert_eq!(
        current_view.refs.get("refs/heads/main"),
        Some(&RefState::resolved(main_oid))
    );
    let recovered: JournalIntegrityReport = journal.verify_integrity().unwrap();
    assert!(
        recovered.findings.is_empty() && recovered.orphan_tmp_files.is_empty(),
        "journal must be healthy after dangling head recovery: {recovered:?}"
    );
    assert!(
        KineticStore::open(dir.path())
            .unwrap()
            .verify_integrity()
            .unwrap()
            .ok,
        "store verify_integrity().ok must be true after dangling head recovery"
    );

    // Scenario B: ALL heads are dangling (0 valid heads) -> MUST FAIL CLOSED and leave dir untouched!
    let dir_all_dangling = TempDir::new().unwrap();
    let journal_broken = OperationJournal::open(dir_all_dangling.path()).unwrap();
    let d1 = "a".repeat(64);
    let d2 = "b".repeat(64);
    let p1 = journal_heads_dir(dir_all_dangling.path()).join(&d1);
    let p2 = journal_heads_dir(dir_all_dangling.path()).join(&d2);
    write_atomic(&p1, format!("{d1}\n").as_bytes()).unwrap();
    write_atomic(&p2, format!("{d2}\n").as_bytes()).unwrap();

    let broken_report: JournalIntegrityReport = journal_broken.verify_integrity().unwrap();
    assert!(
        !broken_report.findings.is_empty(),
        "all-dangling heads must emit findings: {broken_report:?}"
    );

    let recover_res = journal_broken.recover_dangling_heads();
    assert!(
        recover_res.is_err(),
        "recover_dangling_heads MUST fail closed when 0 healthy heads exist"
    );
    assert!(
        p1.is_file() && p2.is_file(),
        "fail-closed recovery must leave dangling head files untouched"
    );
    assert_eq!(journal_broken.head_op_ids().unwrap(), vec![d1, d2]);
}

#[test]
fn g55_concurrent_32_worker_commit_gc_converge_undo_storm() {
    // Phase 1: 32-worker zero-loss Commit + aggressive `gc_journal(2)` + Converge/Reader storm.
    let dir = TempDir::new().unwrap();
    let journal = Arc::new(OperationJournal::open(dir.path()).unwrap());

    let main_oid = "0000000000000000000000000000000000000001".to_string();
    let mut seed_view = RepoView::default();
    seed_view.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved(main_oid.clone()),
    );
    let root_op = journal
        .commit_op(
            vec![],
            &seed_view,
            "seed",
            "default",
            vec!["arks".into(), "init".into()],
            "storm root",
        )
        .unwrap();

    const COMMITTERS: usize = 24;
    const GC_WORKERS: usize = 4;
    const CONVERGE_WORKERS: usize = 4;
    const TOTAL_WORKERS: usize = COMMITTERS + GC_WORKERS + CONVERGE_WORKERS;
    const MAX_OVERLAP_PASSES: usize = 500;

    let barrier = Arc::new(Barrier::new(TOTAL_WORKERS));
    let remaining_committers = Arc::new(AtomicUsize::new(COMMITTERS));
    let mut handles = Vec::with_capacity(TOTAL_WORKERS);

    // 24 concurrent committers committing unique refs.
    for w in 0..COMMITTERS {
        let j = Arc::clone(&journal);
        let b = Arc::clone(&barrier);
        let rem = Arc::clone(&remaining_committers);
        let root_id = root_op.op_id.clone();
        let base_view = seed_view.clone();
        handles.push(thread::spawn(move || {
            b.wait();
            let mut v = base_view;
            let oid = format!("{:040x}", w + 1000);
            v.refs.insert(
                format!("refs/heads/storm-{w:02}"),
                RefState::resolved(oid.clone()),
            );
            v.record_change_commit(&format!("storm-uid-{w:02}"), &oid, None);
            v.lease_epoch = (w as u64) + 1;
            j.commit_op(
                vec![root_id],
                &v,
                format!("committer-{w:02}"),
                format!("ws-{w:02}"),
                vec!["arks".into(), "commit".into()],
                format!("storm commit {w}"),
            )
            .unwrap();
            rem.fetch_sub(1, Ordering::Release);
        }));
    }

    // 4 concurrent GC workers hammering `gc_journal(2)` while committers remain active.
    for _ in 0..GC_WORKERS {
        let j = Arc::clone(&journal);
        let b = Arc::clone(&barrier);
        let rem = Arc::clone(&remaining_committers);
        handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                j.gc_journal(2).unwrap();
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    // 4 concurrent converge / op_log / preview_undo / verify_integrity workers.
    for idx in 0..CONVERGE_WORKERS {
        let j = Arc::clone(&journal);
        let b = Arc::clone(&barrier);
        let rem = Arc::clone(&remaining_committers);
        handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                match j.converge_heads(format!("converger-{idx}"), "default") {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected converge_heads error during storm: {other}");
                    }
                }
                match j.op_log(32) {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected op_log error during storm: {other}");
                    }
                }
                match j.preview_undo(1) {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected preview_undo error during storm: {other}");
                    }
                }
                match j.verify_integrity() {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected verify_integrity error during storm: {other}");
                    }
                }
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    // Every live head MUST load both op and view cleanly before & after convergence.
    assert_all_live_heads_loadable(&journal, "phase1 pre-converge");

    // Final convergence after the storm: ALL 24 committed refs MUST be present (0 lost commits!).
    let _ = journal
        .converge_heads("storm-integrator", "default")
        .unwrap();
    let (heads, converged) = journal.current_view().unwrap();
    assert_eq!(heads.len(), 1, "post-storm journal must converge to 1 head");
    assert_eq!(
        converged.refs.get("refs/heads/main"),
        Some(&RefState::resolved(main_oid.clone()))
    );
    for w in 0..COMMITTERS {
        let refname = format!("refs/heads/storm-{w:02}");
        let expected = format!("{:040x}", w + 1000);
        assert_eq!(
            converged.refs.get(&refname),
            Some(&RefState::resolved(expected)),
            "lost committer ref `{refname}` during 32-worker storm"
        );
    }

    // Verify `undo` cleanly reverses a post-storm probe op without losing any storm commit.
    let mut probe_view = converged.clone();
    probe_view.refs.insert(
        "refs/heads/undo-probe".into(),
        RefState::resolved("9999999999999999999999999999999999999999"),
    );
    journal
        .commit_op(
            heads,
            &probe_view,
            "storm-integrator",
            "default",
            vec!["arks".into(), "commit".into()],
            "post-storm undo probe",
        )
        .unwrap();
    let (_, after_undo) = journal.undo(1, "storm-integrator", "default").unwrap();
    assert!(!after_undo.refs.contains_key("refs/heads/undo-probe"));
    for w in 0..COMMITTERS {
        let refname = format!("refs/heads/storm-{w:02}");
        assert!(
            after_undo.refs.contains_key(&refname),
            "post-storm undo lost ref `{refname}`"
        );
    }

    assert_all_live_heads_loadable(&journal, "phase1 post-undo");
    assert_journal_healthy_and_clean(dir.path(), &journal, "phase1 post-storm");

    // Phase 2: 32-worker active View-Revival storm running concurrent `undo(1)` and
    // `restore_op()` workers alongside committers, `gc_journal(2)`, and readers to
    // directly stress-test P0-1 view-revival safety under aggressive GC.
    let revival_dir = TempDir::new().unwrap();
    let revival_journal = Arc::new(OperationJournal::open(revival_dir.path()).unwrap());

    let mut seed_views = Vec::with_capacity(4);
    let mut prev_revival: Vec<String> = Vec::new();
    let mut seed_tip_id = String::new();
    for step in 0..4usize {
        let mut v = RepoView::default();
        v.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(main_oid.clone()),
        );
        v.refs.insert(
            format!("refs/heads/revival-seed-{step}"),
            RefState::resolved(format!("{:040x}", step + 200)),
        );
        let op = revival_journal
            .commit_op(
                prev_revival,
                &v,
                "revival-seed",
                "default",
                vec!["arks".into(), "commit".into()],
                format!("revival seed {step}"),
            )
            .unwrap();
        prev_revival = vec![op.op_id.clone()];
        seed_tip_id = op.op_id;
        seed_views.push(v);
    }
    let seed_views = Arc::new(seed_views);

    const REVIVAL_COMMITTERS: usize = 16;
    const UNDO_WORKERS: usize = 4;
    const RESTORE_WORKERS: usize = 4;
    const REVIVAL_GC_WORKERS: usize = 4;
    const REVIVAL_CONVERGE_WORKERS: usize = 4;
    const REVIVAL_TOTAL_WORKERS: usize = REVIVAL_COMMITTERS
        + UNDO_WORKERS
        + RESTORE_WORKERS
        + REVIVAL_GC_WORKERS
        + REVIVAL_CONVERGE_WORKERS;

    let revival_barrier = Arc::new(Barrier::new(REVIVAL_TOTAL_WORKERS));
    let revival_remaining = Arc::new(AtomicUsize::new(REVIVAL_COMMITTERS));
    let successful_revivals = Arc::new(AtomicUsize::new(0));
    let mut revival_handles = Vec::with_capacity(REVIVAL_TOTAL_WORKERS);

    // 16 committers pushing 3-step chains (including deliberate revivals of historical views).
    for w in 0..REVIVAL_COMMITTERS {
        let j = Arc::clone(&revival_journal);
        let b = Arc::clone(&revival_barrier);
        let rem = Arc::clone(&revival_remaining);
        let views = Arc::clone(&seed_views);
        let mut parent_id = seed_tip_id.clone();
        revival_handles.push(thread::spawn(move || {
            b.wait();
            for step in 0..3usize {
                let view = if step == 1 {
                    views[w % views.len()].clone()
                } else {
                    let mut v = views[0].clone();
                    let oid = format!("{:040x}", 2000 + w * 10 + step);
                    v.refs.insert(
                        format!("refs/heads/revival-{w:02}-{step}"),
                        RefState::resolved(oid.clone()),
                    );
                    v.record_change_commit(&format!("revival-uid-{w:02}-{step}"), &oid, None);
                    v.lease_epoch = (w * 10 + step + 1) as u64;
                    v
                };
                let op = j
                    .commit_op(
                        vec![parent_id],
                        &view,
                        format!("revival-committer-{w:02}"),
                        format!("ws-revival-{w:02}"),
                        vec!["arks".into(), "commit".into()],
                        format!("revival storm commit {w}-{step}"),
                    )
                    .unwrap();
                parent_id = op.op_id;
                thread::sleep(Duration::from_millis(2));
            }
            rem.fetch_sub(1, Ordering::Release);
        }));
    }

    // 4 active `undo(1)` view-revival workers.
    for idx in 0..UNDO_WORKERS {
        let j = Arc::clone(&revival_journal);
        let b = Arc::clone(&revival_barrier);
        let rem = Arc::clone(&revival_remaining);
        let revivals = Arc::clone(&successful_revivals);
        revival_handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                match j.undo(1, format!("undoer-{idx}"), "default") {
                    Ok(_) => {
                        revivals.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected undo(1) error during view-revival storm: {other}");
                    }
                }
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    // 4 active `restore_op()` view-revival workers targeting the oldest surviving op at GC edge.
    for idx in 0..RESTORE_WORKERS {
        let j = Arc::clone(&revival_journal);
        let b = Arc::clone(&revival_barrier);
        let rem = Arc::clone(&revival_remaining);
        let revivals = Arc::clone(&successful_revivals);
        revival_handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                match j.op_log(6) {
                    Ok(log) => {
                        if let Some(target) = log.last() {
                            match j.restore_op(
                                &target.op_id,
                                format!("restorer-{idx}"),
                                "default",
                            ) {
                                Ok(_) => {
                                    revivals.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(ref err) if is_transient_not_found(err) => {}
                                Err(other) => {
                                    panic!(
                                        "unexpected restore_op error during view-revival storm: {other}"
                                    );
                                }
                            }
                        }
                    }
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected op_log error in restorer during storm: {other}");
                    }
                }
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    // 4 aggressive `gc_journal(2)` workers racing directly against undo/restore view revivals.
    for _ in 0..REVIVAL_GC_WORKERS {
        let j = Arc::clone(&revival_journal);
        let b = Arc::clone(&revival_barrier);
        let rem = Arc::clone(&revival_remaining);
        revival_handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                j.gc_journal(2).unwrap();
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    // 4 concurrent converge / reader workers.
    for idx in 0..REVIVAL_CONVERGE_WORKERS {
        let j = Arc::clone(&revival_journal);
        let b = Arc::clone(&revival_barrier);
        let rem = Arc::clone(&revival_remaining);
        revival_handles.push(thread::spawn(move || {
            b.wait();
            let mut passes = 0usize;
            while (rem.load(Ordering::Acquire) > 0 && passes < MAX_OVERLAP_PASSES) || passes < 4 {
                match j.converge_heads(format!("revival-converger-{idx}"), "default") {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!(
                            "unexpected converge_heads error during view-revival storm: {other}"
                        );
                    }
                }
                match j.op_log(32) {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected op_log error during view-revival storm: {other}");
                    }
                }
                match j.preview_undo(1) {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!("unexpected preview_undo error during view-revival storm: {other}");
                    }
                }
                match j.verify_integrity() {
                    Ok(_) => {}
                    Err(ref err) if is_transient_not_found(err) => {}
                    Err(other) => {
                        panic!(
                            "unexpected verify_integrity error during view-revival storm: {other}"
                        );
                    }
                }
                passes += 1;
                thread::sleep(Duration::from_millis(1));
            }
        }));
    }

    for h in revival_handles {
        h.join().unwrap();
    }

    assert!(
        successful_revivals.load(Ordering::Acquire) > 0,
        "at least one concurrent undo(1)/restore_op() revival must succeed during view-revival storm"
    );
    assert_all_live_heads_loadable(&revival_journal, "phase2 pre-converge");
    let _ = revival_journal
        .converge_heads("revival-integrator", "default")
        .unwrap();
    let (revival_heads, _) = revival_journal.current_view().unwrap();
    assert_eq!(
        revival_heads.len(),
        1,
        "post-revival-storm journal must converge to 1 head"
    );
    assert_all_live_heads_loadable(&revival_journal, "phase2 post-converge");
    assert_journal_healthy_and_clean(revival_dir.path(), &revival_journal, "phase2 post-storm");
}

#[test]
fn g55_cross_process_commit_and_gc_zero_loss() {
    // Re-entrant child-process mode when invoked by the parent coordinator below.
    if let (Ok(git_dir), Ok(role), Ok(worker_str)) = (
        std::env::var("ARKS_G55_PROC_GIT_DIR"),
        std::env::var("ARKS_G55_PROC_ROLE"),
        std::env::var("ARKS_G55_PROC_WORKER"),
    ) {
        let worker: usize = worker_str.parse().unwrap();
        let journal = OperationJournal::open(&git_dir).unwrap();
        match role.as_str() {
            "committer" => {
                let root_op = std::env::var("ARKS_G55_PROC_ROOT_OP").unwrap();
                thread::sleep(Duration::from_millis((worker as u64) * 8));
                let mut view = RepoView::default();
                view.refs.insert(
                    "refs/heads/main".into(),
                    RefState::resolved("0000000000000000000000000000000000000001"),
                );
                let oid = format!("{:040x}", worker + 7000);
                view.refs.insert(
                    format!("refs/heads/xproc-{worker:02}"),
                    RefState::resolved(oid.clone()),
                );
                view.record_change_commit(&format!("xproc-uid-{worker:02}"), &oid, None);
                view.lease_epoch = (worker as u64) + 1;
                journal
                    .commit_op(
                        vec![root_op],
                        &view,
                        format!("xproc-committer-{worker:02}"),
                        format!("ws-xproc-{worker:02}"),
                        vec!["arks".into(), "commit".into()],
                        format!("cross-process commit {worker}"),
                    )
                    .unwrap();
            }
            "gc" => {
                let done_file = PathBuf::from(std::env::var("ARKS_G55_PROC_DONE_FILE").unwrap());
                let mut passes = 0usize;
                while (!done_file.exists() && passes < 100) || passes < 4 {
                    journal.gc_journal(2).unwrap();
                    passes += 1;
                    thread::sleep(Duration::from_millis(8));
                }
            }
            other => panic!("unexpected ARKS_G55_PROC_ROLE `{other}`"),
        }
        return;
    }

    // Parent coordinator: seed a 3-op history so GC immediately has old ops to prune,
    // then spawn 8 independent OS child processes (6 committers + 2 GC runners).
    let dir = TempDir::new().unwrap();
    let repo = init_repo(dir.path());
    let common = repo.common_dir().to_path_buf();
    let journal = OperationJournal::open(&common).unwrap();

    let main_oid = "0000000000000000000000000000000000000001".to_string();
    let mut prev: Vec<String> = Vec::new();
    let mut root_op_id = String::new();
    for step in 0..3usize {
        let mut seed = RepoView::default();
        seed.refs.insert(
            "refs/heads/main".into(),
            RefState::resolved(main_oid.clone()),
        );
        if step < 2 {
            seed.refs.insert(
                format!("refs/heads/seed-{step}"),
                RefState::resolved(format!("{:040x}", step + 10)),
            );
        }
        let op = journal
            .commit_op(
                prev,
                &seed,
                "xproc-seed",
                "default",
                vec!["arks".into(), "init".into()],
                format!("xproc seed {step}"),
            )
            .unwrap();
        prev = vec![op.op_id.clone()];
        root_op_id = op.op_id;
    }

    const XPROC_COMMITTERS: usize = 6;
    const XPROC_GC_RUNNERS: usize = 2;
    let done_file = dir.path().join("xproc-committers.done");
    let exe = std::env::current_exe().unwrap();

    let mut gc_children = Vec::with_capacity(XPROC_GC_RUNNERS);
    for worker in 0..XPROC_GC_RUNNERS {
        let child = Command::new(&exe)
            .args([
                "--exact",
                "g55_cross_process_commit_and_gc_zero_loss",
                "--nocapture",
            ])
            .env("ARKS_G55_PROC_GIT_DIR", &common)
            .env("ARKS_G55_PROC_ROLE", "gc")
            .env("ARKS_G55_PROC_WORKER", worker.to_string())
            .env("ARKS_G55_PROC_DONE_FILE", &done_file)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        gc_children.push((worker, child));
    }

    let mut committer_children = Vec::with_capacity(XPROC_COMMITTERS);
    for worker in 0..XPROC_COMMITTERS {
        let child = Command::new(&exe)
            .args([
                "--exact",
                "g55_cross_process_commit_and_gc_zero_loss",
                "--nocapture",
            ])
            .env("ARKS_G55_PROC_GIT_DIR", &common)
            .env("ARKS_G55_PROC_ROLE", "committer")
            .env("ARKS_G55_PROC_WORKER", worker.to_string())
            .env("ARKS_G55_PROC_ROOT_OP", &root_op_id)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        committer_children.push((worker, child));
    }

    // Wait for all committers first, signal GC runners to exit cleanly, and collect
    // all exit statuses before asserting so zero orphan child processes remain on failure.
    let mut committer_outputs = Vec::with_capacity(XPROC_COMMITTERS);
    for (worker, child) in committer_children {
        committer_outputs.push((worker, child.wait_with_output().unwrap()));
    }
    fs::write(&done_file, b"done\n").unwrap();
    let mut gc_outputs = Vec::with_capacity(XPROC_GC_RUNNERS);
    for (worker, child) in gc_children {
        gc_outputs.push((worker, child.wait_with_output().unwrap()));
    }

    for (worker, out) in committer_outputs {
        assert!(
            out.status.success(),
            "cross-PID committer {worker} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for (worker, out) in gc_outputs {
        assert!(
            out.status.success(),
            "cross-PID GC runner {worker} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    assert_eq!(
        journal.head_op_ids().unwrap().len(),
        XPROC_COMMITTERS,
        "expected all {XPROC_COMMITTERS} cross-PID heads present before convergence"
    );
    assert_all_live_heads_loadable(&journal, "cross-process pre-converge");
    assert_journal_healthy_and_clean(&common, &journal, "cross-process pre-converge");

    // Converge all 6 cross-PID heads -> ALL 6 commits must survive with zero loss.
    let (_, converged) = journal
        .converge_heads("xproc-integrator", "default")
        .unwrap()
        .expect("must converge 6 concurrent cross-PID heads");
    assert_eq!(journal.head_op_ids().unwrap().len(), 1);
    assert_eq!(
        converged.refs.get("refs/heads/main"),
        Some(&RefState::resolved(main_oid))
    );
    for worker in 0..XPROC_COMMITTERS {
        let key = format!("refs/heads/xproc-{worker:02}");
        let expected = format!("{:040x}", worker + 7000);
        assert_eq!(
            converged.refs.get(&key),
            Some(&RefState::resolved(expected)),
            "cross-PID commit `{key}` lost during concurrent GC"
        );
    }
    assert_eq!(converged.lease_epoch, XPROC_COMMITTERS as u64);

    assert_all_live_heads_loadable(&journal, "cross-process post-converge");
    assert_journal_healthy_and_clean(&common, &journal, "cross-process post-converge");
    let store_report = KineticStore::open(&common)
        .unwrap()
        .verify_integrity()
        .unwrap();
    assert!(
        store_report.ok
            && store_report.findings.is_empty()
            && store_report.orphan_tmp_files.is_empty(),
        "post-cross-process store integrity must be clean: {store_report:?}"
    );
}
