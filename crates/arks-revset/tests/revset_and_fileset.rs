//! Comprehensive Revset, Fileset, Optimizer, K-DAG, and Attestation tests for `arks-revset`.

use arks_hash::ObjectFormat;
use arks_kinetic::{
    ActorKind, AttestationSpec, ChangeUid, KineticCommitSpec, KineticDag, KineticStore,
    ProvenanceHeader, RefState, RepoView, Visibility, WorkspaceView, record_attestation,
};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_revset::{
    RevsetContext, RevsetExpr, evaluate, matches_fileset, optimize, parse_fileset, parse_revset,
};
use arks_store::ObjectStore;
use std::collections::BTreeSet;
use std::path::Path;
use tempfile::TempDir;

fn sig(name: &str, email: &str, ts: i64) -> Signature {
    Signature {
        name: name.into(),
        email: email.into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    Repository::open(&git_dir).unwrap()
}

fn put_blob(repo: &mut Repository, bytes: &[u8]) -> Oid {
    repo.store_mut()
        .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let payload = Tree::new(entries).unwrap().encode().unwrap();
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, payload),
        )
        .unwrap()
}

#[test]
fn fileset_globs_doublestar_and_boolean_ops() {
    let fs = parse_fileset("src/** & ~**/*.generated.rs").unwrap();
    assert!(matches_fileset(&fs, "src/lib.rs"));
    assert!(matches_fileset(&fs, "src/auth/jwt.rs"));
    assert!(!matches_fileset(&fs, "src/auth/schema.generated.rs"));
    assert!(!matches_fileset(&fs, "docs/readme.md"));

    let root_fs = parse_fileset("root:crates/arks | docs/*.md").unwrap();
    assert!(matches_fileset(&root_fs, "crates/arks/src/main.rs"));
    assert!(matches_fileset(&root_fs, "docs/guide.md"));
    assert!(!matches_fileset(&root_fs, "crates/arks-oid/src/lib.rs"));
}

#[test]
fn optimizer_simplifies_identities_and_reorders_cost() {
    let parsed = parse_revset("all() & ~~mutable()").unwrap();
    assert_eq!(optimize(parsed), RevsetExpr::Mutable);

    let empty = parse_revset("none() & file(src/**)").unwrap();
    assert_eq!(optimize(empty), RevsetExpr::None);

    // Expensive `file(...)` on LHS must reorder after cheap `verified()` on RHS.
    let reordered = optimize(parse_revset("file(src/**) & verified()").unwrap());
    assert_eq!(
        reordered,
        RevsetExpr::Intersection(
            Box::new(RevsetExpr::Verified),
            Box::new(RevsetExpr::File(parse_fileset("src/**").unwrap()))
        )
    );
}

#[test]
fn revset_evaluates_all_operators_and_predicates_end_to_end() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    // Build a rich commit DAG:
    //   c0 (main / trunk)
    //     ├─> c1 (human, touches src/auth/jwt.rs, verified, leased)
    //     │     └─> c2 (@ working draft, touches src/auth/session.rs)
    //     └─> c3 (agent "codex-7", touches docs/spec.md, has conflict)
    //   c4a, c4b (divergent copies sharing same ChangeUid)
    let b0 = put_blob(&mut repo, b"root\n");
    let t0 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "README.md".into(),
            oid: b0,
        }],
    );

    let b_jwt = put_blob(&mut repo, b"pub fn verify() {}\n");
    let t_auth1 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "jwt.rs".into(),
            oid: b_jwt,
        }],
    );
    let t_src1 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::Tree,
            name: "auth".into(),
            oid: t_auth1,
        }],
    );
    let t1 = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "README.md".into(),
                oid: b0,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "src".into(),
                oid: t_src1,
            },
        ],
    );

    let b_sess = put_blob(&mut repo, b"pub fn session() {}\n");
    let t_auth2 = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "jwt.rs".into(),
                oid: b_jwt,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "session.rs".into(),
                oid: b_sess,
            },
        ],
    );
    let t_src2 = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::Tree,
            name: "auth".into(),
            oid: t_auth2,
        }],
    );
    let t2 = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "README.md".into(),
                oid: b0,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "src".into(),
                oid: t_src2,
            },
        ],
    );

    let b_doc = put_blob(&mut repo, b"spec\n");
    let t_docs = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "spec.md".into(),
            oid: b_doc,
        }],
    );
    let t3 = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "README.md".into(),
                oid: b0,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "docs".into(),
                oid: t_docs,
            },
        ],
    );

    let u0 = ChangeUid::generate();
    let (c0, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t0,
                parents: vec![],
                author: sig("Alice", "alice@example.com", 1000),
                committer: sig("Alice", "alice@example.com", 1000),
                message: "init trunk\n".into(),
                change_uid: u0,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Public,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    let u1 = ChangeUid::generate();
    let (c1, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t1,
                parents: vec![c0],
                author: sig("Alice", "alice@example.com", 1001),
                committer: sig("Alice", "alice@example.com", 1001),
                message: "feat(auth): add jwt verifier\n".into(),
                change_uid: u1,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    // Record real passing attestation for c1!
    record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: u1.to_base32(),
            commit_oid: c1.to_hex(),
            tree_oid: t1.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: "abc123".into(),
            policy_id: "unit-tests".into(),
            actor: "ci".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();

    let u2 = ChangeUid::generate();
    let (c2, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t2,
                parents: vec![c1],
                author: sig("Alice", "alice@example.com", 1002),
                committer: sig("Alice", "alice@example.com", 1002),
                message: "feat(auth): add sessions\n".into(),
                change_uid: u2,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    let u3 = ChangeUid::generate();
    let fake_conflict = arks_kinetic::ConflictManifest {
        root_tree_expr: arks_kinetic::ConflictExpr::three_way(
            Some(t0.to_hex()),
            Some(t1.to_hex()),
            Some(t3.to_hex()),
        ),
        paths: vec![arks_kinetic::PathConflict {
            path: "docs/spec.md".into(),
            expr: arks_kinetic::ConflictExpr::resolved(None),
            kind: "content".into(),
        }],
    };
    let (c3, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t3,
                parents: vec![c0],
                author: sig("Bot", "bot@example.com", 1003),
                committer: sig("Bot", "bot@example.com", 1003),
                message: "docs: agent draft\n".into(),
                change_uid: u3,
                predecessors: vec![],
                conflict_manifest: Some(fake_conflict),
                provenance: Some(ProvenanceHeader {
                    actor_kind: ActorKind::Agent,
                    actor_id: "codex-7".into(),
                    session_id: Some("codex-7".into()),
                    task_ref: Some("T-99".into()),
                    intent_summary: Some("update docs".into()),
                    attestation_oids: vec![],
                }),
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    // Two divergent revisions sharing u_div.
    let u_div = ChangeUid::generate();
    let (c4a, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t0,
                parents: vec![c0],
                author: sig("Bob", "bob@example.com", 1004),
                committer: sig("Bob", "bob@example.com", 1004),
                message: "div copy A\n".into(),
                change_uid: u_div,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    let (c4b, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: t1,
                parents: vec![c0],
                author: sig("Bob", "bob@example.com", 1005),
                committer: sig("Bob", "bob@example.com", 1005),
                message: "div copy B\n".into(),
                change_uid: u_div,
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();

    let mut view = RepoView::default();
    view.refs
        .insert("refs/heads/main".into(), RefState::resolved(c0.to_hex()));
    view.refs.insert(
        "refs/heads/feat-auth".into(),
        RefState::resolved(c2.to_hex()),
    );
    view.workspaces.insert(
        "default".into(),
        WorkspaceView {
            workspace_id: "default".into(),
            commit_oid: c2.to_hex(),
            change_uid: Some(u2.to_base32()),
        },
    );
    view.record_change_commit(&u_div.to_base32(), &c4a.to_hex(), None);
    view.record_change_commit(&u_div.to_base32(), &c4b.to_hex(), None);

    let dag = KineticDag::build_from_repo(&repo, &[c0, c2, c3, c4a, c4b]).unwrap();
    assert!(dag.is_ancestor(&c0.to_hex(), &c2.to_hex()));
    assert!(!dag.is_ancestor(&c2.to_hex(), &c3.to_hex()));

    let mut ctx = RevsetContext::new(&repo, &kstore, &dag, &view);
    ctx.me_author = Some("alice@example.com".into());
    let mut leased = BTreeSet::new();
    leased.insert(u1.to_base32());
    ctx.active_leased_changes = leased;

    assert_eq!(evaluate("@", &ctx).unwrap(), vec![c2]);
    assert_eq!(evaluate("@-", &ctx).unwrap(), vec![c1]);
    assert_eq!(evaluate("trunk()", &ctx).unwrap(), vec![c0]);
    assert_eq!(evaluate("trunk()+", &ctx).unwrap().len(), 4);
    assert_eq!(evaluate("trunk()..@", &ctx).unwrap(), vec![c2, c1]);
    assert_eq!(
        evaluate("c1..@".replace("c1", &c1.to_hex()[..8]).as_str(), &ctx).unwrap(),
        vec![c2]
    );
    assert_eq!(evaluate("immutable()", &ctx).unwrap(), vec![c0]);
    assert_eq!(evaluate("mutable()", &ctx).unwrap().len(), 5);
    assert_eq!(evaluate("conflicts()", &ctx).unwrap(), vec![c3]);
    assert_eq!(evaluate("agent(\"codex*\")", &ctx).unwrap(), vec![c3]);
    assert_eq!(
        evaluate("agent(\"*\") & conflicts()", &ctx).unwrap(),
        vec![c3]
    );
    assert_eq!(evaluate("verified()", &ctx).unwrap(), vec![c1]);
    assert_eq!(evaluate("leased()", &ctx).unwrap(), vec![c1]);
    assert_eq!(
        evaluate("mutable() & verified() & leased()", &ctx).unwrap(),
        vec![c1]
    );
    assert_eq!(evaluate("divergent()", &ctx).unwrap().len(), 2);
    assert_eq!(evaluate("mine()", &ctx).unwrap(), vec![c2, c1, c0]);
    assert_eq!(evaluate("author(\"bot\")", &ctx).unwrap(), vec![c3]);
    assert_eq!(
        evaluate("description(\"verifier\")", &ctx).unwrap(),
        vec![c1]
    );
    assert_eq!(evaluate("bookmark(\"feat-*\")", &ctx).unwrap(), vec![c2]);
    assert_eq!(
        evaluate(&format!("change({})", &u1.to_base32()[..8]), &ctx).unwrap(),
        vec![c1]
    );
    let jwt_hits: BTreeSet<String> = evaluate("file(src/auth/jwt.rs)", &ctx)
        .unwrap()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    assert_eq!(jwt_hits.len(), 2);
    assert!(jwt_hits.contains(&c1.to_hex()));
    assert!(jwt_hits.contains(&c4b.to_hex()));
    assert_eq!(
        evaluate("file(src/auth/session.rs) & mutable()", &ctx).unwrap(),
        vec![c2]
    );
    assert_eq!(evaluate("heads(all())", &ctx).unwrap().len(), 4);
    assert_eq!(evaluate("roots(all())", &ctx).unwrap(), vec![c0]);

    // Adversarial malformed syntax must fail closed cleanly (never panic).
    assert!(parse_revset("").is_err());
    assert!(parse_revset("unknown_fn()").is_err());
    assert!(parse_revset("(@ | trunk()").is_err());
    assert!(parse_revset("author(\"unterminated").is_err());
    assert!(parse_revset("file()").is_err());
}
