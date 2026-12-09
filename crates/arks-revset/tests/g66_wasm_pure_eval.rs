//! Gate G66 tests: pure Zero-FS / Zero-Net / Zero-Process WASM-compatible Revset
//! evaluation over an in-memory `PureRevsetGraph`.

use arks_revset::{
    PureRevsetGraph, PureRevsetNode, RevsetError, evaluate_pure_expr, evaluate_pure_revset,
    parse_revset,
};

fn build_sample_graph() -> PureRevsetGraph {
    let mut g = PureRevsetGraph::new();
    g.set_me_author("Alice");

    // DAG:
    //   1111... (root, trunk ancestor)
    //     |
    //   2222... (trunk, bookmark: main)
    //    /   \
    // 3333... 4444... (side branch: conflicted, unverified, bookmark: side)
    //   |
    // 5555... (working copy @, leased, verified, bookmark: feat-a)
    //
    // Divergent pair sharing same ChangeUid `k-01div00001`:
    //   6666... (parent 2222...) and 6667... (parent 2222...)
    let c0 = "1111111111111111111111111111111111111111";
    let c1 = "2222222222222222222222222222222222222222";
    let c2 = "3333333333333333333333333333333333333333";
    let c3 = "4444444444444444444444444444444444444444";
    let c4 = "5555555555555555555555555555555555555555";
    let c5a = "6666aaaa11111111111111111111111111111111";
    let c5b = "6666bbbb22222222222222222222222222222222";

    g.add_node(PureRevsetNode {
        oid: c0.into(),
        parents: vec![],
        change_uid: Some("k-01root0001".into()),
        author: "Alice".into(),
        agent: None,
        description: "initial commit".into(),
        changed_paths: vec!["README.md".into()],
        is_working_copy: false,
        is_trunk: false,
        is_conflicted: false,
        is_verified: true,
        is_leased: false,
    });
    g.add_node(PureRevsetNode {
        oid: c1.into(),
        parents: vec![c0.into()],
        change_uid: Some("k-01trnk0002".into()),
        author: "Alice".into(),
        agent: None,
        description: "trunk baseline".into(),
        changed_paths: vec!["src/lib.rs".into()],
        is_working_copy: false,
        is_trunk: true,
        is_conflicted: false,
        is_verified: true,
        is_leased: false,
    });
    g.add_node(PureRevsetNode {
        oid: c2.into(),
        parents: vec![c1.into()],
        change_uid: Some("k-01feat0003".into()),
        author: "Bob".into(),
        agent: Some("bot-parser-1".into()),
        description: "feat: add parser".into(),
        changed_paths: vec!["src/parser.rs".into(), "src/generated.gen.rs".into()],
        is_working_copy: false,
        is_trunk: false,
        is_conflicted: false,
        is_verified: true,
        is_leased: false,
    });
    g.add_node(PureRevsetNode {
        oid: c3.into(),
        parents: vec![c1.into()],
        change_uid: Some("k-01s1de0004".into()),
        author: "Carol".into(),
        agent: Some("bot-net-2".into()),
        description: "wip: side experiment".into(),
        changed_paths: vec!["crates/net/src/http.rs".into()],
        is_working_copy: false,
        is_trunk: false,
        is_conflicted: true,
        is_verified: false,
        is_leased: false,
    });
    g.add_node(PureRevsetNode {
        oid: c4.into(),
        parents: vec![c2.into()],
        change_uid: Some("k-01work0005".into()),
        author: "Alice".into(),
        agent: None,
        description: "fix: wire evaluator".into(),
        changed_paths: vec!["src/eval.rs".into()],
        is_working_copy: true,
        is_trunk: false,
        is_conflicted: false,
        is_verified: true,
        is_leased: true,
    });
    g.add_node(PureRevsetNode {
        oid: c5a.into(),
        parents: vec![c1.into()],
        change_uid: Some("k-01d1v00006".into()),
        author: "Bob".into(),
        agent: Some("bot-docs-3".into()),
        description: "divergent attempt one".into(),
        changed_paths: vec!["docs/guide.md".into()],
        is_working_copy: false,
        is_trunk: false,
        is_conflicted: false,
        is_verified: false,
        is_leased: false,
    });
    g.add_node(PureRevsetNode {
        oid: c5b.into(),
        parents: vec![c1.into()],
        change_uid: Some("k-01d1v00006".into()),
        author: "Bob".into(),
        agent: None,
        description: "divergent attempt two".into(),
        changed_paths: vec!["docs/guide.md".into()],
        is_working_copy: false,
        is_trunk: false,
        is_conflicted: false,
        is_verified: false,
        is_leased: false,
    });

    g.add_bookmark("refs/heads/main", c1);
    g.add_bookmark("feat-a", c4);
    g.add_bookmark("side", c3);
    g
}

#[test]
fn pure_eval_supports_core_dag_set_and_predicate_operators() {
    let g = build_sample_graph();
    let c0 = "1111111111111111111111111111111111111111";
    let c1 = "2222222222222222222222222222222222222222";
    let c2 = "3333333333333333333333333333333333333333";
    let c3 = "4444444444444444444444444444444444444444";
    let c4 = "5555555555555555555555555555555555555555";
    let c5a = "6666aaaa11111111111111111111111111111111";
    let c5b = "6666bbbb22222222222222222222222222222222";

    assert_eq!(evaluate_pure_revset(&g, "@").unwrap(), vec![c4]);
    assert_eq!(evaluate_pure_revset(&g, "trunk()").unwrap(), vec![c1]);
    assert_eq!(
        evaluate_pure_revset(&g, "none()").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(evaluate_pure_revset(&g, "all()").unwrap().len(), 7);

    // Parent / child postfix & functional forms.
    assert_eq!(evaluate_pure_revset(&g, "@-").unwrap(), vec![c2]);
    assert_eq!(evaluate_pure_revset(&g, "parents(@)").unwrap(), vec![c2]);
    assert_eq!(evaluate_pure_revset(&g, "3333+").unwrap(), vec![c4]);
    assert_eq!(
        evaluate_pure_revset(&g, "children(trunk())").unwrap(),
        vec![c2, c3, c5a, c5b]
    );

    // Ranges `..` and `::`, ancestors, descendants, heads, roots.
    assert_eq!(
        evaluate_pure_revset(&g, "trunk()..@").unwrap(),
        vec![c4, c2]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "trunk()::@").unwrap(),
        vec![c4, c2, c1]
    );
    assert_eq!(evaluate_pure_revset(&g, "roots(all())").unwrap(), vec![c0]);
    assert_eq!(
        evaluate_pure_revset(&g, "heads(all())").unwrap(),
        vec![c4, c3, c5a, c5b]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "ancestors(main)").unwrap(),
        vec![c1, c0]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "descendants(3333)").unwrap(),
        vec![c4, c2]
    );

    // Set algebra: union `|`, intersection `&`, difference `~`.
    assert_eq!(
        evaluate_pure_revset(&g, "(trunk()..@ | side) ~ 3333").unwrap(),
        vec![c4, c3]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "mutable() & verified()").unwrap(),
        vec![c4, c2]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "immutable()").unwrap(),
        vec![c1, c0]
    );

    // Predicates: author, mine, description, file, conflicts, verified, unverified, leased, divergent.
    assert_eq!(
        evaluate_pure_revset(&g, "mine()").unwrap(),
        vec![c4, c1, c0]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "author(\"car*\")").unwrap(),
        vec![c3]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "description(\"parser\")").unwrap(),
        vec![c2]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "file(src/** & ~**/*.gen.rs)").unwrap(),
        vec![c4, c2, c1]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "file(root:crates/net)").unwrap(),
        vec![c3]
    );
    assert_eq!(evaluate_pure_revset(&g, "conflicts()").unwrap(), vec![c3]);
    assert_eq!(evaluate_pure_revset(&g, "leased()").unwrap(), vec![c4]);
    assert_eq!(
        evaluate_pure_revset(&g, "unverified()").unwrap(),
        vec![c3, c5a, c5b]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "divergent()").unwrap(),
        vec![c5a, c5b]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "bookmark(\"feat*\")").unwrap(),
        vec![c4]
    );

    // Direct AST evaluation via `evaluate_pure_expr`.
    let parsed = parse_revset("k-01work").unwrap();
    assert_eq!(evaluate_pure_expr(&g, &parsed).unwrap(), vec![c4]);
    assert_eq!(evaluate_pure_revset(&g, "feat-a").unwrap(), vec![c4]);
    assert_eq!(
        evaluate_pure_revset(&g, "change(\"k-01d1v\")").unwrap(),
        vec![c5a, c5b]
    );
}

#[test]
fn pure_eval_errors_on_unknown_and_ambiguous_symbols_and_survives_cycles() {
    let g = build_sample_graph();

    assert!(matches!(
        evaluate_pure_revset(&g, "nonexistent_branch"),
        Err(RevsetError::UnknownSymbol(_))
    ));
    // Fallible RHS is not dropped even when LHS is `none()`.
    assert!(matches!(
        evaluate_pure_revset(&g, "none() & nonexistent_branch"),
        Err(RevsetError::UnknownSymbol(_))
    ));
    // `6666` matches both `6666aaaa...` and `6666bbbb...`.
    assert!(matches!(
        evaluate_pure_revset(&g, "6666"),
        Err(RevsetError::AmbiguousPrefix(_))
    ));

    // Malformed cyclic graph terminates cleanly without infinite loops or stack overflow.
    let mut cyclic = PureRevsetGraph::new();
    cyclic.add_node(PureRevsetNode {
        oid: "aaaa111111111111111111111111111111111111".into(),
        parents: vec!["bbbb222222222222222222222222222222222222".into()],
        ..Default::default()
    });
    cyclic.add_node(PureRevsetNode {
        oid: "bbbb222222222222222222222222222222222222".into(),
        parents: vec!["aaaa111111111111111111111111111111111111".into()],
        ..Default::default()
    });
    let res = evaluate_pure_revset(&cyclic, "::aaaa | aaaa::").unwrap();
    assert_eq!(res.len(), 2);
}

#[test]
fn pure_eval_deduplicates_duplicate_oids_and_matches_agent_predicate() {
    // 1. `agent("...")` matches `PureRevsetNode::agent` cleanly and excludes human (`None`) nodes.
    let g = build_sample_graph();
    let c2 = "3333333333333333333333333333333333333333";
    let c3 = "4444444444444444444444444444444444444444";
    let c5a = "6666aaaa11111111111111111111111111111111";

    assert_eq!(
        evaluate_pure_revset(&g, "agent(\"*\")").unwrap(),
        vec![c2, c3, c5a]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "agent(\"bot-parser*\")").unwrap(),
        vec![c2]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "agent(\"net-2\")").unwrap(),
        vec![c3]
    );
    assert_eq!(
        evaluate_pure_revset(&g, "agent(\"bot-docs-3\")").unwrap(),
        vec![c5a]
    );
    assert!(
        evaluate_pure_revset(&g, "agent(\"nonexistent-bot\")")
            .unwrap()
            .is_empty()
    );

    // 2. Duplicate node OIDs (both via `add_node` and direct `nodes.push`) must not
    //    produce stale indices, bogus child edges, or contradictory verified/unverified sets.
    let root = "1000000000000000000000000000000000000000";
    let child = "2000000000000000000000000000000000000000";
    let mut dup = PureRevsetGraph::new();
    dup.add_node(PureRevsetNode {
        oid: root.into(),
        parents: vec![],
        is_verified: true,
        agent: Some("agent-primary".into()),
        ..Default::default()
    });
    // Second `add_node` with identical OID is ignored (first-seen wins).
    dup.add_node(PureRevsetNode {
        oid: root.into(),
        parents: vec![child.into()],
        is_verified: false,
        agent: Some("agent-shadow".into()),
        ..Default::default()
    });
    assert_eq!(dup.nodes.len(), 1);

    // Direct push into `pub nodes` with duplicate OID must ALSO be deduplicated safely by the index!
    dup.nodes.push(PureRevsetNode {
        oid: root.into(),
        parents: vec![child.into()],
        is_verified: false,
        agent: Some("agent-shadow".into()),
        ..Default::default()
    });
    dup.nodes.push(PureRevsetNode {
        oid: child.into(),
        parents: vec![root.into(), root.into()],
        is_verified: false,
        agent: None,
        ..Default::default()
    });

    assert_eq!(
        evaluate_pure_revset(&dup, "all()").unwrap(),
        vec![child, root]
    );
    assert_eq!(
        evaluate_pure_revset(&dup, "verified()").unwrap(),
        vec![root]
    );
    assert_eq!(
        evaluate_pure_revset(&dup, "unverified()").unwrap(),
        vec![child]
    );
    assert!(
        evaluate_pure_revset(&dup, "verified() & unverified()")
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        evaluate_pure_revset(&dup, "children(1000)").unwrap(),
        vec![child]
    );
    assert_eq!(
        evaluate_pure_revset(&dup, "parents(2000)").unwrap(),
        vec![root]
    );
    assert_eq!(
        evaluate_pure_revset(&dup, "agent(\"agent-primary\")").unwrap(),
        vec![root]
    );
    assert!(
        evaluate_pure_revset(&dup, "agent(\"agent-shadow\")")
            .unwrap()
            .is_empty()
    );
}
