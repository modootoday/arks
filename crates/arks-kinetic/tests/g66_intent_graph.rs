//! Wave 5B (`G66`) integration tests for SemanticIntentGraph, symbol-level leases
//! in `$GIT_COMMON_DIR/arks/leases/intent.json`, and symbol-guided AST `K-Merge`.

use std::time::Duration;

use arks_kinetic::intent_graph::{
    SemanticIntentGraph, SymbolGuidedMergeOutcome, merge_files_with_symbol_leases,
};
use arks_lease::{IntentLeaseStore, intent_leases_path};

#[test]
fn disjoint_same_file_symbol_leases_auto_merge_via_ast_k_merge() {
    let dir = tempfile::tempdir().expect("tempdir");
    let common_dir = dir.path();

    let base = b"\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}
";
    let agent_a = b"\
pub fn alpha() -> i32 {
    10
}

pub fn beta() -> i32 {
    2
}
";
    let agent_b = b"\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    20
}
";

    let mut graph = SemanticIntentGraph::new();
    let spans = graph
        .index_file("src/lib.rs", base)
        .expect("extract symbols");
    assert_eq!(spans.len(), 2);
    assert!(graph.find_symbol("src/lib.rs#fn:alpha").is_some());
    assert!(graph.find_symbol("src/lib.rs#fn:beta").is_some());

    // Two concurrent agents acquire disjoint symbol leases in the SAME file.
    let rec_a = graph
        .acquire_symbol_lease(
            common_dir,
            "src/lib.rs#fn:alpha",
            "agent-a",
            "ws-a",
            1,
            Duration::from_secs(120),
            "refactor alpha",
        )
        .expect("acquire alpha");
    assert_eq!(rec_a.resource_id, "symbol:src/lib.rs#fn:alpha");

    let rec_b = graph
        .acquire_symbol_lease(
            common_dir,
            "src/lib.rs#fn:beta",
            "agent-b",
            "ws-b",
            2,
            Duration::from_secs(120),
            "refactor beta",
        )
        .expect("acquire beta");
    assert_eq!(rec_b.resource_id, "symbol:src/lib.rs#fn:beta");
    assert!(intent_leases_path(common_dir).is_file());

    // Merging both disjoint symbol edits succeeds automatically via AST K-Merge.
    let outcome = merge_files_with_symbol_leases(
        common_dir,
        "src/lib.rs",
        base,
        "agent-a",
        agent_a,
        "agent-b",
        agent_b,
    )
    .expect("merge");

    match outcome {
        SymbolGuidedMergeOutcome::Merged {
            bytes,
            agent_a_symbols,
            agent_b_symbols,
        } => {
            let text = String::from_utf8(bytes).expect("utf8");
            assert!(text.contains("10"), "{text}");
            assert!(text.contains("20"), "{text}");
            assert_eq!(agent_a_symbols, vec!["src/lib.rs#fn:alpha"]);
            assert_eq!(agent_b_symbols, vec!["src/lib.rs#fn:beta"]);
        }
        other => panic!("expected clean AST merge, got {other:?}"),
    }
}

#[test]
fn overlapping_symbol_lease_and_unauthorized_symbol_edit_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let common_dir = dir.path();

    let base = b"\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}
";
    let mut graph = SemanticIntentGraph::new();
    graph.index_file("src/lib.rs", base).expect("index");

    graph
        .acquire_symbol_lease(
            common_dir,
            "src/lib.rs#fn:alpha",
            "agent-a",
            "ws-a",
            1,
            Duration::from_secs(120),
            "own alpha",
        )
        .expect("acquire alpha");

    // Overlapping symbol claim by another agent MUST fail closed.
    assert!(
        graph
            .acquire_symbol_lease(
                common_dir,
                "src/lib.rs#fn:alpha",
                "agent-b",
                "ws-b",
                2,
                Duration::from_secs(120),
                "conflicting claim",
            )
            .is_err()
    );

    // Whole-file path lease colliding with active symbol lease MUST also fail closed.
    let mut store = IntentLeaseStore::open(common_dir).expect("open store");
    assert!(
        store
            .acquire_path(
                "src/lib.rs",
                "agent-b",
                "ws-b",
                3,
                Duration::from_secs(120),
                "whole file lock",
            )
            .is_err()
    );

    // Non-existent symbol rejected when file is indexed in the graph.
    assert!(
        graph
            .acquire_symbol_lease(
                common_dir,
                "src/lib.rs#fn:does_not_exist",
                "agent-b",
                "ws-b",
                4,
                Duration::from_secs(120),
                "ghost symbol",
            )
            .is_err()
    );

    // Agent B editing agent A's leased symbol alpha MUST be rejected fail-closed with diagnostics.
    let agent_a_edit = b"\
pub fn alpha() -> i32 {
    1
}

pub fn beta() -> i32 {
    2
}
";
    let agent_b_trespass = b"\
pub fn alpha() -> i32 {
    999
}

pub fn beta() -> i32 {
    2
}
";
    let outcome = merge_files_with_symbol_leases(
        common_dir,
        "src/lib.rs",
        base,
        "agent-a",
        agent_a_edit,
        "agent-b",
        agent_b_trespass,
    )
    .expect("merge check");

    match outcome {
        SymbolGuidedMergeOutcome::Rejected { diagnostics } => {
            assert!(!diagnostics.is_empty());
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.held_resource == "symbol:src/lib.rs#fn:alpha"
                        && d.holder == "agent-a"),
                "expected structured diagnostic citing agent-a's alpha lease, got {diagnostics:?}"
            );
        }
        other => panic!("expected fail-closed rejection, got {other:?}"),
    }
}

#[test]
fn go_and_ts_import_symbol_leases_accepted_and_paths_normalized_consistently() {
    let dir = tempfile::tempdir().expect("tempdir");
    let common_dir = dir.path();

    let go_src = br#"package server

import (
	"fmt"
	"net/http"
)

func Ping() string {
	return "pong"
}
"#;
    let ts_src = br#"import { Clock } from "./clock";

export function tick(): number {
  return 1;
}
"#;
    let mut graph = SemanticIntentGraph::new();
    graph
        .index_file("./pkg/server.go", go_src)
        .expect("index go");
    graph
        .index_file("/web/client.ts", ts_src)
        .expect("index ts");

    assert!(!graph.symbols_for("pkg/server.go").is_empty());
    assert!(!graph.symbols_for("./pkg/server.go").is_empty());
    assert!(!graph.symbols_for("web/client.ts").is_empty());
    assert!(!graph.symbols_for("./web/client.ts").is_empty());

    let go_rec = graph
        .acquire_symbol_lease(
            common_dir,
            "pkg/server.go#import:net/http",
            "agent-go",
            "ws-go",
            1,
            Duration::from_secs(120),
            "update net/http import",
        )
        .expect("acquire Go import:net/http lease");
    assert_eq!(go_rec.resource_id, "symbol:pkg/server.go#import:net/http");

    let ts_rec = graph
        .acquire_symbol_lease(
            common_dir,
            "web/client.ts#import:./clock",
            "agent-ts",
            "ws-ts",
            2,
            Duration::from_secs(120),
            "update ./clock import",
        )
        .expect("acquire TS import:./clock lease");
    assert_eq!(ts_rec.resource_id, "symbol:web/client.ts#import:./clock");
}

#[test]
fn duplicate_canonical_id_non_symbol_edits_doc_comments_and_parse_error_leases() {
    use arks_kinetic::intent_graph::changed_symbols_between;

    let dir = tempfile::tempdir().expect("tempdir");
    let common_dir = dir.path();

    // 1. Duplicate `canonical_id` edit (editing FIRST duplicate Python def) MUST be detected!
    let py_base = b"def helper():\n    return 1\n\ndef helper():\n    return 2\n";
    let py_edit_first = b"def helper():\n    return 100\n\ndef helper():\n    return 2\n";
    let (py_changed, py_non_sym) =
        changed_symbols_between("pkg/dup.py", py_base, py_edit_first).expect("diff py");
    assert!(
        py_changed.contains("pkg/dup.py#def:helper"),
        "edit to first duplicate canonical_id must be detected: {py_changed:?}"
    );
    assert!(!py_non_sym);

    // 2. Non-symbol edit (`#![allow(...)]`) MUST respect active leases AND fail closed
    //    when both agents modify non-symbol bytes differently.
    let rs_base = b"#![allow(dead_code)]\n\n/// Alpha doc\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
    let rs_non_sym_a = b"#![allow(unused)]\n\n/// Alpha doc\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
    let rs_non_sym_b = b"#![allow(warnings)]\n\n/// Alpha doc\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";

    let (chg_a, non_sym_a) =
        changed_symbols_between("./src/lib.rs", rs_base, rs_non_sym_a).expect("diff a");
    assert!(chg_a.is_empty());
    assert!(non_sym_a);

    // Concurrent differing non-symbol edits fail closed even with zero active leases.
    let concurrent_non_sym = merge_files_with_symbol_leases(
        common_dir,
        "./src/lib.rs",
        rs_base,
        "agent-a",
        rs_non_sym_a,
        "agent-b",
        rs_non_sym_b,
    )
    .expect("merge check");
    assert!(
        matches!(
            concurrent_non_sym,
            SymbolGuidedMergeOutcome::Rejected { .. }
        ),
        "concurrent non-symbol edits must fail closed, got {concurrent_non_sym:?}"
    );

    // Acquire symbol lease on `fn:alpha` by agent-a.
    let mut graph = SemanticIntentGraph::new();
    graph.index_file("src/lib.rs", rs_base).expect("index");
    graph
        .acquire_symbol_lease(
            common_dir,
            "src/lib.rs#fn:alpha",
            "agent-a",
            "ws-a",
            1,
            Duration::from_secs(120),
            "own alpha",
        )
        .expect("lease alpha");

    // Agent B modifying non-symbol bytes (`#![allow(...)]`) alongside its own symbol `beta`
    // MUST check whole-file lease and be rejected because agent-a holds a lease in `src/lib.rs`.
    let rs_non_sym_and_beta = b"#![allow(unused)]\n\n/// Alpha doc\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    20\n}\n";
    let non_sym_vs_lease = merge_files_with_symbol_leases(
        common_dir,
        "src/lib.rs",
        rs_base,
        "agent-a",
        rs_base,
        "agent-b",
        rs_non_sym_and_beta,
    )
    .expect("merge check");
    assert!(
        matches!(non_sym_vs_lease, SymbolGuidedMergeOutcome::Rejected { .. }),
        "non-symbol edit by agent-b must be rejected against agent-a's lease, got {non_sym_vs_lease:?}"
    );

    // Agent B editing ONLY the `/// Alpha doc` comment above agent-a's leased `fn:alpha`
    // MUST be caught by `changed_symbols_between` and rejected fail-closed!
    let rs_doc_trespass = b"#![allow(dead_code)]\n\n/// Tampered doc\npub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n";
    let (doc_chg, _) =
        changed_symbols_between("src/lib.rs", rs_base, rs_doc_trespass).expect("diff doc");
    assert!(doc_chg.contains("src/lib.rs#fn:alpha"));
    let doc_outcome = merge_files_with_symbol_leases(
        common_dir,
        "src/lib.rs",
        rs_base,
        "agent-a",
        rs_base,
        "agent-b",
        rs_doc_trespass,
    )
    .expect("merge check");
    assert!(
        matches!(doc_outcome, SymbolGuidedMergeOutcome::Rejected { .. }),
        "editing /// doc comment on leased symbol must fail closed, got {doc_outcome:?}"
    );

    // 3. Parse-error side MUST still check active leases BEFORE returning FallbackToAlgebraic!
    let rs_broken = b"#![allow(dead_code)]\n\npub fn alpha() -> i32 {\n    999\n"; // missing `}`
    let broken_vs_lease = merge_files_with_symbol_leases(
        common_dir,
        "src/lib.rs",
        rs_base,
        "agent-a",
        rs_base,
        "agent-b",
        rs_broken,
    )
    .expect("merge check");
    match broken_vs_lease {
        SymbolGuidedMergeOutcome::Rejected { diagnostics } => {
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.held_resource == "symbol:src/lib.rs#fn:alpha"
                        && d.holder == "agent-a"),
                "expected active lease diagnostic before fallback, got {diagnostics:?}"
            );
        }
        other => {
            panic!("parse-error trespass must be Rejected against active lease, got {other:?}")
        }
    }

    // Without conflicting leases on another file, parse-error cleanly falls back to algebraic.
    let unleased_fallback = merge_files_with_symbol_leases(
        common_dir,
        "src/unleased.rs",
        rs_base,
        "agent-a",
        rs_base,
        "agent-b",
        rs_broken,
    )
    .expect("merge check");
    assert_eq!(
        unleased_fallback,
        SymbolGuidedMergeOutcome::FallbackToAlgebraic
    );
}
