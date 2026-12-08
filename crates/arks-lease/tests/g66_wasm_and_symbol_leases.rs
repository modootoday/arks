//! Gate G66 tests: pure WASM-compatible intent lease rules, symbol-level leases,
//! deterministic merge-order planning, and durable `intent.json` persistence.

use arks_lease::{
    IntentLeaseRecord, LeaseError, MergeCandidate, PREFIX_INTENT_SYMBOL, SymbolLeaseRef,
    check_intent_conflicts_pure, compute_merge_order, intent_symbol, parse_symbol_ref,
};

fn mk_rec(resource_id: &str, holder: &str, ws: &str, expires_at_ms: u64) -> IntentLeaseRecord {
    IntentLeaseRecord {
        resource_id: resource_id.to_string(),
        holder: holder.to_string(),
        workspace_id: ws.to_string(),
        journal_epoch: 1,
        expires_at_ms,
        intent_summary: "test".to_string(),
        lane: None,
    }
}

#[test]
fn parse_and_canonicalize_symbol_refs_strictly() {
    let parsed = parse_symbol_ref("src/lib.rs#fn:alpha").unwrap();
    assert_eq!(
        parsed,
        SymbolLeaseRef {
            path: "src/lib.rs".into(),
            kind: "fn".into(),
            name: "alpha".into(),
        }
    );
    assert_eq!(
        parsed.canonical_resource_id(),
        format!("{PREFIX_INTENT_SYMBOL}src/lib.rs#fn:alpha")
    );

    let prefixed = parse_symbol_ref("symbol:./crates\\core/src/mod.rs#impl:Foo<T>::bar-1").unwrap();
    assert_eq!(prefixed.path, "crates/core/src/mod.rs");
    assert_eq!(prefixed.kind, "impl");
    assert_eq!(prefixed.name, "Foo<T>::bar-1");
    assert_eq!(
        intent_symbol("crates/core/src/mod.rs#impl:Foo<T>::bar-1").unwrap(),
        "symbol:crates/core/src/mod.rs#impl:Foo<T>::bar-1"
    );

    let invalid = [
        "",
        "src/lib.rs",
        "src/lib.rs#fn",
        "src/lib.rs#:alpha",
        "src/lib.rs#fn:",
        "#fn:alpha",
        "symbol: src/lib.rs#fn:alpha",
        "path:src/lib.rs#fn:alpha",
        "../escape.rs#fn:alpha",
        "/abs/src/lib.rs#fn:alpha",
        "C:\\src\\lib.rs#fn:alpha",
        "src/lib.rs#fn:bad name",
        "src/lib.rs#fn:alpha\0evil",
        "src/lib.rs#fn/bad:alpha",
    ];
    for bad in invalid {
        let err = parse_symbol_ref(bad).unwrap_err();
        assert!(
            matches!(err, LeaseError::InvalidPath(_)),
            "expected InvalidPath for {bad:?}, got {err:?}"
        );
    }
}

#[test]
fn pure_conflict_checker_handles_disjoint_symbols_collisions_and_path_overlaps() {
    let now = 10_000;
    let records = vec![
        mk_rec(
            "symbol:src/lib.rs#fn:alpha",
            "agent-a",
            "ws-a",
            now + 60_000,
        ),
        mk_rec("path:crates/auth", "agent-b", "ws-b", now + 60_000),
        mk_rec("change:01abc123", "agent-b", "ws-b", now + 60_000),
        mk_rec("symbol:src/old.rs#fn:stale", "agent-z", "ws-z", now),
    ];

    // Disjoint symbol in the exact same file succeeds!
    assert!(
        check_intent_conflicts_pure(
            &records,
            "agent-c",
            &[],
            &["src/lib.rs#fn:beta".into()],
            None,
            now
        )
        .is_ok()
    );

    // Same holder re-checking own symbol or overlapping path succeeds.
    assert!(
        check_intent_conflicts_pure(
            &records,
            "agent-a",
            &["src/lib.rs".into()],
            &["symbol:src/lib.rs#fn:alpha".into()],
            None,
            now
        )
        .is_ok()
    );

    // Expired lease does not conflict.
    assert!(
        check_intent_conflicts_pure(
            &records,
            "agent-c",
            &[],
            &["src/old.rs#fn:stale".into()],
            None,
            now
        )
        .is_ok()
    );

    // Same symbol held by another agent fails closed with structured diagnostic.
    let err_sym = check_intent_conflicts_pure(
        &records,
        "agent-c",
        &[],
        &["src/lib.rs#fn:alpha".into()],
        None,
        now,
    )
    .unwrap_err();
    assert_eq!(err_sym.requested_resource, "symbol:src/lib.rs#fn:alpha");
    assert_eq!(err_sym.held_resource, "symbol:src/lib.rs#fn:alpha");
    assert_eq!(err_sym.holder, "agent-a");
    assert_eq!(err_sym.workspace_id, "ws-a");

    // Path claim overlapping held symbol (same file or ancestor directory) fails closed.
    let err_path_file =
        check_intent_conflicts_pure(&records, "agent-c", &["src/lib.rs".into()], &[], None, now)
            .unwrap_err();
    assert_eq!(err_path_file.held_resource, "symbol:src/lib.rs#fn:alpha");
    assert_eq!(err_path_file.holder, "agent-a");

    let err_path_dir =
        check_intent_conflicts_pure(&records, "agent-c", &["src".into()], &[], None, now)
            .unwrap_err();
    assert_eq!(err_path_dir.held_resource, "symbol:src/lib.rs#fn:alpha");

    // Symbol claim inside active ancestor path lease fails closed.
    let err_sym_under_path = check_intent_conflicts_pure(
        &records,
        "agent-c",
        &[],
        &["crates/auth/src/jwt.rs#fn:verify".into()],
        None,
        now,
    )
    .unwrap_err();
    assert_eq!(err_sym_under_path.held_resource, "path:crates/auth");
    assert_eq!(err_sym_under_path.holder, "agent-b");

    // ChangeUid collision fails closed.
    let err_chg = check_intent_conflicts_pure(&records, "agent-c", &[], &[], Some("01ABC123"), now)
        .unwrap_err();
    assert_eq!(err_chg.held_resource, "change:01abc123");
    assert_eq!(err_chg.holder, "agent-b");
}

#[test]
fn compute_merge_order_groups_disjoint_symbols_serializes_overlaps_and_detects_cycles() {
    // 1. Disjoint symbols in the same file + disjoint path merge in one parallel batch.
    let parallel = compute_merge_order(&[
        MergeCandidate {
            id: "chg-c".into(),
            depends_on: vec![],
            touched_paths: vec!["docs/readme.md".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "chg-b".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#fn:beta".into()],
        },
        MergeCandidate {
            id: "chg-a".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#fn:alpha".into()],
        },
    ]);
    assert_eq!(parallel.batches, vec![vec!["chg-a", "chg-b", "chg-c"]]);
    assert!(parallel.serial_edges.is_empty());
    assert!(parallel.cycle_nodes.is_empty());

    // 2. Overlapping symbol and path-vs-symbol serialize deterministically regardless of input order.
    let overlapping_a = vec![
        MergeCandidate {
            id: "c3".into(),
            depends_on: vec![],
            touched_paths: vec!["src/lib.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "c2".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#fn:alpha".into()],
        },
        MergeCandidate {
            id: "c1".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#fn:alpha".into()],
        },
        MergeCandidate {
            id: "c4".into(),
            depends_on: vec!["c1".into()],
            touched_paths: vec!["other/file.rs".into()],
            touched_symbols: vec![],
        },
    ];
    let mut overlapping_rev = overlapping_a.clone();
    overlapping_rev.reverse();

    let plan_fwd = compute_merge_order(&overlapping_a);
    let plan_rev = compute_merge_order(&overlapping_rev);
    assert_eq!(
        plan_fwd, plan_rev,
        "merge order must be input-order independent"
    );
    assert_eq!(
        plan_fwd.batches,
        vec![vec!["c1"], vec!["c2", "c4"], vec!["c3"]]
    );
    assert!(plan_fwd.serial_edges.contains(&("c1".into(), "c2".into())));
    assert!(plan_fwd.serial_edges.contains(&("c1".into(), "c3".into())));
    assert!(plan_fwd.serial_edges.contains(&("c2".into(), "c3".into())));
    assert!(plan_fwd.serial_edges.contains(&("c1".into(), "c4".into())));
    assert!(plan_fwd.cycle_nodes.is_empty());

    // 3. Explicit dependency cycle fails closed by surfacing all unschedulable nodes.
    let cyclic = compute_merge_order(&[
        MergeCandidate {
            id: "ok-root".into(),
            depends_on: vec![],
            touched_paths: vec!["a.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "cyc-a".into(),
            depends_on: vec!["cyc-b".into()],
            touched_paths: vec!["b.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "cyc-b".into(),
            depends_on: vec!["cyc-a".into()],
            touched_paths: vec!["c.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "blocked".into(),
            depends_on: vec!["cyc-b".into()],
            touched_paths: vec!["d.rs".into()],
            touched_symbols: vec![],
        },
    ]);
    assert_eq!(cyclic.batches, vec![vec!["ok-root"]]);
    assert_eq!(cyclic.cycle_nodes, vec!["blocked", "cyc-a", "cyc-b"]);
}

#[cfg(feature = "fs")]
#[test]
fn durable_intent_store_persists_symbol_leases_and_enforces_cross_scope_conflicts() {
    use arks_lease::{IntentLeaseStore, intent_leases_path, now_ms};
    use std::time::Duration;
    use tempfile::TempDir;

    let dir = TempDir::new().unwrap();
    let mut store = IntentLeaseStore::open(dir.path()).unwrap();

    // Two agents hold disjoint symbols in the same file concurrently.
    let rec_a = store
        .acquire_symbol(
            "src/lib.rs#fn:alpha",
            "agent-a",
            "ws-a",
            1,
            Duration::from_secs(120),
            "refactor alpha",
        )
        .unwrap();
    assert_eq!(
        rec_a.resource_id,
        format!("{PREFIX_INTENT_SYMBOL}src/lib.rs#fn:alpha")
    );
    assert_eq!(
        rec_a.symbol_ref().unwrap(),
        SymbolLeaseRef {
            path: "src/lib.rs".into(),
            kind: "fn".into(),
            name: "alpha".into(),
        }
    );

    let rec_b = store
        .acquire_symbol(
            "src/lib.rs#fn:beta",
            "agent-b",
            "ws-b",
            2,
            Duration::from_secs(120),
            "refactor beta",
        )
        .unwrap();
    assert_eq!(rec_b.resource_id, "symbol:src/lib.rs#fn:beta");

    // Overlapping symbol claim by a third agent fails closed.
    let err_same = store
        .acquire_symbol(
            "src/lib.rs#fn:alpha",
            "agent-c",
            "ws-c",
            3,
            Duration::from_secs(60),
            "collide",
        )
        .unwrap_err();
    assert!(matches!(err_same, LeaseError::AlreadyHeld { .. }));

    // Whole-file or ancestor path claim by a third agent collides with held symbol lease.
    assert!(matches!(
        store.acquire_path(
            "src/lib.rs",
            "agent-c",
            "ws-c",
            4,
            Duration::from_secs(60),
            "file"
        ),
        Err(LeaseError::AlreadyHeld { .. })
    ));
    assert!(matches!(
        store.acquire_path("src", "agent-c", "ws-c", 5, Duration::from_secs(60), "dir"),
        Err(LeaseError::AlreadyHeld { .. })
    ));

    // Verify durable persistence under `<common_dir>/arks/leases/intent.json`.
    let intent_file = intent_leases_path(dir.path());
    assert!(intent_file.is_file());
    let mut reopened = IntentLeaseStore::open(dir.path()).unwrap();
    assert_eq!(reopened.list_active().len(), 2);

    // `check_conflicts_full_at` and `check_conflicts_with_symbols_at` agree.
    assert!(
        reopened
            .check_conflicts_full_at(
                "agent-c",
                &[],
                &["src/lib.rs#fn:gamma".into()],
                None,
                now_ms()
            )
            .is_ok()
    );
    assert!(matches!(
        reopened.check_conflicts_with_symbols_at(
            "agent-c",
            &[],
            &["src/lib.rs#fn:beta".into()],
            None,
            now_ms()
        ),
        Err(LeaseError::AlreadyHeld { .. })
    ));

    // Wrong holder cannot release; owner can release, unblocking agent-c.
    assert!(matches!(
        reopened.release("symbol:src/lib.rs#fn:alpha", "agent-b"),
        Err(LeaseError::NotHeld { .. })
    ));
    reopened
        .release("symbol:./src/lib.rs#fn:alpha", "agent-a")
        .unwrap();
    reopened
        .acquire_symbol(
            "src/lib.rs#fn:alpha",
            "agent-c",
            "ws-c",
            6,
            Duration::from_secs(60),
            "takeover",
        )
        .unwrap();

    // Path lease blocks acquiring symbol underneath it.
    reopened
        .acquire_path(
            "crates/net",
            "agent-d",
            "ws-d",
            7,
            Duration::from_secs(60),
            "net work",
        )
        .unwrap();
    assert!(matches!(
        reopened.acquire_symbol(
            "crates/net/src/lib.rs#fn:connect",
            "agent-e",
            "ws-e",
            8,
            Duration::from_secs(60),
            "net sym",
        ),
        Err(LeaseError::AlreadyHeld { .. })
    ));
}

#[test]
fn drive_prefix_segments_git_dots_expanded_symbol_chars_and_hierarchy_overlap() {
    use arks_lease::{rules::symbols_overlap, validate_rel_prefix};

    // 1. Nested drive prefixes and trailing dots/spaces on `.git` / `..` MUST be rejected.
    for bad_path in [
        "./C:/secret",
        "sub/D:evil",
        ".\\E:\\secret.rs",
        ".git",
        ".git.",
        ".git ",
        "src/.GIT.../config",
        "...",
        ".. .",
        "src/.. ./escape",
    ] {
        assert!(
            matches!(
                validate_rel_prefix(bad_path),
                Err(LeaseError::InvalidPath(_))
            ),
            "expected InvalidPath for validate_rel_prefix({bad_path:?})"
        );
    }

    // 2. Expanded symbol characters from `extract_symbols` are accepted while `#`, `..`,
    //    control chars, whitespace, and empty kind/name remain strictly rejected.
    for ok_sym in [
        "pkg/server.go#import:net/http",
        "web/client.ts#import:./clock",
        "web/client.ts#import:@scope/pkg",
        "src/lib.rs#use:std::collections::{BTreeMap,HashMap}",
        "src/lib.rs#impl:Display_for_&[u8]",
        "src/lib.rs#fn:op=(a+b)*~1",
    ] {
        assert!(
            parse_symbol_ref(ok_sym).is_ok(),
            "expected valid symbol ref for {ok_sym:?}"
        );
    }
    for bad_sym in [
        "./C:/secret.rs#fn:alpha",
        "sub/D:evil.rs#fn:alpha",
        "src/lib.rs#fn:a..b",
        "src/lib.rs#fn:a#b",
        "src/lib.rs#fn:a\x07b",
        "src/lib.rs#fn:a\tb",
        "src/lib.rs#:alpha",
        "src/lib.rs#fn:",
    ] {
        assert!(
            matches!(parse_symbol_ref(bad_sym), Err(LeaseError::InvalidPath(_))),
            "expected InvalidPath for parse_symbol_ref({bad_sym:?})"
        );
    }

    // 3. Container/member symbol hierarchy overlap (`symbols_overlap`, `check_intent_conflicts_pure`,
    //    and `compute_merge_order`).
    let impl_eng = parse_symbol_ref("src/lib.rs#impl:Engine").unwrap();
    let fn_alpha = parse_symbol_ref("src/lib.rs#fn:Engine::alpha").unwrap();
    let fn_beta = parse_symbol_ref("src/lib.rs#fn:Engine::beta").unwrap();
    let cls_worker = parse_symbol_ref("pkg/w.py#class:Worker").unwrap();
    let def_run = parse_symbol_ref("pkg/w.py#def:Worker.run").unwrap();
    let trait_runner = parse_symbol_ref("src/lib.rs#trait:Runner").unwrap();
    let fn_start = parse_symbol_ref("src/lib.rs#fn:Runner::start").unwrap();
    let mod_helpers = parse_symbol_ref("src/lib.rs#mod:helpers").unwrap();
    let fn_ping = parse_symbol_ref("src/lib.rs#fn:helpers::ping").unwrap();

    assert!(symbols_overlap(&impl_eng, &fn_alpha));
    assert!(symbols_overlap(&fn_alpha, &impl_eng));
    assert!(!symbols_overlap(&fn_alpha, &fn_beta));
    assert!(symbols_overlap(&cls_worker, &def_run));
    assert!(symbols_overlap(&trait_runner, &fn_start));
    assert!(symbols_overlap(&mod_helpers, &fn_ping));

    let now = 10_000;
    let records = vec![
        mk_rec(
            "symbol:src/lib.rs#impl:Engine",
            "agent-a",
            "ws-a",
            now + 60_000,
        ),
        mk_rec(
            "symbol:pkg/w.py#def:Worker.run",
            "agent-a",
            "ws-a",
            now + 60_000,
        ),
    ];
    let err_member = check_intent_conflicts_pure(
        &records,
        "agent-b",
        &[],
        &["src/lib.rs#fn:Engine::alpha".into()],
        None,
        now,
    )
    .unwrap_err();
    assert_eq!(err_member.held_resource, "symbol:src/lib.rs#impl:Engine");
    let err_container = check_intent_conflicts_pure(
        &records,
        "agent-b",
        &[],
        &["pkg/w.py#class:Worker".into()],
        None,
        now,
    )
    .unwrap_err();
    assert_eq!(
        err_container.held_resource,
        "symbol:pkg/w.py#def:Worker.run"
    );

    // Hierarchy overlap MUST serialize in `compute_merge_order` too!
    let hier_plan = compute_merge_order(&[
        MergeCandidate {
            id: "c1".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#impl:Engine".into()],
        },
        MergeCandidate {
            id: "c2".into(),
            depends_on: vec![],
            touched_paths: vec![],
            touched_symbols: vec!["src/lib.rs#fn:Engine::alpha".into()],
        },
    ]);
    assert_eq!(hier_plan.batches, vec![vec!["c1"], vec!["c2"]]);
    assert!(hier_plan.serial_edges.contains(&("c1".into(), "c2".into())));

    // 4. Malformed persisted active `symbol:` record MUST fail closed (never silently skipped).
    let corrupt_records = vec![mk_rec(
        "symbol:corrupt_without_hash_or_kind",
        "agent-a",
        "ws-a",
        now + 60_000,
    )];
    let err_corrupt = check_intent_conflicts_pure(
        &corrupt_records,
        "agent-b",
        &[],
        &["src/lib.rs#fn:alpha".into()],
        None,
        now,
    )
    .unwrap_err();
    assert_eq!(
        err_corrupt.held_resource,
        "symbol:corrupt_without_hash_or_kind"
    );

    // 5. Duplicate candidate IDs in `compute_merge_order` are merged deterministically
    //    (unioning `depends_on`, `touched_paths`, `touched_symbols`) independent of input order.
    let dup_fwd = vec![
        MergeCandidate {
            id: "c0".into(),
            depends_on: vec![],
            touched_paths: vec!["src/base.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "c1".into(),
            depends_on: vec!["c0".into()],
            touched_paths: vec!["src/a.rs".into()],
            touched_symbols: vec![],
        },
        MergeCandidate {
            id: "c1".into(),
            depends_on: vec![],
            touched_paths: vec!["src/b.rs".into()],
            touched_symbols: vec!["src/lib.rs#fn:alpha".into()],
        },
        MergeCandidate {
            id: "c2".into(),
            depends_on: vec![],
            touched_paths: vec!["src/a.rs".into()],
            touched_symbols: vec![],
        },
    ];
    let mut dup_rev = dup_fwd.clone();
    dup_rev.reverse();
    let plan_dup_fwd = compute_merge_order(&dup_fwd);
    let plan_dup_rev = compute_merge_order(&dup_rev);
    assert_eq!(plan_dup_fwd, plan_dup_rev);
    // `c1` depends on `c0` AND overlaps `c2` on `src/a.rs`: c0 & c2 in wave 1, c1 in wave 2!
    assert_eq!(plan_dup_fwd.batches, vec![vec!["c0", "c2"], vec!["c1"]]);
    assert!(
        plan_dup_fwd
            .serial_edges
            .contains(&("c0".into(), "c1".into()))
    );
}
