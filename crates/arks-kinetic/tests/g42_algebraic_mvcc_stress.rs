//! Gate G42: Algebraic Conflict Lattice property laws, lazy subtree skipping,
//! descendant resolution propagation, deterministic resolvers, and 64-worker
//! lock-free MVCC `K-Journal` CRDT concurrency & bounded GC stress.

use arks_hash::ObjectFormat;
use arks_kinetic::{
    ChangeUid, ConflictExpr, KineticCommitSpec, KineticStore, MutationCause, OperationJournal,
    RefState, RepoView, ResolverKind, ResolverRegistry, SameChangePolicy, Visibility,
    merge_trees_algebraic,
};
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Algebra Tester".into(),
        email: "algebra@example.com".into(),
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
    let fmt = repo.object_format();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Blob, bytes))
        .unwrap()
}

fn put_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
    let fmt = repo.object_format();
    let payload = Tree::new(entries).unwrap().encode().unwrap();
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, payload))
        .unwrap()
}

#[test]
fn algebraic_conflict_cancellation_and_revert_identity_256_seeds() {
    for seed in 0u64..256 {
        let a = format!("A-{seed}");
        let b = format!("B-{seed}");
        let c = format!("C-{seed}");
        let d = format!("D-{seed}");

        // 1. Conflicted rebase cancellation:
        // E = C + (B - A), then rebase E from C onto D -> D + (E - C) == D + (B - A)
        let expr_a = ConflictExpr::resolved(a.clone());
        let expr_b = ConflictExpr::resolved(b.clone());
        let expr_c = ConflictExpr::resolved(c.clone());
        let expr_d = ConflictExpr::resolved(d.clone());

        let e = ConflictExpr::merge(&expr_a, &expr_c, &expr_b).simplified(SameChangePolicy::Strict);
        let rebased =
            ConflictExpr::merge(&expr_c, &expr_d, &e).simplified(SameChangePolicy::Strict);
        let expected =
            ConflictExpr::merge(&expr_a, &expr_d, &expr_b).simplified(SameChangePolicy::Strict);
        assert_eq!(rebased, expected, "seed {seed}: trace of C must cancel out");

        // 2. Rebase back onto A cancels cleanly back to B:
        let rebased_back =
            ConflictExpr::merge(&expr_d, &expr_a, &rebased).simplified(SameChangePolicy::Strict);
        assert_eq!(rebased_back.as_resolved(), Some(&b));

        // 3. Revert identity on a conflicted commit: E + (C - E) == C
        let reverted = ConflictExpr::merge(&e, &e, &expr_c).simplified(SameChangePolicy::Strict);
        assert_eq!(reverted.as_resolved(), Some(&c));

        // 4. Same-change rule comparison:
        let same = ConflictExpr::three_way(a.clone(), b.clone(), b.clone());
        assert_eq!(
            same.simplified(SameChangePolicy::Accept).as_resolved(),
            Some(&b)
        );
        assert!(!same.simplified(SameChangePolicy::Strict).is_resolved());
    }
}

#[test]
fn lazy_subtree_traversal_skips_unmodified_directories() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());

    // Build 5 untouched sibling directories + 1 modified directory.
    let mut base_entries = Vec::new();
    for i in 0..5 {
        let blob = put_blob(&mut repo, format!("static-dir-{i}\n").as_bytes());
        let sub = put_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "keep.txt".into(),
                oid: blob,
            }],
        );
        base_entries.push(TreeEntry {
            mode: TreeMode::Tree,
            name: format!("untouched-{i}"),
            oid: sub,
        });
    }
    let b0 = put_blob(&mut repo, b"v0\n");
    let b1 = put_blob(&mut repo, b"v1\n");
    let b2 = put_blob(&mut repo, b"v2\n");

    let mut entries_a = base_entries.clone();
    entries_a.push(TreeEntry {
        mode: TreeMode::File,
        name: "hot.txt".into(),
        oid: b0,
    });
    let mut entries_b = base_entries.clone();
    entries_b.push(TreeEntry {
        mode: TreeMode::File,
        name: "hot.txt".into(),
        oid: b1,
    });
    let mut entries_c = base_entries;
    entries_c.push(TreeEntry {
        mode: TreeMode::File,
        name: "hot.txt".into(),
        oid: b2,
    });

    let t_a = put_tree(&mut repo, entries_a);
    let t_b = put_tree(&mut repo, entries_b);
    let t_c = put_tree(&mut repo, entries_c);

    let expr = ConflictExpr::three_way(Some(t_a), Some(t_b), Some(t_c));
    let out = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &expr,
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    assert!(out.conflict_manifest.is_some());
    assert!(
        out.lazy_subtrees_skipped >= 5,
        "expected >=5 untouched subtrees skipped lazily, got {}",
        out.lazy_subtrees_skipped
    );
}

#[test]
fn deterministic_resolvers_merge_json_and_sorted_lines() {
    let toml = r#"
# Custom deterministic resolvers
[resolvers]
"package.json" = "json-object-merge"
"*.gitignore" = "sorted-lines"
"imports.list" = "union-lines"
"#;
    let reg = ResolverRegistry::parse_toml(toml).unwrap();
    assert_eq!(
        reg.match_path("package.json"),
        Some(ResolverKind::JsonObjectMerge)
    );
    assert_eq!(
        reg.match_path(".gitignore"),
        Some(ResolverKind::SortedLines)
    );

    // Disjoint JSON keys resolve cleanly.
    let base = br#"{"name": "arks", "deps": {"a": "1"}}"#;
    let ours = br#"{"name": "arks", "deps": {"a": "1", "b": "2"}}"#;
    let theirs = br#"{"name": "arks", "deps": {"a": "1", "c": "3"}}"#;
    let merged = reg
        .try_resolve("package.json", &[Some(ours), Some(theirs)], &[Some(base)])
        .unwrap()
        .expect("disjoint json keys must merge");
    let v: serde_json::Value = serde_json::from_slice(&merged).unwrap();
    assert_eq!(v["deps"]["a"], "1");
    assert_eq!(v["deps"]["b"], "2");
    assert_eq!(v["deps"]["c"], "3");

    // Conflicting value on same JSON leaf returns None -> algebraic fallback!
    let ours_bad = br#"{"name": "arks-x"}"#;
    let theirs_bad = br#"{"name": "arks-y"}"#;
    assert!(
        reg.try_resolve(
            "package.json",
            &[Some(ours_bad), Some(theirs_bad)],
            &[Some(base)]
        )
        .unwrap()
        .is_none()
    );

    // Sorted-lines merge for .gitignore.
    let g_base = b"target/\n";
    let g_ours = b"target/\ndist/\n";
    let g_theirs = b"target/\nbuild/\n";
    let g_merged = reg
        .try_resolve(
            ".gitignore",
            &[Some(g_ours), Some(g_theirs)],
            &[Some(g_base)],
        )
        .unwrap()
        .expect("sorted lines must merge");
    assert_eq!(
        std::str::from_utf8(&g_merged).unwrap(),
        "build/\ndist/\ntarget/\n"
    );
}

#[test]
fn resolve_and_propagate_clears_conflicts_across_4_commit_stack() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let resolvers = ResolverRegistry::default();

    let mk_tree = |repo: &mut Repository, a: &[u8], extra: Option<(&str, &[u8])>| {
        let mut entries = vec![TreeEntry {
            mode: TreeMode::File,
            name: "core.txt".into(),
            oid: put_blob(repo, a),
        }];
        if let Some((name, body)) = extra {
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.into(),
                oid: put_blob(repo, body),
            });
        }
        put_tree(repo, entries)
    };

    let t_base = mk_tree(&mut repo, b"line1\nbase\nline3\n", None);
    let t_trunk = mk_tree(&mut repo, b"line1\ntrunk\nline3\n", None);
    let t_s1 = mk_tree(&mut repo, b"line1\nstack1\nline3\n", None);
    let t_s2 = mk_tree(
        &mut repo,
        b"line1\nstack1\nline3\n",
        Some(("s2.txt", b"s2\n")),
    );
    let t_s3 = mk_tree(
        &mut repo,
        b"line1\nstack1\nline3\n",
        Some(("s3.txt", b"s3\n")),
    );

    let mk_commit = |repo: &mut Repository, tree, parents, msg: &str, uid| {
        kstore
            .create_kinetic_commit(
                repo,
                KineticCommitSpec {
                    tree_oid: tree,
                    parents,
                    author: sig(2000),
                    committer: sig(2000),
                    message: format!("{msg}\n"),
                    change_uid: uid,
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap()
            .0
    };

    let c_base = mk_commit(&mut repo, t_base, vec![], "base", ChangeUid::generate());
    let c_trunk = mk_commit(
        &mut repo,
        t_trunk,
        vec![c_base],
        "trunk",
        ChangeUid::generate(),
    );
    let u1 = ChangeUid::generate();
    let u2 = ChangeUid::generate();
    let u3 = ChangeUid::generate();
    let c_s1 = mk_commit(&mut repo, t_s1, vec![c_base], "s1", u1);
    let c_s2 = mk_commit(&mut repo, t_s2, vec![c_s1], "s2", u2);
    let c_s3 = mk_commit(&mut repo, t_s3, vec![c_s2], "s3", u3);

    // Rebase stack onto c_trunk -> c_s1 has conflict, descendants auto-rebase non-modally!
    let (r1, e1, _) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &c_s1,
            &c_base,
            &c_trunk,
            "dev",
            MutationCause::Rebase,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    assert!(e1.has_conflicts());
    let (r2, e2, _) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &c_s2,
            &c_s1,
            &r1,
            "dev",
            MutationCause::Restack,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    let (r3, e3, _) = kstore
        .rebase_commit_algebraic(
            &mut repo,
            &c_s3,
            &c_s2,
            &r2,
            "dev",
            MutationCause::Restack,
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    assert_eq!(e2.change_uid, u2);
    assert_eq!(e3.change_uid, u3);

    // Now resolve r1 with a clean tree -> resolution propagates cleanly through r2 and r3!
    let t_resolved = mk_tree(&mut repo, b"line1\ntrunk+stack1\nline3\n", None);
    let rewritten = kstore
        .resolve_and_propagate(
            &mut repo,
            &r1,
            t_resolved,
            &[r2, r3],
            "dev",
            SameChangePolicy::Accept,
            &resolvers,
            true,
        )
        .unwrap();
    assert_eq!(rewritten.len(), 3);
    assert_eq!(rewritten[0].2.change_uid, u1);
    assert_eq!(rewritten[1].2.change_uid, u2);
    assert_eq!(rewritten[2].2.change_uid, u3);
    for (_, oid, env) in &rewritten {
        assert!(
            !env.has_conflicts(),
            "descendant {} still conflicted",
            oid.to_hex()
        );
    }
    // Verify top commit tree contains resolved `core.txt` AND `s3.txt`.
    let top_commit =
        arks_object::Commit::decode(&repo.get_object(&rewritten[2].1).unwrap().payload).unwrap();
    let top_tree = Tree::decode(
        &repo.get_object(&top_commit.tree).unwrap().payload,
        OidKind::Sha1,
    )
    .unwrap();
    let core_entry = top_tree
        .entries
        .iter()
        .find(|e| e.name == "core.txt")
        .unwrap();
    let core_bytes = repo.get_object(&core_entry.oid).unwrap().payload;
    assert_eq!(core_bytes, b"line1\ntrunk+stack1\nline3\n");
    assert!(top_tree.entries.iter().any(|e| e.name == "s3.txt"));
}

#[test]
fn g42_lock_free_64_worker_kjournal_crdt_convergence_undo_and_gc() {
    let dir = TempDir::new().unwrap();
    let repo = init_repo(dir.path());
    let journal = Arc::new(OperationJournal::open(repo.common_dir()).unwrap());

    // Seed root operation.
    let mut seed_view = RepoView::default();
    seed_view.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved("0000000000000000000000000000000000000001"),
    );
    let root_op = journal
        .commit_op(
            vec![],
            &seed_view,
            "seed",
            "default",
            vec!["init".into()],
            "root",
        )
        .unwrap();

    // Launch 64 concurrent threads creating disjoint refs AND 2 threads colliding on a shared ref!
    let mut handles = Vec::new();
    for worker in 0..64usize {
        let j = Arc::clone(&journal);
        let root_id = root_op.op_id.clone();
        let base_view = seed_view.clone();
        handles.push(std::thread::spawn(move || {
            let mut v = base_view;
            let oid = format!("{:040x}", worker + 100);
            v.refs.insert(
                format!("refs/heads/agent-{worker:02}"),
                RefState::resolved(oid.clone()),
            );
            if worker == 0 || worker == 1 {
                // Intentional ref collision -> must produce RefState::Conflicted, never data loss!
                v.refs.insert(
                    "refs/heads/contended".into(),
                    RefState::resolved(oid.clone()),
                );
            }
            v.record_change_commit(&format!("uid-{worker:02}"), &oid, None);
            v.lease_epoch = (worker as u64) + 1;
            j.commit_op(
                vec![root_id],
                &v,
                format!("agent-{worker:02}"),
                format!("ws-{worker:02}"),
                vec!["arks".into(), "commit".into()],
                format!("worker {worker} commit"),
            )
            .unwrap()
        }));
    }
    let ops: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(ops.len(), 64);

    // Zero leftover `.tmp` files anywhere in journal.
    for sub in ["ops", "views", "heads"] {
        let p = repo.common_dir().join("arks/kinetic/journal").join(sub);
        let tmps: Vec<_> = std::fs::read_dir(&p)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover tmp files in {sub}: {tmps:?}");
    }

    // Converge all concurrent heads via deterministic CRDT 3-way join!
    let (_, converged) = journal
        .converge_heads("integrator", "default")
        .unwrap()
        .expect("must converge >1 concurrent heads");

    // ALL 64 disjoint agent branches MUST be present (0 lost operations!).
    for worker in 0..64usize {
        let refname = format!("refs/heads/agent-{worker:02}");
        let expected = format!("{:040x}", worker + 100);
        assert_eq!(
            converged.refs.get(&refname),
            Some(&RefState::resolved(expected)),
            "lost worker ref {refname}"
        );
    }
    // Contended ref MUST preserve BOTH targets as first-class RefState::Conflicted!
    let contended = converged.refs.get("refs/heads/contended").unwrap();
    assert!(contended.is_conflicted());
    assert_eq!(contended.targets().len(), 2);
    assert_eq!(converged.lease_epoch, 64);
    assert_eq!(journal.head_op_ids().unwrap().len(), 1);

    // Test non-tip `revert_op`, `preview_undo`, `undo`, `load_at_op`, and bounded `gc_journal`.
    let (h1, mut v1) = journal.current_view().unwrap();
    v1.refs.insert(
        "refs/heads/feat-a".into(),
        RefState::resolved("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
    );
    let op_a = journal
        .commit_op(
            h1,
            &v1,
            "dev",
            "default",
            vec!["branch".into()],
            "add feat-a",
        )
        .unwrap();

    let (h2, mut v2) = journal.current_view().unwrap();
    v2.refs.insert(
        "refs/heads/feat-b".into(),
        RefState::resolved("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
    );
    let _op_b = journal
        .commit_op(
            h2,
            &v2,
            "dev",
            "default",
            vec!["branch".into()],
            "add feat-b",
        )
        .unwrap();

    // Revert non-tip `op_a` -> feat-a removed while feat-b stays intact!
    let (_, after_revert) = journal
        .revert_op(&op_a.op_id[..12], "dev", "default")
        .unwrap();
    assert!(!after_revert.refs.contains_key("refs/heads/feat-a"));
    assert!(after_revert.refs.contains_key("refs/heads/feat-b"));

    // Preview undo -> undo 1 step restores feat-a.
    let preview = journal.preview_undo(1).unwrap();
    assert!(!preview.refs_changed.is_empty());
    let (_, after_undo) = journal.undo(1, "dev", "default").unwrap();
    assert!(after_undo.refs.contains_key("refs/heads/feat-a"));
    assert!(after_undo.refs.contains_key("refs/heads/feat-b"));

    // `--at-op` time travel loads root op cleanly.
    let (_, at_root) = journal.load_at_op(&root_op.op_id[..12]).unwrap();
    assert_eq!(at_root, seed_view);

    // Bounded GC compacts old ops down to 4 retained ops with checkpoint root.
    let gc = journal.gc_journal(4).unwrap();
    assert_eq!(gc.retained_ops, 4);
    assert!(gc.pruned_ops >= 60);
    assert!(gc.checkpoint_op_id.is_some());
    assert_eq!(journal.op_log(0).unwrap().len(), 4);
}

#[test]
fn adversarial_conflict_types_gc_survival_and_corrupt_json_fail_closed() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let resolvers = ResolverRegistry::default();

    // 1. Binary NUL conflict, symlink conflict, file-vs-dir conflict, modify/delete,
    //    and mode+disjoint-content auto-merge in a single tree merge!
    let bin_base = put_blob(&mut repo, b"\x00BIN_BASE\x01");
    let bin_ours = put_blob(&mut repo, b"\x00BIN_OURS\x02");
    let bin_theirs = put_blob(&mut repo, b"\x00BIN_THEIRS\x03");

    let sym_base = put_blob(&mut repo, b"target-base");
    let sym_ours = put_blob(&mut repo, b"target-ours");
    let sym_theirs = put_blob(&mut repo, b"target-theirs");

    let sub_blob = put_blob(&mut repo, b"nested\n");
    let sub_tree = put_tree(
        &mut repo,
        vec![TreeEntry {
            mode: TreeMode::File,
            name: "child.txt".into(),
            oid: sub_blob,
        }],
    );
    let fvd_file = put_blob(&mut repo, b"file instead of dir\n");

    let md_base = put_blob(&mut repo, b"keep-or-del\n");
    let md_mod = put_blob(&mut repo, b"modified!\n");

    let txt_base = put_blob(&mut repo, b"a\nb\nc\nd\ne\n");
    let txt_ours = put_blob(&mut repo, b"A\nb\nc\nd\ne\n");
    let txt_theirs = put_blob(&mut repo, b"a\nb\nc\nd\nE\n");

    let t_base = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "bin.dat".into(),
                oid: bin_base,
            },
            TreeEntry {
                mode: TreeMode::Symlink,
                name: "link".into(),
                oid: sym_base,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "moddel.txt".into(),
                oid: md_base,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "script.sh".into(),
                oid: txt_base,
            },
        ],
    );
    let t_ours = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "bin.dat".into(),
                oid: bin_ours,
            },
            TreeEntry {
                mode: TreeMode::Symlink,
                name: "link".into(),
                oid: sym_ours,
            },
            TreeEntry {
                mode: TreeMode::Tree,
                name: "fvd".into(),
                oid: sub_tree,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "moddel.txt".into(),
                oid: md_mod,
            },
            TreeEntry {
                mode: TreeMode::Executable,
                name: "script.sh".into(),
                oid: txt_ours,
            },
        ],
    );
    let t_theirs = put_tree(
        &mut repo,
        vec![
            TreeEntry {
                mode: TreeMode::File,
                name: "bin.dat".into(),
                oid: bin_theirs,
            },
            TreeEntry {
                mode: TreeMode::Symlink,
                name: "link".into(),
                oid: sym_theirs,
            },
            TreeEntry {
                mode: TreeMode::File,
                name: "fvd".into(),
                oid: fvd_file,
            },
            // moddel.txt deleted on theirs
            TreeEntry {
                mode: TreeMode::File,
                name: "script.sh".into(),
                oid: txt_theirs,
            },
        ],
    );

    let expr = ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs));
    let out = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &expr,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .unwrap();

    // `script.sh` must auto-merge BOTH content (A + E) AND executable mode cleanly!
    assert!(out.auto_merged_paths.contains(&"script.sh".to_string()));
    let manifest = out
        .conflict_manifest
        .as_ref()
        .expect("must record conflicts");
    let kinds: std::collections::BTreeMap<&str, &str> = manifest
        .paths
        .iter()
        .map(|p| (p.path.as_str(), p.kind.as_str()))
        .collect();
    assert_eq!(kinds.get("bin.dat"), Some(&"content"));
    assert_eq!(kinds.get("link"), Some(&"content"));
    assert_eq!(kinds.get("fvd"), Some(&"file/dir"));
    assert_eq!(kinds.get("moddel.txt"), Some(&"modify/delete"));
    assert!(!kinds.contains_key("script.sh"));

    // Binary file must NOT contain text diff3 markers!
    let merged_tree = Tree::decode(
        &repo.get_object(&out.git_tree_oid).unwrap().payload,
        OidKind::Sha1,
    )
    .unwrap();
    let bin_entry = merged_tree
        .entries
        .iter()
        .find(|e| e.name == "bin.dat")
        .unwrap();
    let bin_bytes = repo.get_object(&bin_entry.oid).unwrap().payload;
    assert_eq!(bin_bytes, b"\x00BIN_OURS\x02");
    let sh_entry = merged_tree
        .entries
        .iter()
        .find(|e| e.name == "script.sh")
        .unwrap();
    assert_eq!(sh_entry.mode, TreeMode::Executable);
    assert_eq!(
        repo.get_object(&sh_entry.oid).unwrap().payload,
        b"A\nb\nc\nd\nE\n"
    );

    // 2. Store conflicted commit, pin ref, run aggressive `git gc --prune=now` + `git fsck --full --strict`,
    //    and confirm the pinned conflict-input trees survive GC intact!
    let (c_conf, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: out.git_tree_oid,
                parents: vec![],
                author: sig(3000),
                committer: sig(3000),
                message: "adversarial conflict commit\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: out.conflict_manifest,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &c_conf, None)
        .unwrap();

    if let Ok(gc_out) = std::process::Command::new("git")
        .args(["gc", "--prune=now", "--quiet"])
        .current_dir(dir.path())
        .output()
    {
        assert!(
            gc_out.status.success(),
            "git gc failed: {}",
            String::from_utf8_lossy(&gc_out.stderr)
        );
        let fsck_out = std::process::Command::new("git")
            .args(["fsck", "--full", "--strict"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            fsck_out.status.success(),
            "git fsck failed after gc: {}",
            String::from_utf8_lossy(&fsck_out.stderr)
        );
        // Re-open repo to read packed objects and verify every algebraic input tree survived GC!
        let repo2 = Repository::open(dir.path().join(".git")).unwrap();
        let reloaded_expr = kstore.commit_tree_expr(&repo2, &c_conf).unwrap();
        for oid in reloaded_expr
            .adds
            .iter()
            .chain(reloaded_expr.removes.iter())
            .flatten()
        {
            assert!(
                repo2.get_object(oid).is_ok(),
                "GC pruned pinned algebraic tree {}",
                oid.to_hex()
            );
        }
    }

    // 3. Corrupt JSON sidecar fails closed (never panics).
    let fake_oid = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let corrupt_path = repo
        .common_dir()
        .join("arks/kinetic/meta")
        .join(format!("{}.json", fake_oid.to_hex()));
    std::fs::write(&corrupt_path, b"{corrupt json").unwrap();
    assert!(kstore.get_envelope(&fake_oid).is_err());
}

#[test]
fn g42_true_64_os_process_kjournal_storm_zero_loss() {
    // Re-entrant child-process mode when invoked by the parent test below.
    if let (Ok(git_dir), Ok(root_op), Ok(worker_str)) = (
        std::env::var("ARKS_G42_PROC_GIT_DIR"),
        std::env::var("ARKS_G42_PROC_ROOT_OP"),
        std::env::var("ARKS_G42_PROC_WORKER"),
    ) {
        let worker: usize = worker_str.parse().unwrap();
        let journal = OperationJournal::open(&git_dir).unwrap();
        let (_, mut view) = journal.load_at_op(&root_op).unwrap();
        let oid = format!("{:040x}", worker + 5000);
        view.refs.insert(
            format!("refs/heads/proc-{worker:02}"),
            RefState::resolved(oid.clone()),
        );
        if worker == 7 || worker == 42 {
            view.refs.insert(
                "refs/heads/proc-race".into(),
                RefState::resolved(oid.clone()),
            );
        }
        view.lease_epoch = (worker as u64) + 1;
        journal
            .commit_op(
                vec![root_op],
                &view,
                format!("proc-{worker:02}"),
                format!("ws-proc-{worker:02}"),
                vec!["arks".into(), "commit".into()],
                format!("os process worker {worker}"),
            )
            .unwrap();
        return;
    }

    // Parent coordinator: spawn 64 independent OS processes writing concurrently!
    let dir = TempDir::new().unwrap();
    let repo = init_repo(dir.path());
    let journal = OperationJournal::open(repo.common_dir()).unwrap();
    let mut seed = RepoView::default();
    seed.refs.insert(
        "refs/heads/main".into(),
        RefState::resolved("0000000000000000000000000000000000000001"),
    );
    let root = journal
        .commit_op(
            vec![],
            &seed,
            "seed",
            "default",
            vec!["init".into()],
            "root",
        )
        .unwrap();

    let exe = std::env::current_exe().unwrap();
    let mut children = Vec::with_capacity(64);
    for worker in 0..64usize {
        let child = std::process::Command::new(&exe)
            .args([
                "--exact",
                "g42_true_64_os_process_kjournal_storm_zero_loss",
                "--nocapture",
            ])
            .env("ARKS_G42_PROC_GIT_DIR", repo.common_dir())
            .env("ARKS_G42_PROC_ROOT_OP", &root.op_id)
            .env("ARKS_G42_PROC_WORKER", worker.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        children.push((worker, child));
    }
    for (worker, child) in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "OS worker {worker} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Zero leftover `.tmp` files across all journal subdirectories.
    for sub in ["ops", "views", "heads"] {
        let p = repo.common_dir().join("arks/kinetic/journal").join(sub);
        let tmps: Vec<_> = std::fs::read_dir(&p)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover .tmp files in {sub}: {tmps:?}");
    }

    // Converge all 64 independent OS-process heads -> 0 lost ops + contended ref preserved!
    let (_, converged) = journal
        .converge_heads("integrator", "default")
        .unwrap()
        .expect("must converge 64 OS process heads");
    for worker in 0..64usize {
        let key = format!("refs/heads/proc-{worker:02}");
        let expected = format!("{:040x}", worker + 5000);
        assert_eq!(
            converged.refs.get(&key),
            Some(&RefState::resolved(expected)),
            "OS process op {worker} lost!"
        );
    }
    let race = converged.refs.get("refs/heads/proc-race").unwrap();
    assert!(race.is_conflicted());
    assert_eq!(race.targets().len(), 2);
    assert_eq!(converged.lease_epoch, 64);
    assert_eq!(journal.head_op_ids().unwrap().len(), 1);
}
