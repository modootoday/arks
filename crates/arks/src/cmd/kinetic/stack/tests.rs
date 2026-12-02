use super::*;
use arks_hash::ObjectFormat;
use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn init_temp_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).expect("mkdir objects");
    fs::create_dir_all(git_dir.join("refs/heads")).expect("mkdir refs/heads");
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("write HEAD");
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .expect("write config");
    Repository::open(&git_dir).expect("open temp repo")
}

fn test_sig(ts: i64) -> Signature {
    Signature {
        name: "Stack Test".into(),
        email: "stack-test@example.invalid".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn write_files_tree(repo: &mut Repository, files: &[(&str, &[u8])]) -> Oid {
    let mut entries = Vec::with_capacity(files.len());
    for (name, content) in files {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, content.to_vec()),
            )
            .expect("put blob");
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).into(),
            oid: blob,
        });
    }
    let tree_payload = Tree::new(entries)
        .expect("build tree")
        .encode()
        .expect("encode tree");
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree_payload),
        )
        .expect("put tree")
}

fn write_commit(repo: &mut Repository, tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Oid {
    let payload = Commit {
        tree,
        parents,
        author: test_sig(ts),
        committer: test_sig(ts),
        gpgsig: None,
        message: msg.into(),
    }
    .encode()
    .expect("encode commit");
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .expect("put commit")
}

#[test]
fn short_change_uid_handles_multibyte_utf8_without_panicking() {
    assert_eq!(short_change_uid("0123456789abcdef"), "01234567");
    assert_eq!(short_change_uid("abc"), "abc");
    assert_eq!(short_change_uid("αβγδεζηθικλ"), "αβγδεζηθ");
}

#[test]
fn zero_oid_for_kind_supports_sha1_and_sha256() {
    let sha1 = zero_oid_for_kind(OidKind::Sha1).expect("sha1 zero oid");
    assert_eq!(sha1.to_hex(), "0".repeat(40));

    let sha256 = zero_oid_for_kind(OidKind::Sha256).expect("sha256 zero oid");
    assert_eq!(sha256.to_hex(), "0".repeat(64));
}

#[test]
fn restack_open_commits_uses_per_commit_parent_for_out_of_order_merge() {
    let tmp = TempDir::new().expect("tempdir");
    let mut repo = init_temp_repo(tmp.path());
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    // Initial trunk T0: base.txt
    let t0_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n")]);
    let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0 base\n", 1_700_000_000);

    // Stack [A, B, C] built on T0.
    let a_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("a.txt", b"alpha\n")]);
    let a = write_commit(&mut repo, a_tree, vec![t0], "Commit A\n", 1_700_000_001);

    let b_tree = write_files_tree(
        &mut repo,
        &[
            ("base.txt", b"base\n"),
            ("a.txt", b"alpha\n"),
            ("b.txt", b"beta\n"),
        ],
    );
    let b = write_commit(&mut repo, b_tree, vec![a], "Commit B\n", 1_700_000_002);

    let c_tree = write_files_tree(
        &mut repo,
        &[
            ("base.txt", b"base\n"),
            ("a.txt", b"alpha\n"),
            ("b.txt", b"beta\n"),
            ("c.txt", b"gamma\n"),
        ],
    );
    let c = write_commit(&mut repo, c_tree, vec![b], "Commit C\n", 1_700_000_003);

    // Out-of-order merge: B lands directly onto trunk as T1 (contains base.txt + b.txt)
    // while A and C remain open.
    let t1_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("b.txt", b"beta\n")]);
    let t1 = write_commit(&mut repo, t1_tree, vec![t0], "T1 merge B\n", 1_700_000_004);

    // Verify per-commit parent resolution (including root fallback).
    assert_eq!(commit_restack_old_base(&repo, &t0, t1), t1);
    assert_eq!(commit_restack_old_base(&repo, &a, t1), t0);
    assert_eq!(commit_restack_old_base(&repo, &c, t1), b);

    let uid_a = kstore
        .get_or_synth_envelope(&repo, &a)
        .expect("env A")
        .change_uid
        .to_base32();
    let uid_b = kstore
        .get_or_synth_envelope(&repo, &b)
        .expect("env B")
        .change_uid
        .to_base32();
    let uid_c = kstore
        .get_or_synth_envelope(&repo, &c)
        .expect("env C")
        .change_uid
        .to_base32();

    let branch_a = format!("arks/stack/{}", short_change_uid(&uid_a));
    let branch_b = format!("arks/stack/{}", short_change_uid(&uid_b));
    let branch_c = format!("arks/stack/{}", short_change_uid(&uid_c));
    repo.refs_mut()
        .update(&format!("refs/heads/{branch_a}"), &a, None)
        .expect("set branch A");
    repo.refs_mut()
        .update(&format!("refs/heads/{branch_c}"), &c, None)
        .expect("set branch C");

    let specs = vec![
        StackCommitSpec {
            change_uid: uid_a,
            commit_oid: a.to_hex(),
            branch: branch_a.clone(),
            title: "Commit A".into(),
            body: String::new(),
        },
        StackCommitSpec {
            change_uid: uid_b.clone(),
            commit_oid: b.to_hex(),
            branch: branch_b,
            title: "Commit B".into(),
            body: String::new(),
        },
        StackCommitSpec {
            change_uid: uid_c,
            commit_oid: c.to_hex(),
            branch: branch_c.clone(),
            title: "Commit C".into(),
            body: String::new(),
        },
    ];

    let mut view = RepoView::default();
    let (restacked, new_tip_oid) = restack_open_commits(
        &mut repo,
        &kstore,
        &mut view,
        &specs,
        &[uid_b],
        Some(t0),
        t1,
    )
    .expect("restack open commits");
    assert_eq!(restacked, 2, "both open commits A and C must restack");
    let new_c = new_tip_oid.expect("new tip C' exists");
    let new_a = repo
        .refs()
        .resolve(&format!("refs/heads/{branch_a}"))
        .expect("branch A updated");
    assert_eq!(
        repo.refs().resolve(&format!("refs/heads/{branch_c}")).ok(),
        Some(new_c)
    );
    // Verify view.refs and GC keep-refs are updated for restacked commits.
    assert_eq!(
        view.refs.get(&format!("refs/heads/{branch_a}")),
        Some(&RefState::Resolved(new_a.to_hex()))
    );
    assert_eq!(
        view.refs.get(&format!("refs/heads/{branch_c}")),
        Some(&RefState::Resolved(new_c.to_hex()))
    );
    assert!(
        repo.refs()
            .resolve(&format!("refs/arks/keep/{}", new_a.to_hex()))
            .is_ok(),
        "restacked commit A' must be pinned with a GC keep ref"
    );
    assert!(
        repo.refs()
            .resolve(&format!("refs/arks/keep/{}", new_c.to_hex()))
            .is_ok(),
        "restacked commit C' must be pinned with a GC keep ref"
    );

    let a_commit =
        Commit::decode(&repo.get_object(&new_a).expect("obj A'").payload).expect("decode A'");
    assert_eq!(a_commit.parents, vec![t1]);
    let a_files = flatten_tree_local(&repo, repo.oid_kind(), a_commit.tree).expect("tree A'");
    assert!(
        a_files.contains_key("a.txt"),
        "A' must preserve A's change (a.txt)"
    );
    assert!(
        a_files.contains_key("b.txt"),
        "A' must NOT invert merged commit B's diff (b.txt)"
    );

    let c_commit =
        Commit::decode(&repo.get_object(&new_c).expect("obj C'").payload).expect("decode C'");
    assert_eq!(c_commit.parents, vec![new_a]);
    let c_files = flatten_tree_local(&repo, repo.oid_kind(), c_commit.tree).expect("tree C'");
    assert!(c_files.contains_key("base.txt"));
    assert!(c_files.contains_key("a.txt"));
    assert!(c_files.contains_key("b.txt"));
    assert!(c_files.contains_key("c.txt"));
}

#[test]
fn restack_open_commits_propagates_errors_and_honors_trailer_never() {
    let tmp = TempDir::new().expect("tempdir");
    let mut repo = init_temp_repo(tmp.path());
    fs::write(
        repo.common_dir().join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n[arks \"history\"]\n\ttrailer = never\n",
    )
    .expect("write trailer=never config");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    let t0_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n")]);
    let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0\n", 1_700_000_000);
    let a_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("a.txt", b"a\n")]);
    let a = write_commit(&mut repo, a_tree, vec![t0], "Stack A\n", 1_700_000_001);
    let t1_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("t1.txt", b"t\n")]);
    let t1 = write_commit(&mut repo, t1_tree, vec![t0], "T1\n", 1_700_000_002);

    let uid_a = kstore
        .get_or_synth_envelope(&repo, &a)
        .expect("env A")
        .change_uid
        .to_base32();
    let specs = vec![StackCommitSpec {
        change_uid: uid_a,
        commit_oid: a.to_hex(),
        branch: "arks/stack/testa".into(),
        title: "Stack A".into(),
        body: String::new(),
    }];
    let mut view = RepoView::default();
    let (cnt, new_tip) =
        restack_open_commits(&mut repo, &kstore, &mut view, &specs, &[], Some(t0), t1)
            .expect("restack with trailer=never");
    assert_eq!(cnt, 1);
    let new_a = new_tip.expect("new tip");
    let new_a_commit =
        Commit::decode(&repo.get_object(&new_a).expect("obj").payload).expect("decode");
    assert!(
        !new_a_commit.message.contains("Arks-Change-Id:"),
        "restack_open_commits must honor arks.history.trailer=never:\n{}",
        new_a_commit.message
    );

    // Missing commit OID must fail closed rather than silently succeeding.
    let missing_specs = vec![StackCommitSpec {
        change_uid: "MISSINGUID".into(),
        commit_oid: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".into(),
        branch: "arks/stack/missing".into(),
        title: "Missing".into(),
        body: String::new(),
    }];
    assert!(
        restack_open_commits(
            &mut repo,
            &kstore,
            &mut view,
            &missing_specs,
            &[],
            Some(t0),
            t1,
        )
        .is_err(),
        "restack_open_commits must propagate rebase errors fail-closed"
    );
}

#[test]
fn detect_trunk_merged_specs_matches_oid_change_id_and_patch_id_in_priority_order() {
    let tmp = TempDir::new().expect("tempdir");
    let mut repo = init_temp_repo(tmp.path());
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    let base_doc = b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
    let t0_tree = write_files_tree(&mut repo, &[("shared.txt", base_doc)]);
    let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0 base\n", 1_700_000_000);

    // Local stack commit A: edits top of shared.txt, NO trailer.
    let a_doc = b"line1-stack\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
    let a_tree = write_files_tree(&mut repo, &[("shared.txt", a_doc)]);
    let a = write_commit(&mut repo, a_tree, vec![t0], "Stack A\n", 1_700_000_001);

    // Local stack commit B: adds b.txt with standard Gerrit Change-Id.
    let gerrit_id = "I0123456789abcdef0123456789abcdef01234567";
    let b_tree = write_files_tree(&mut repo, &[("shared.txt", a_doc), ("b.txt", b"v1\n")]);
    let b = write_commit(
        &mut repo,
        b_tree,
        vec![a],
        &format!("Stack B\n\nChange-Id: {gerrit_id}\n"),
        1_700_000_002,
    );

    // Trunk advances with T1 editing bottom of shared.txt (changes blob OID!).
    let t1_doc = b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8-trunk\n";
    let t1_tree = write_files_tree(&mut repo, &[("shared.txt", t1_doc)]);
    let t1 = write_commit(
        &mut repo,
        t1_tree,
        vec![t0],
        "T1 trunk edit\n",
        1_700_000_010,
    );

    // Rebased A' on trunk: same hunk at top of shared.txt, different blob OID, different message!
    let a_rebased_doc = b"line1-stack\nline2\nline3\nline4\nline5\nline6\nline7\nline8-trunk\n";
    let a_rebased_tree = write_files_tree(&mut repo, &[("shared.txt", a_rebased_doc)]);
    let a_rebased = write_commit(
        &mut repo,
        a_rebased_tree,
        vec![t1],
        "Landed A without trailer\n",
        1_700_000_011,
    );

    // Amended B' on trunk: modified diff (`v2`), preserves Change-Id trailer!
    let b_amended_tree = write_files_tree(
        &mut repo,
        &[("shared.txt", a_rebased_doc), ("b.txt", b"v2-amended\n")],
    );
    let b_amended = write_commit(
        &mut repo,
        b_amended_tree,
        vec![a_rebased],
        &format!("Landed B amended\n\nChange-Id: {gerrit_id}\n"),
        1_700_000_012,
    );

    // Sanity: A and A' have DIFFERENT tree fingerprints (shared.txt blob OIDs differ)
    // yet IDENTICAL git-patch-id --stable!
    let a_commit = Commit::decode(&repo.get_object(&a).expect("a").payload).expect("dec a");
    let ar_commit =
        Commit::decode(&repo.get_object(&a_rebased).expect("a'").payload).expect("dec a'");
    assert_ne!(
        commit_patch_fingerprint(&repo, &a_commit),
        commit_patch_fingerprint(&repo, &ar_commit)
    );
    assert_eq!(
        crate::cmd::revwalk::patch_id(&repo, &a, &a_commit).expect("pid a"),
        crate::cmd::revwalk::patch_id(&repo, &a_rebased, &ar_commit).expect("pid a'")
    );

    let uid_a = resolve_commit_change_uid(&repo, &kstore, &a, &a_commit).to_base32();
    let b_commit = Commit::decode(&repo.get_object(&b).expect("b").payload).expect("dec b");
    let uid_b = resolve_commit_change_uid(&repo, &kstore, &b, &b_commit).to_base32();
    let specs = vec![
        StackCommitSpec {
            change_uid: uid_a.clone(),
            commit_oid: a.to_hex(),
            branch: format!("arks/stack/{}", short_change_uid(&uid_a)),
            title: "Stack A".into(),
            body: String::new(),
        },
        StackCommitSpec {
            change_uid: uid_b.clone(),
            commit_oid: b.to_hex(),
            branch: format!("arks/stack/{}", short_change_uid(&uid_b)),
            title: "Stack B".into(),
            body: String::new(),
        },
    ];

    let matches = detect_trunk_merged_specs(&repo, Some(&kstore), Some(t0), b_amended, &specs);
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0].change_uid, uid_a);
    assert_eq!(matches[0].matched_by, StackMatchMethod::PatchId);
    assert_eq!(matches[1].change_uid, uid_b);
    assert_eq!(matches[1].matched_by, StackMatchMethod::ChangeId);
}

#[test]
fn detect_trunk_merged_specs_enforces_unique_claim_global_priority_and_stop_ancestors() {
    let tmp = TempDir::new().expect("tempdir");
    let mut repo = init_temp_repo(tmp.path());
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    // Ancient ancestor T_old before stop_base T0.
    let old_tree = write_files_tree(&mut repo, &[("old.txt", b"old\n")]);
    let t_old = write_commit(&mut repo, old_tree, Vec::new(), "T_old\n", 1_700_000_000);
    let t0_tree = write_files_tree(&mut repo, &[("old.txt", b"old\n"), ("base.txt", b"b\n")]);
    let t0 = write_commit(
        &mut repo,
        t0_tree,
        vec![t_old],
        "T0 stop_base\n",
        1_700_000_001,
    );

    // Two distinct stack commits with IDENTICAL patch (`dup.txt = same`):
    // - S1 has NO trailer (matches landed trunk commit only by PatchId)
    // - S2 has `Change-Id` matching the landed trunk commit (higher priority!)
    let cid = "Ifeedface0123456789abcdef0123456789abcdef";
    let s1_tree = write_files_tree(
        &mut repo,
        &[
            ("old.txt", b"old\n"),
            ("base.txt", b"b\n"),
            ("dup.txt", b"same\n"),
        ],
    );
    let s1 = write_commit(&mut repo, s1_tree, vec![t0], "Stack S1\n", 1_700_000_002);
    let s2 = write_commit(
        &mut repo,
        s1_tree,
        vec![t0],
        &format!("Stack S2\n\nChange-Id: {cid}\n"),
        1_700_000_003,
    );

    // Trunk lands ONE commit carrying `dup.txt = same` + `Change-Id: cid`, then a merge
    // commit whose 2nd parent points to `t_old` (an ancestor of stop_base `t0`).
    let landed = write_commit(
        &mut repo,
        s1_tree,
        vec![t0],
        &format!("Landed S2\n\nChange-Id: {cid}\n"),
        1_700_000_010,
    );
    let merge_tip = write_commit(
        &mut repo,
        s1_tree,
        vec![landed, t_old],
        "Merge historic branch\n",
        1_700_000_011,
    );

    // Include a third stack spec matching `t_old` by OID to verify ancestors(stop_base) stops scan.
    let specs = vec![
        StackCommitSpec {
            change_uid: "UID_S1".into(),
            commit_oid: s1.to_hex(),
            branch: "arks/stack/s1".into(),
            title: "S1".into(),
            body: String::new(),
        },
        StackCommitSpec {
            change_uid: "UID_S2".into(),
            commit_oid: s2.to_hex(),
            branch: "arks/stack/s2".into(),
            title: "S2".into(),
            body: String::new(),
        },
        StackCommitSpec {
            change_uid: "UID_OLD".into(),
            commit_oid: t_old.to_hex(),
            branch: "arks/stack/old".into(),
            title: "Old".into(),
            body: String::new(),
        },
    ];

    let matches = detect_trunk_merged_specs(&repo, Some(&kstore), Some(t0), merge_tip, &specs);
    assert_eq!(
        matches.len(),
        1,
        "single landed trunk commit must match at most 1 stack commit and stop at ancestors(stop_base): {matches:?}"
    );
    assert_eq!(matches[0].change_uid, "UID_S2");
    assert_eq!(matches[0].matched_by, StackMatchMethod::ChangeId);
    assert_eq!(matches[0].trunk_oid, landed.to_hex());
}

#[test]
fn load_prior_baseline_view_skips_post_rewrite_auto_snapshot_and_external_git() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = init_temp_repo(tmp.path());
    let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

    // Op 1: pre-rewrite baseline view tracking commit C1.
    let mut v1 = RepoView::default();
    v1.record_change_commit("UID_C1", "1111111111111111111111111111111111111111", None);
    let op1 = kstore
        .journal()
        .commit_op(
            vec![],
            &v1,
            "dev",
            "default",
            vec!["arks".into(), "stack".into(), "sync".into()],
            "baseline sync",
        )
        .expect("commit op1");

    // Op 2: external-git import after rebase to C1'.
    let mut v2 = RepoView::default();
    v2.record_change_commit(
        "UID_C1_NEW",
        "2222222222222222222222222222222222222222",
        None,
    );
    let op2 = kstore
        .journal()
        .commit_op(
            vec![op1.op_id.clone()],
            &v2,
            "external-git",
            "default",
            vec!["git".into(), "external-import".into()],
            "external git import",
        )
        .expect("commit op2");

    // Op 3: post-rewrite auto-snapshot caused by dirty worktree files.
    let mut v3 = v2.clone();
    v3.record_change_commit(
        "UID_DIRTY",
        "3333333333333333333333333333333333333333",
        None,
    );
    let _op3 = kstore
        .journal()
        .commit_op(
            vec![op2.op_id],
            &v3,
            "dev",
            "default",
            vec!["arks".into(), "snapshot".into()],
            "guarded working-copy snapshot",
        )
        .expect("commit op3");

    let recovered = load_prior_baseline_view(&kstore, &[op1.op_id], Some(v1.clone()))
        .expect("must recover pre-rewrite baseline view");
    assert!(
        recovered.change_index.contains_key("UID_C1"),
        "must recover pre-rewrite baseline Op 1, not post-rewrite snapshot Op 3: {recovered:?}"
    );
    assert!(!recovered.change_index.contains_key("UID_DIRTY"));
}
