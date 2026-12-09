use super::*;
use crate::conflict::{ConflictExpr, SameChangePolicy, merge_trees_algebraic};
use crate::resolvers::ResolverRegistry;
use arks_hash::ObjectFormat;
use std::path::PathBuf;
use tempfile::TempDir;

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::create_dir_all(git_dir.join("info")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile =\n",
    )
    .unwrap();
    Repository::open(&git_dir).unwrap()
}

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Dev".into(),
        email: "dev@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

#[test]
fn snapshot_never_silently_amends_stock_git_commit() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    fs::write(dir.path().join("a.txt"), b"v1\n").unwrap();
    let blob = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"v1\n"),
        )
        .unwrap();
    let tree_bytes = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "a.txt".into(),
        oid: blob,
    }])
    .unwrap()
    .encode()
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Tree, tree_bytes),
        )
        .unwrap();
    let stock_commit = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: tree_oid,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    gpgsig: None,
                    message: "stock git commit\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &stock_commit, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Modify working tree and snapshot: MUST spawn a child draft commit, NEVER amend stock_commit.
    fs::write(dir.path().join("a.txt"), b"v2\n").unwrap();
    let policy = SnapshotPolicy::default();
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);
    let draft1_oid = Oid::from_hex(&rep1.commit_oid).unwrap();
    assert_ne!(draft1_oid, stock_commit);
    let draft1_commit = Commit::decode(&repo.get_object(&draft1_oid).unwrap().payload).unwrap();
    assert_eq!(draft1_commit.parents, vec![stock_commit]);
    assert_eq!(repo.head_oid().unwrap(), stock_commit);

    // Second working tree edit DOES amend the explicit draft1 commit (preserving ChangeUid).
    fs::write(dir.path().join("a.txt"), b"v3\n").unwrap();
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &policy,
    )
    .unwrap();
    assert!(rep2.changed);
    assert_eq!(rep2.change_uid, rep1.change_uid);
    let draft2_commit = Commit::decode(
        &repo
            .get_object(&Oid::from_hex(&rep2.commit_oid).unwrap())
            .unwrap()
            .payload,
    )
    .unwrap();
    assert_eq!(draft2_commit.parents, vec![stock_commit]);
}

#[test]
fn snapshot_preserves_submodules_without_recursing_or_storing_submodule_blobs() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    // Create an initialized submodule directory with its own `.git` and commit.
    let sub_dir = dir.path().join("vendor/sub");
    fs::create_dir_all(&sub_dir).unwrap();
    let mut sub_repo = init_repo(&sub_dir);
    fs::write(sub_dir.join("secret_inner.txt"), b"inside-submodule\n").unwrap();
    let sub_blob = sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"inside-submodule\n"),
        )
        .unwrap();
    let sub_tree = sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Tree,
                Tree::new(vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "secret_inner.txt".into(),
                    oid: sub_blob,
                }])
                .unwrap()
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    let sub_commit = sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: sub_tree,
                    parents: vec![],
                    author: sig(50),
                    committer: sig(50),
                    gpgsig: None,
                    message: "sub init\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    sub_repo
        .refs_mut()
        .update("refs/heads/main", &sub_commit, None)
        .unwrap();

    // Also seed an uninitialized empty submodule dir tracked in prev_files.
    let empty_sub = dir.path().join("vendor/empty_sub");
    fs::create_dir_all(&empty_sub).unwrap();
    let empty_sub_oid = Oid::from_hex("2222222222222222222222222222222222222222").unwrap();
    fs::write(dir.path().join("root.txt"), b"root\n").unwrap();

    let mut init_flat = BTreeMap::new();
    let root_blob = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"root\n"),
        )
        .unwrap();
    init_flat.insert("root.txt".into(), (TreeMode::File, root_blob));
    init_flat.insert("vendor/sub".into(), (TreeMode::Gitlink, sub_commit));
    init_flat.insert(
        "vendor/empty_sub".into(),
        (TreeMode::Gitlink, empty_sub_oid),
    );
    let init_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &init_flat).unwrap();

    let (base_oid, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: init_tree,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "draft with submodules\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &base_oid, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    fs::write(dir.path().join("root.txt"), b"root-edited\n").unwrap();
    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    assert!(rep.changed);

    let snapped_tree = Oid::from_hex(&rep.tree_oid).unwrap();
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, snapped_tree).unwrap();
    assert_eq!(
        flat.get("vendor/sub"),
        Some(&(TreeMode::Gitlink, sub_commit))
    );
    assert_eq!(
        flat.get("vendor/empty_sub"),
        Some(&(TreeMode::Gitlink, empty_sub_oid))
    );
    assert!(!flat.contains_key("vendor/sub/secret_inner.txt"));
    // Submodule inner blob must NOT have been written into superproject ODB.
    assert!(repo.get_object(&sub_blob).is_err());
}

#[test]
fn snapshot_preserves_conflict_manifest_until_diff3_markers_resolved() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let mk_tree = |repo: &mut Repository, content: &[u8]| {
        let b = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, content),
            )
            .unwrap();
        let mut m = BTreeMap::new();
        m.insert("conflict.txt".into(), (TreeMode::File, b));
        write_flat_tree(repo, ObjectFormat::Sha1, &m).unwrap()
    };
    let t_base = mk_tree(&mut repo, b"a\nbase\nc\n");
    let t_ours = mk_tree(&mut repo, b"a\nours\nc\n");
    let t_theirs = mk_tree(&mut repo, b"a\ntheirs\nc\n");

    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        ObjectFormat::Sha1,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    let (c_conf, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "conflicted draft\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: outcome.conflict_manifest,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &c_conf, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Materialize conflicted blob to working tree and edit an unrelated file.
    let conf_flat = flatten_tree_with_mode(&repo, OidKind::Sha1, outcome.git_tree_oid).unwrap();
    let conf_bytes = repo
        .get_object(&conf_flat.get("conflict.txt").unwrap().1)
        .unwrap()
        .payload;
    fs::write(dir.path().join("conflict.txt"), &conf_bytes).unwrap();
    fs::write(dir.path().join("other.txt"), b"unrelated edit\n").unwrap();

    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let env1 = kstore
        .get_envelope(&Oid::from_hex(&rep1.commit_oid).unwrap())
        .unwrap()
        .unwrap();
    assert!(
        env1.has_conflicts(),
        "conflict manifest must be preserved while diff3 markers remain"
    );

    // Now resolve the diff3 markers cleanly and snapshot again.
    fs::write(dir.path().join("conflict.txt"), b"a\nresolved\nc\n").unwrap();
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let env2 = kstore
        .get_envelope(&Oid::from_hex(&rep2.commit_oid).unwrap())
        .unwrap()
        .unwrap();
    assert!(
        !env2.has_conflicts(),
        "conflict manifest must clear once diff3 markers are resolved"
    );
}

#[test]
fn snapshot_full_gitignore_and_policy_flags() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    fs::write(repo.common_dir().join("info/exclude"), b"excluded.txt\n").unwrap();
    fs::write(
        dir.path().join(".gitignore"),
        b"*.log\n!keep.log\n/root-only.txt\nout/\n**/cache/*.tmp\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("sub/cache")).unwrap();
    fs::create_dir_all(dir.path().join("out")).unwrap();
    fs::write(dir.path().join("sub/.gitignore"), b"*.gen\n!allow.gen\n").unwrap();

    fs::write(dir.path().join("excluded.txt"), b"x").unwrap();
    fs::write(dir.path().join("drop.log"), b"x").unwrap();
    fs::write(dir.path().join("keep.log"), b"x").unwrap();
    fs::write(dir.path().join("root-only.txt"), b"x").unwrap();
    fs::write(dir.path().join("sub/root-only.txt"), b"x").unwrap();
    fs::write(dir.path().join("out/ignored.bin"), b"x").unwrap();
    fs::write(dir.path().join("sub/cache/a.tmp"), b"x").unwrap();
    fs::write(dir.path().join("sub/bad.gen"), b"x").unwrap();
    fs::write(dir.path().join("sub/allow.gen"), b"x").unwrap();

    let policy = SnapshotPolicy {
        respect_filemode: false,
        respect_symlinks: false,
        emit_change_id_trailer: false,
        ..SnapshotPolicy::default()
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.path().join("script.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("keep.log", dir.path().join("sym.txt")).unwrap();
    }

    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &policy,
    )
    .unwrap();
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
        .unwrap();

    assert!(!flat.contains_key("excluded.txt"));
    assert!(!flat.contains_key("drop.log"));
    assert!(flat.contains_key("keep.log"));
    assert!(!flat.contains_key("root-only.txt"));
    assert!(flat.contains_key("sub/root-only.txt"));
    assert!(!flat.contains_key("out/ignored.bin"));
    assert!(!flat.contains_key("sub/cache/a.tmp"));
    assert!(!flat.contains_key("sub/bad.gen"));
    assert!(flat.contains_key("sub/allow.gen"));

    #[cfg(unix)]
    {
        // respect_filemode = false => new executable file stored as TreeMode::File
        assert_eq!(flat.get("script.sh").map(|(m, _)| *m), Some(TreeMode::File));
        // respect_symlinks = false => symlink stored as TreeMode::File
        assert_eq!(flat.get("sym.txt").map(|(m, _)| *m), Some(TreeMode::File));
    }

    // emit_change_id_trailer = false => no Arks-Change-Id trailer in commit message
    let snapped_commit = Commit::decode(
        &repo
            .get_object(&Oid::from_hex(&rep.commit_oid).unwrap())
            .unwrap()
            .payload,
    )
    .unwrap();
    assert!(!snapped_commit.message.contains("Arks-Change-Id:"));
}

#[test]
fn snapshot_autocrlf_normalizes_text_but_preserves_binary_and_existing_crlf() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();

    let lf_blob = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"base\n".to_vec()),
        )
        .unwrap();
    let crlf_blob = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"keep\r\n".to_vec()),
        )
        .unwrap();
    let bin_blob = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"\x00\x01\r\n".to_vec()),
        )
        .unwrap();
    let mut init_files = BTreeMap::new();
    init_files.insert("base.txt".into(), (TreeMode::File, lf_blob));
    init_files.insert("keep_crlf.txt".into(), (TreeMode::File, crlf_blob));
    init_files.insert("data.bin".into(), (TreeMode::File, bin_blob));
    let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
    let c1 = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: init_tree,
                    parents: vec![],
                    author: sig(10),
                    committer: sig(10),
                    gpgsig: None,
                    message: "base\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Simulate Windows Git checkout: base.txt gets CRLF on disk even though blob is LF.
    fs::write(dir.path().join("base.txt"), b"base\r\n").unwrap();
    fs::write(dir.path().join("keep_crlf.txt"), b"keep\r\n").unwrap();
    fs::write(dir.path().join("data.bin"), b"\x00\x01\r\n").unwrap();

    let policy = SnapshotPolicy {
        autocrlf: true,
        ..SnapshotPolicy::default()
    };
    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(20),
        &policy,
    )
    .unwrap();
    assert!(
        !rep.changed,
        "CRLF checkout of LF blob must not trigger spurious snapshot diff under core.autocrlf=true"
    );
    assert_eq!(rep.commit_oid, c1.to_hex());

    // Adding a new text file with CRLF normalizes it to LF while leaving keep_crlf.txt and data.bin untouched.
    fs::write(dir.path().join("new.txt"), b"hello\r\nworld\r\n").unwrap();
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(30),
        &policy,
    )
    .unwrap();
    assert!(rep2.changed);
    let flat2 =
        flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
            .unwrap();
    assert_eq!(
        repo.get_object(&flat2["new.txt"].1).unwrap().payload,
        b"hello\nworld\n"
    );
    assert_eq!(
        repo.get_object(&flat2["keep_crlf.txt"].1).unwrap().payload,
        b"keep\r\n"
    );
    assert_eq!(
        repo.get_object(&flat2["data.bin"].1).unwrap().payload,
        b"\x00\x01\r\n"
    );
}

#[test]
fn snapshot_type_transitions_file_symlink_dir_produce_exact_trees() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let policy = SnapshotPolicy::default();

    fs::write(dir.path().join("stable.txt"), b"keep\n").unwrap();
    fs::write(dir.path().join("entry"), b"target_path").unwrap();

    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);
    let flat1 =
        flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep1.tree_oid).unwrap())
            .unwrap();
    assert_eq!(flat1.len(), 2);
    assert_eq!(flat1.get("entry").map(|(m, _)| *m), Some(TreeMode::File));

    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        // 1. file -> symlink with identical blob payload bytes (`100644` -> `120000`).
        fs::remove_file(dir.path().join("entry")).unwrap();
        std::os::unix::fs::symlink("target_path", dir.path().join("entry")).unwrap();
        let rep_sym = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(101),
            &policy,
        )
        .unwrap();
        assert!(rep_sym.changed);
        let flat_sym = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_sym.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_sym.len(), 2);
        assert_eq!(
            flat_sym.get("entry").map(|(m, _)| *m),
            Some(TreeMode::Symlink)
        );
        assert_eq!(
            repo.get_object(&flat_sym["entry"].1).unwrap().payload,
            b"target_path"
        );

        // 2. Lossless non-UTF-8 Unix symlink target bytes preserved verbatim.
        fs::remove_file(dir.path().join("entry")).unwrap();
        let raw_target = Path::new(OsStr::from_bytes(b"raw/\xff/link"));
        std::os::unix::fs::symlink(raw_target, dir.path().join("entry")).unwrap();
        let rep_raw = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(102),
            &policy,
        )
        .unwrap();
        assert!(rep_raw.changed);
        let flat_raw = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_raw.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(
            flat_raw.get("entry").map(|(m, _)| *m),
            Some(TreeMode::Symlink)
        );
        assert_eq!(
            repo.get_object(&flat_raw["entry"].1).unwrap().payload,
            b"raw/\xff/link"
        );

        // 3. symlink -> directory (zero stale symlink leaf).
        fs::remove_file(dir.path().join("entry")).unwrap();
        fs::create_dir_all(dir.path().join("entry/nested")).unwrap();
        fs::write(dir.path().join("entry/nested/leaf.txt"), b"inside-dir\n").unwrap();
        let rep_dir = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(103),
            &policy,
        )
        .unwrap();
        assert!(rep_dir.changed);
        let flat_dir = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_dir.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_dir.len(), 2);
        assert!(!flat_dir.contains_key("entry"));
        assert_eq!(
            flat_dir.get("entry/nested/leaf.txt").map(|(m, _)| *m),
            Some(TreeMode::File)
        );

        // 4. directory -> symlink (zero stale descendant entries).
        fs::remove_dir_all(dir.path().join("entry")).unwrap();
        std::os::unix::fs::symlink("stable.txt", dir.path().join("entry")).unwrap();
        let rep_d2s = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(104),
            &policy,
        )
        .unwrap();
        assert!(rep_d2s.changed);
        let flat_d2s = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_d2s.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_d2s.len(), 2);
        assert!(!flat_d2s.contains_key("entry/nested/leaf.txt"));
        assert_eq!(
            flat_d2s.get("entry").map(|(m, _)| *m),
            Some(TreeMode::Symlink)
        );

        // 5. symlink -> regular file with identical payload bytes (`120000` -> `100644`).
        fs::remove_file(dir.path().join("entry")).unwrap();
        fs::write(dir.path().join("entry"), b"stable.txt").unwrap();
        let rep_s2f = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(105),
            &policy,
        )
        .unwrap();
        assert!(rep_s2f.changed);
        let flat_s2f = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_s2f.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(flat_s2f.len(), 2);
        assert_eq!(flat_s2f.get("entry").map(|(m, _)| *m), Some(TreeMode::File));
    }

    // Cross-platform file -> directory -> file transitions with zero stale entries.
    fs::remove_file(dir.path().join("entry")).unwrap();
    fs::create_dir_all(dir.path().join("entry")).unwrap();
    fs::write(dir.path().join("entry/sub.txt"), b"dir-entry\n").unwrap();
    let rep_f2d = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(106),
        &policy,
    )
    .unwrap();
    assert!(rep_f2d.changed);
    let flat_f2d = flatten_tree_with_mode(
        &repo,
        OidKind::Sha1,
        Oid::from_hex(&rep_f2d.tree_oid).unwrap(),
    )
    .unwrap();
    assert_eq!(flat_f2d.len(), 2);
    assert!(!flat_f2d.contains_key("entry"));
    assert_eq!(
        flat_f2d.get("entry/sub.txt").map(|(m, _)| *m),
        Some(TreeMode::File)
    );

    fs::remove_dir_all(dir.path().join("entry")).unwrap();
    fs::write(dir.path().join("entry"), b"file-again\n").unwrap();
    let rep_d2f = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(107),
        &policy,
    )
    .unwrap();
    assert!(rep_d2f.changed);
    let flat_d2f = flatten_tree_with_mode(
        &repo,
        OidKind::Sha1,
        Oid::from_hex(&rep_d2f.tree_oid).unwrap(),
    )
    .unwrap();
    assert_eq!(flat_d2f.len(), 2);
    assert!(!flat_d2f.contains_key("entry/sub.txt"));
    assert_eq!(flat_d2f.get("entry").map(|(m, _)| *m), Some(TreeMode::File));
}

#[test]
fn snapshot_core_filemode_false_preserves_prior_executable_mode_without_false_diffs() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();

    let exec_blob = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho v1\n".to_vec()),
        )
        .unwrap();
    let plain_blob = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"hello\n".to_vec()),
        )
        .unwrap();
    let mut init_files = BTreeMap::new();
    init_files.insert("run.sh".into(), (TreeMode::Executable, exec_blob));
    init_files.insert("plain.txt".into(), (TreeMode::File, plain_blob));
    let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
    let base_commit = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: init_tree,
                    parents: vec![],
                    author: sig(10),
                    committer: sig(10),
                    gpgsig: None,
                    message: "base with executable\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &base_commit, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    let run_path = dir.path().join("run.sh");
    let plain_path = dir.path().join("plain.txt");
    fs::write(&run_path, b"#!/bin/sh\necho v1\n").unwrap();
    fs::write(&plain_path, b"hello\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Flip both executable bits opposite to the tracked modes on disk.
        fs::set_permissions(&run_path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&plain_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let no_filemode = SnapshotPolicy {
        respect_filemode: false,
        ..SnapshotPolicy::default()
    };
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(20),
        &no_filemode,
    )
    .unwrap();
    assert!(
        !rep1.changed,
        "core.filemode=false must preserve prior executable modes without false diffs"
    );
    assert_eq!(rep1.commit_oid, base_commit.to_hex());

    // Editing content of `run.sh` (still 0o644 on disk) must retain `100755`.
    fs::write(&run_path, b"#!/bin/sh\necho v2\n").unwrap();
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(30),
        &no_filemode,
    )
    .unwrap();
    assert!(rep2.changed);
    let flat2 =
        flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
            .unwrap();
    assert_eq!(
        flat2.get("run.sh").map(|(m, _)| *m),
        Some(TreeMode::Executable)
    );
    assert_eq!(
        flat2.get("plain.txt").map(|(m, _)| *m),
        Some(TreeMode::File)
    );
    assert_eq!(
        repo.get_object(&flat2["run.sh"].1).unwrap().payload,
        b"#!/bin/sh\necho v2\n"
    );

    #[cfg(unix)]
    {
        // With `respect_filemode = true`, the flipped permissions ARE recorded.
        let rep3 = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(40),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        assert!(rep3.changed);
        let flat3 =
            flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep3.tree_oid).unwrap())
                .unwrap();
        assert_eq!(flat3.get("run.sh").map(|(m, _)| *m), Some(TreeMode::File));
        assert_eq!(
            flat3.get("plain.txt").map(|(m, _)| *m),
            Some(TreeMode::Executable)
        );
    }
}

#[test]
fn snapshot_nested_gitignore_negation_ignored_parent_and_core_excludes_file() {
    let excludes_dir = TempDir::new().unwrap();
    let excludes_path = excludes_dir.path().join("global ignore.txt");
    fs::write(&excludes_path, b"*.bak\n*.global\n").unwrap();

    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let excludes_cfg_val = excludes_path.display().to_string().replace('\\', "/");
    fs::write(
        repo.common_dir().join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\texcludesFile = \"{excludes_cfg_val}\" # global excludes\n"
        ),
    )
    .unwrap();
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();

    // Seed a tracked file inside `blocked_dir/` to verify that even when traversal must
    // visit an ignored directory for a tracked descendant, untracked files and `!` rules
    // inside that ignored parent directory can NEVER be re-included.
    let tracked_blob = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, b"v1\n".to_vec()))
        .unwrap();
    let mut init_files = BTreeMap::new();
    init_files.insert(
        "blocked_dir/tracked.txt".into(),
        (TreeMode::File, tracked_blob),
    );
    let init_tree = write_flat_tree(&mut repo, format, &init_files).unwrap();
    let base_commit = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: init_tree,
                    parents: vec![],
                    author: sig(10),
                    committer: sig(10),
                    gpgsig: None,
                    message: "seed tracked inside ignored dir\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &base_commit, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    fs::write(
        dir.path().join(".gitignore"),
        b"*.log\n!keep.global\nblocked_dir/\n!blocked_dir/reinclude.txt\npure_blocked/\n!pure_blocked/nope.txt\npartial_dir/*\n!partial_dir/allowed.txt\n",
    )
    .unwrap();

    fs::create_dir_all(dir.path().join("blocked_dir/nested")).unwrap();
    fs::write(dir.path().join("blocked_dir/.gitignore"), b"!inner.txt\n").unwrap();
    fs::write(dir.path().join("blocked_dir/tracked.txt"), b"v2-updated\n").unwrap();
    fs::write(dir.path().join("blocked_dir/reinclude.txt"), b"nope").unwrap();
    fs::write(dir.path().join("blocked_dir/inner.txt"), b"nope").unwrap();
    fs::write(dir.path().join("blocked_dir/untracked.txt"), b"nope").unwrap();
    fs::write(dir.path().join("blocked_dir/nested/deep.txt"), b"nope").unwrap();

    // Untracked nested Git repo inside an ignored parent must NOT become a gitlink.
    let ignored_sub = dir.path().join("blocked_dir/nested_repo");
    fs::create_dir_all(&ignored_sub).unwrap();
    let mut ignored_sub_repo = init_repo(&ignored_sub);
    let sub_empty_tree =
        write_flat_tree(&mut ignored_sub_repo, ObjectFormat::Sha1, &BTreeMap::new()).unwrap();
    let sub_commit = ignored_sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: sub_empty_tree,
                    parents: vec![],
                    author: sig(11),
                    committer: sig(11),
                    gpgsig: None,
                    message: "ignored sub\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    ignored_sub_repo
        .refs_mut()
        .update("refs/heads/main", &sub_commit, None)
        .unwrap();

    fs::create_dir_all(dir.path().join("pure_blocked")).unwrap();
    fs::write(dir.path().join("pure_blocked/nope.txt"), b"nope").unwrap();

    fs::create_dir_all(dir.path().join("partial_dir")).unwrap();
    fs::write(dir.path().join("partial_dir/dropped.txt"), b"drop").unwrap();
    fs::write(dir.path().join("partial_dir/allowed.txt"), b"allow").unwrap();

    fs::create_dir_all(dir.path().join("pkg/deep")).unwrap();
    fs::write(
        dir.path().join("pkg/.gitignore"),
        b"*.tmp\n!important.tmp\n!sub.log\n/anchored_in_pkg.txt\n",
    )
    .unwrap();
    fs::write(dir.path().join("pkg/drop.tmp"), b"drop").unwrap();
    fs::write(dir.path().join("pkg/important.tmp"), b"keep").unwrap();
    fs::write(dir.path().join("pkg/sub.log"), b"keep").unwrap();
    fs::write(dir.path().join("pkg/anchored_in_pkg.txt"), b"drop").unwrap();
    fs::write(dir.path().join("pkg/deep/anchored_in_pkg.txt"), b"keep").unwrap();

    fs::create_dir_all(dir.path().join("other")).unwrap();
    fs::write(dir.path().join("other/important.tmp"), b"keep").unwrap();
    fs::write(dir.path().join("other/sub.log"), b"drop").unwrap();

    fs::write(dir.path().join("drop.bak"), b"drop").unwrap();
    fs::write(dir.path().join("drop.global"), b"drop").unwrap();
    fs::write(dir.path().join("keep.global"), b"keep").unwrap();

    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(20),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    assert!(rep.changed);
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
        .unwrap();

    // `core.excludesFile` applied at lowest precedence; root `.gitignore` can negate it.
    assert!(!flat.contains_key("drop.bak"));
    assert!(!flat.contains_key("drop.global"));
    assert!(flat.contains_key("keep.global"));

    // Ignored parent dir: already-tracked file updates, NOTHING untracked is re-included.
    assert_eq!(
        repo.get_object(&flat["blocked_dir/tracked.txt"].1)
            .unwrap()
            .payload,
        b"v2-updated\n"
    );
    assert!(!flat.contains_key("blocked_dir/reinclude.txt"));
    assert!(!flat.contains_key("blocked_dir/inner.txt"));
    assert!(!flat.contains_key("blocked_dir/untracked.txt"));
    assert!(!flat.contains_key("blocked_dir/nested/deep.txt"));
    assert!(!flat.contains_key("blocked_dir/nested_repo"));
    assert!(!flat.contains_key("pure_blocked/nope.txt"));

    // Non-ignored parent (`partial_dir/*`) allows `!partial_dir/allowed.txt`.
    assert!(!flat.contains_key("partial_dir/dropped.txt"));
    assert!(flat.contains_key("partial_dir/allowed.txt"));

    // Nested `pkg/.gitignore` scoping & negation.
    assert!(!flat.contains_key("pkg/drop.tmp"));
    assert!(flat.contains_key("pkg/important.tmp"));
    assert!(flat.contains_key("pkg/sub.log"));
    assert!(!flat.contains_key("pkg/anchored_in_pkg.txt"));
    assert!(flat.contains_key("pkg/deep/anchored_in_pkg.txt"));
    assert!(flat.contains_key("other/important.tmp"));
    assert!(!flat.contains_key("other/sub.log"));

    // Unit-check `core.excludesFile` config parser and safe path resolution directly.
    let parsed = parse_core_excludes_file_from_text(
        "[core \"sub\"]\n\texcludesFile = /wrong\n[core]\n\texcludesFile = /first\n\texcludesfile = \"~/my ignore\" ; comment\n",
    );
    assert_eq!(parsed.as_deref(), Some("~/my ignore"));
    let wt = Path::new("/repo");
    assert_eq!(
        resolve_excludes_file_value(
            Some("~/my ignore"),
            wt,
            None,
            Some(Path::new("/srv/test-home"))
        ),
        Some(PathBuf::from("/srv/test-home/my ignore"))
    );
    assert_eq!(
        resolve_excludes_file_value(Some("~/my ignore"), wt, None, None),
        None
    );
    assert_eq!(
        resolve_excludes_file_value(
            Some("~other/ignore"),
            wt,
            None,
            Some(Path::new("/srv/test-home"))
        ),
        None
    );
    assert_eq!(
        resolve_excludes_file_value(
            Some(""),
            wt,
            Some(Path::new("/xdg")),
            Some(Path::new("/srv/test-home"))
        ),
        None
    );
    assert_eq!(
        resolve_excludes_file_value(Some("rel/ex.ignore"), wt, None, None),
        Some(PathBuf::from("/repo/rel/ex.ignore"))
    );
    assert_eq!(
        resolve_excludes_file_value(
            None,
            wt,
            Some(Path::new("/xdg")),
            Some(Path::new("/srv/test-home"))
        ),
        Some(PathBuf::from("/xdg/git/ignore"))
    );
    assert_eq!(
        resolve_excludes_file_value(None, wt, None, Some(Path::new("/srv/test-home"))),
        Some(PathBuf::from("/srv/test-home/.config/git/ignore"))
    );
    assert_eq!(
        resolve_excludes_file_value(
            Some("~/.config/./git/../git\\ignore"),
            wt,
            None,
            Some(Path::new("/srv/test-home"))
        ),
        Some(
            Path::new("/srv/test-home")
                .join(".config")
                .join("git")
                .join("ignore")
        )
    );
    let rel_norm =
        resolve_excludes_file_value(Some("./sub/../rel\\ex.ignore"), wt, None, None).unwrap();
    assert_eq!(rel_norm, wt.join("rel").join("ex.ignore"));
    assert!(!rel_norm.to_string_lossy().contains(".."));
}

#[test]
fn parse_ignore_rule_preserves_escaped_leading_hash_and_bang() {
    let hash_rule = parse_ignore_rule("\\#notes.txt", "").unwrap();
    assert!(!hash_rule.negated);
    assert_eq!(hash_rule.pattern, "#notes.txt");
    assert!(is_ignored_path(
        "#notes.txt",
        false,
        std::slice::from_ref(&hash_rule)
    ));
    assert!(!is_ignored_path(
        "notes.txt",
        false,
        std::slice::from_ref(&hash_rule)
    ));

    let bang_rule = parse_ignore_rule("\\!important.txt", "").unwrap();
    assert!(!bang_rule.negated);
    assert_eq!(bang_rule.pattern, "!important.txt");
    assert!(is_ignored_path(
        "!important.txt",
        false,
        std::slice::from_ref(&bang_rule)
    ));
    assert!(!is_ignored_path(
        "important.txt",
        false,
        std::slice::from_ref(&bang_rule)
    ));

    let bang_inner_rule = parse_ignore_rule("\\!important!.txt", "").unwrap();
    assert_eq!(bang_inner_rule.pattern, "!important!.txt");
    assert!(is_ignored_path(
        "!important!.txt",
        false,
        std::slice::from_ref(&bang_inner_rule)
    ));
    assert!(!is_ignored_path(
        "important!.txt",
        false,
        std::slice::from_ref(&bang_inner_rule)
    ));

    let bare_hash = parse_ignore_rule("\\#", "").unwrap();
    assert_eq!(bare_hash.pattern, "#");
    assert!(is_ignored_path(
        "#",
        false,
        std::slice::from_ref(&bare_hash)
    ));

    let bare_bang = parse_ignore_rule("\\!", "").unwrap();
    assert_eq!(bare_bang.pattern, "!");
    assert!(is_ignored_path(
        "!",
        false,
        std::slice::from_ref(&bare_bang)
    ));

    // End-to-end working copy snapshot verifies literal `#` and `!` filenames are ignored
    // while unprefixed names remain tracked.
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    fs::write(
        dir.path().join(".gitignore"),
        b"\\#notes.txt\n\\!important.txt\n",
    )
    .unwrap();
    fs::write(dir.path().join("#notes.txt"), b"ignored-hash").unwrap();
    fs::write(dir.path().join("notes.txt"), b"tracked-notes").unwrap();
    fs::write(dir.path().join("!important.txt"), b"ignored-bang").unwrap();
    fs::write(dir.path().join("important.txt"), b"tracked-important").unwrap();

    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
        .unwrap();
    assert!(!flat.contains_key("#notes.txt"));
    assert!(flat.contains_key("notes.txt"));
    assert!(!flat.contains_key("!important.txt"));
    assert!(flat.contains_key("important.txt"));
}

#[test]
fn snapshot_detects_same_tick_same_length_file_edit() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let policy = SnapshotPolicy::default();

    let racy_path = dir.path().join("racy.txt");
    fs::write(&racy_path, b"alpha-12345\n").unwrap();
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(100),
        &policy,
    )
    .unwrap();
    assert!(rep1.changed);

    let orig_mtime = fs::metadata(&racy_path).unwrap().modified().unwrap();
    // Rewrite with identical byte length (12 bytes) and explicitly restore identical mtime.
    fs::write(&racy_path, b"omega-98765\n").unwrap();
    let file = fs::File::options().write(true).open(&racy_path).unwrap();
    file.set_modified(orig_mtime).unwrap();
    drop(file);
    assert_eq!(fs::metadata(&racy_path).unwrap().len(), 12);
    assert_eq!(
        fs::metadata(&racy_path).unwrap().modified().unwrap(),
        orig_mtime
    );

    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &policy,
    )
    .unwrap();
    assert!(
        rep2.changed,
        "same-tick same-length file edit must be detected cleanly"
    );
    let flat2 =
        flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep2.tree_oid).unwrap())
            .unwrap();
    assert_eq!(
        repo.get_object(&flat2["racy.txt"].1).unwrap().payload,
        b"omega-98765\n"
    );

    let rep3 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &policy,
    )
    .unwrap();
    assert!(!rep3.changed);
}

#[test]
fn snapshot_conflict_resolution_and_gitfile_submodule_and_sparse_collision() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();

    // 1. file/dir conflict resolved cleanly by replacing directory with regular file.
    let t_base = write_flat_tree(&mut repo, format, &BTreeMap::new()).unwrap();
    let dir_side_blob = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, b"dir-side\n"))
        .unwrap();
    let mut ours_map = BTreeMap::new();
    ours_map.insert("item/child.txt".into(), (TreeMode::File, dir_side_blob));
    let t_ours = write_flat_tree(&mut repo, format, &ours_map).unwrap();

    let file_side_blob = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, b"file-side\n"))
        .unwrap();
    let mut theirs_map = BTreeMap::new();
    theirs_map.insert("item".into(), (TreeMode::File, file_side_blob));
    let t_theirs = write_flat_tree(&mut repo, format, &theirs_map).unwrap();

    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &ConflictExpr::three_way(Some(t_base), Some(t_ours), Some(t_theirs)),
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
    )
    .unwrap();
    assert!(outcome.conflict_manifest.is_some());
    let (c_conf, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![],
                author: sig(100),
                committer: sig(100),
                message: "file-dir conflicted draft\n".into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: outcome.conflict_manifest,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &c_conf, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    // Materialize directory side and edit an unrelated file -> conflict MUST remain.
    fs::create_dir_all(dir.path().join("item")).unwrap();
    fs::write(dir.path().join("item/child.txt"), b"dir-side\n").unwrap();
    fs::write(dir.path().join("other.txt"), b"unrelated\n").unwrap();
    let rep1 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let env1 = kstore
        .get_envelope(&Oid::from_hex(&rep1.commit_oid).unwrap())
        .unwrap()
        .unwrap();
    assert!(env1.has_conflicts());

    // Resolve file/dir conflict by replacing directory `item/` with regular file `item`.
    fs::remove_dir_all(dir.path().join("item")).unwrap();
    fs::write(dir.path().join("item"), b"resolved-as-file\n").unwrap();
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let env2 = kstore
        .get_envelope(&Oid::from_hex(&rep2.commit_oid).unwrap())
        .unwrap()
        .unwrap();
    assert!(!env2.has_conflicts());

    // 2. On Unix, resolving a conflicted file by replacing it with a symlink clears conflict.
    #[cfg(unix)]
    {
        let b_base = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"a\nbase\nc\n"))
            .unwrap();
        let b_ours = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"a\nours\nc\n"))
            .unwrap();
        let b_theirs = repo
            .store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, b"a\ntheirs\nc\n"))
            .unwrap();
        let mk = |r: &mut Repository, oid: Oid| {
            let mut m = BTreeMap::new();
            m.insert("doc.txt".into(), (TreeMode::File, oid));
            write_flat_tree(r, format, &m).unwrap()
        };
        let tb = mk(&mut repo, b_base);
        let to = mk(&mut repo, b_ours);
        let tt = mk(&mut repo, b_theirs);
        let txt_outcome = merge_trees_algebraic(
            repo.store_mut(),
            format,
            &ConflictExpr::three_way(Some(tb), Some(to), Some(tt)),
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
        )
        .unwrap();
        let (c_txt_conf, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: txt_outcome.git_tree_oid,
                    parents: vec![],
                    author: sig(110),
                    committer: sig(110),
                    message: "text conflicted draft\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: txt_outcome.conflict_manifest,
                    provenance: None,
                    visibility: Visibility::Draft,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c_txt_conf, None)
            .unwrap();
        kstore.reconcile_external_git(&repo, "default").unwrap();

        // Replace conflicted `doc.txt` with a symlink pointing to `other.txt`.
        std::os::unix::fs::symlink("other.txt", dir.path().join("doc.txt")).unwrap();
        let rep_sym = snapshot_working_copy(
            &mut repo,
            &kstore,
            dir.path(),
            "default",
            "dev",
            sig(111),
            &SnapshotPolicy::default(),
        )
        .unwrap();
        let env_sym = kstore
            .get_envelope(&Oid::from_hex(&rep_sym.commit_oid).unwrap())
            .unwrap()
            .unwrap();
        assert!(!env_sym.has_conflicts());
        let flat_sym = flatten_tree_with_mode(
            &repo,
            OidKind::Sha1,
            Oid::from_hex(&rep_sym.tree_oid).unwrap(),
        )
        .unwrap();
        assert_eq!(
            flat_sym.get("doc.txt").map(|(m, _)| *m),
            Some(TreeMode::Symlink)
        );
    }

    // 3. Absorbed `.git` file submodule resolves its own HEAD without touching superproject ODB.
    let sub_git_dir = repo.common_dir().join("modules/libsub");
    fs::create_dir_all(sub_git_dir.join("objects")).unwrap();
    fs::create_dir_all(sub_git_dir.join("refs/heads")).unwrap();
    fs::write(sub_git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        sub_git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    let mut sub_repo = Repository::open(&sub_git_dir).unwrap();
    let sub_blob = sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"sub-gitfile-inner\n"),
        )
        .unwrap();
    let mut sub_flat = BTreeMap::new();
    sub_flat.insert("inner.txt".into(), (TreeMode::File, sub_blob));
    let sub_tree = write_flat_tree(&mut sub_repo, ObjectFormat::Sha1, &sub_flat).unwrap();
    let sub_commit = sub_repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: sub_tree,
                    parents: vec![],
                    author: sig(120),
                    committer: sig(120),
                    gpgsig: None,
                    message: "gitfile submodule\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    sub_repo
        .refs_mut()
        .update("refs/heads/main", &sub_commit, None)
        .unwrap();

    let sub_wt = dir.path().join("vendor/libsub");
    fs::create_dir_all(&sub_wt).unwrap();
    fs::write(sub_wt.join(".git"), b"gitdir: ../../.git/modules/libsub\n").unwrap();
    fs::write(sub_wt.join("inner.txt"), b"sub-gitfile-inner\n").unwrap();
    let rep_sub = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(121),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    let flat_sub = flatten_tree_with_mode(
        &repo,
        OidKind::Sha1,
        Oid::from_hex(&rep_sub.tree_oid).unwrap(),
    )
    .unwrap();
    assert_eq!(
        flat_sub.get("vendor/libsub"),
        Some(&(TreeMode::Gitlink, sub_commit))
    );
    assert!(!flat_sub.contains_key("vendor/libsub/inner.txt"));
    assert!(repo.get_object(&sub_blob).is_err());

    // 4. Sparse path collision guard rejects ancestor/descendant collisions cleanly.
    let dummy_oid = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let mut sparse_flat = BTreeMap::new();
    sparse_flat.insert("a".into(), (TreeMode::File, dummy_oid));
    sparse_flat.insert("dir/file.txt".into(), (TreeMode::File, dummy_oid));
    assert!(has_path_collision(&sparse_flat, "a"));
    assert!(has_path_collision(&sparse_flat, "a/child.txt"));
    assert!(has_path_collision(&sparse_flat, "dir"));
    assert!(has_path_collision(&sparse_flat, "dir/file.txt"));
    assert!(!has_path_collision(&sparse_flat, "dir/other.txt"));
    assert!(!has_path_collision(&sparse_flat, "ab/child.txt"));
    assert!(!has_path_collision(&sparse_flat, "di"));
}

#[test]
fn has_crlf_and_strip_crlf_in_place_cover_edge_cases() {
    assert!(!has_crlf(b""));
    assert!(!has_crlf(b"hello\nworld\n"));
    assert!(!has_crlf(b"lone\rcr\rend\r"));
    assert!(has_crlf(b"\r\n"));
    assert!(has_crlf(b"a\r\nb\nc\r"));

    for (input, expected) in [
        (b"".as_slice(), b"".as_slice()),
        (b"hello\nworld\n".as_slice(), b"hello\nworld\n".as_slice()),
        (b"\r\n\r\n".as_slice(), b"\n\n".as_slice()),
        (b"a\r\nb\r\n".as_slice(), b"a\nb\n".as_slice()),
        (
            b"lone\rcr\r\nand\r".as_slice(),
            b"lone\rcr\nand\r".as_slice(),
        ),
        (b"only\r".as_slice(), b"only\r".as_slice()),
    ] {
        let mut buf = input.to_vec();
        strip_crlf_in_place(&mut buf);
        assert_eq!(buf, expected);
    }
}

#[test]
fn snapshot_parallel_cache_miss_matches_sequential_semantics_and_autocrlf() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();

    // Seed an intentional CRLF file in HEAD so autocrlf preserves it when edited.
    let intentional_crlf_oid = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, b"keep-crlf-v1\r\n"),
        )
        .unwrap();
    let mut init_flat = BTreeMap::new();
    init_flat.insert(
        "intentional.txt".into(),
        (TreeMode::File, intentional_crlf_oid),
    );
    let init_tree = write_flat_tree(&mut repo, format, &init_flat).unwrap();
    let init_commit = repo
        .store_mut()
        .put(
            format,
            &RawObject::new(
                ObjectKind::Commit,
                Commit {
                    tree: init_tree,
                    parents: vec![],
                    author: sig(100),
                    committer: sig(100),
                    gpgsig: None,
                    message: "seed crlf\n".into(),
                }
                .encode()
                .unwrap(),
            ),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &init_commit, None)
        .unwrap();
    kstore.reconcile_external_git(&repo, "default").unwrap();

    fs::write(dir.path().join(".gitignore"), b"*.bak\n").unwrap();
    fs::write(dir.path().join("intentional.txt"), b"keep-crlf-v2\r\n").unwrap();
    fs::write(dir.path().join(".env"), b"SECRET=123\n").unwrap();
    fs::write(dir.path().join("ignored.bak"), b"ignore me\n").unwrap();
    fs::write(dir.path().join("huge.bin"), vec![b'x'; 2048]).unwrap();

    // Create >= 32 files to trigger the bounded parallel cache-miss path.
    for i in 0..36usize {
        let name = format!("batch/file_{i:02}.txt");
        let full = dir.path().join(&name);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        if i % 2 == 0 {
            fs::write(&full, format!("line1-{i}\r\nline2-{i}\r\n")).unwrap();
        } else {
            fs::write(&full, format!("unix-{i}\n")).unwrap();
        }
    }

    let policy = SnapshotPolicy {
        max_file_bytes: 1024,
        autocrlf: true,
        ..SnapshotPolicy::default()
    };
    let rep = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(101),
        &policy,
    )
    .unwrap();
    assert!(rep.changed);
    assert_eq!(rep.secret_findings.len(), 1);
    assert_eq!(rep.secret_findings[0].path, ".env");
    assert!(rep.secret_findings[0].blocked);
    assert_eq!(rep.oversized_skipped.len(), 1);
    assert_eq!(rep.oversized_skipped[0].path, "huge.bin");

    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
        .unwrap();
    assert!(!flat.contains_key(".env"));
    assert!(!flat.contains_key("ignored.bak"));
    assert!(!flat.contains_key("huge.bin"));
    assert_eq!(
        repo.get_object(&flat["intentional.txt"].1).unwrap().payload,
        b"keep-crlf-v2\r\n"
    );
    for i in 0..36usize {
        let key = format!("batch/file_{i:02}.txt");
        let got = repo.get_object(&flat[&key].1).unwrap().payload;
        let exp = if i % 2 == 0 {
            format!("line1-{i}\nline2-{i}\n").into_bytes()
        } else {
            format!("unix-{i}\n").into_bytes()
        };
        assert_eq!(got, exp, "mismatch for {key}");
    }

    // Immediate re-snapshot hits dirstate cache and reports unchanged.
    let rep2 = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(102),
        &policy,
    )
    .unwrap();
    assert!(!rep2.changed);
    assert_eq!(rep2.tree_oid, rep.tree_oid);
}

#[test]
fn snapshot_resolves_core_symlinks_and_normalizes_windows_symlinks() {
    let dir = TempDir::new().unwrap();
    let repo = init_repo(dir.path());
    assert!(resolve_core_symlinks(&repo));

    fs::write(
        repo.common_dir().join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tsymlinks = false\n",
    )
    .unwrap();
    assert!(!resolve_core_symlinks(&repo));

    fs::write(
        repo.common_dir().join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tsymlinks = 0\n",
    )
    .unwrap();
    assert!(!resolve_core_symlinks(&repo));

    fs::write(
        repo.common_dir().join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tsymlinks = true\n",
    )
    .unwrap();
    assert!(resolve_core_symlinks(&repo));

    #[cfg(windows)]
    {
        let mut repo = repo;
        let kstore = KineticStore::open(repo.common_dir()).unwrap();
        fs::write(dir.path().join("target.txt"), b"ok\n").unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        let link = dir.path().join("sub/link.txt");
        if std::os::windows::fs::symlink_file(r"..\target.txt", &link).is_ok() {
            let rep = snapshot_working_copy(
                &mut repo,
                &kstore,
                dir.path(),
                "default",
                "dev",
                sig(105),
                &SnapshotPolicy::default(),
            )
            .unwrap();
            let flat =
                flatten_tree_with_mode(&repo, OidKind::Sha1, Oid::from_hex(&rep.tree_oid).unwrap())
                    .unwrap();
            assert_eq!(flat["sub/link.txt"].0, TreeMode::Symlink);
            assert_eq!(
                repo.get_object(&flat["sub/link.txt"].1).unwrap().payload,
                b"../target.txt"
            );
        }
    }
}

#[test]
fn snapshot_refreshes_primed_loose_dir_mask_and_buckets_seq_and_par() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let format = repo.object_format();
    let policy = SnapshotPolicy::default();

    // (a) Sequential path with absent fanout directory + primed loose_dir_mask & loose_buckets.
    let seq_bytes = b"probe-seq-cache-sync\n";
    let seq_oid = RawObject::new(ObjectKind::Blob, seq_bytes)
        .oid(format)
        .unwrap();
    let seq_hex = seq_oid.to_hex();
    let _ = repo.store().pack_session().unwrap();
    assert!(repo.store().find_oid_prefix(&seq_hex[..8], 2).is_empty());

    fs::write(dir.path().join("probe_seq.txt"), seq_bytes).unwrap();
    let rep_seq = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(200),
        &policy,
    )
    .unwrap();
    assert!(rep_seq.changed);
    assert!(
        repo.store()
            .find_oid_prefix(&seq_hex[..8], 2)
            .contains(&seq_oid)
    );
    let seq_loaded = repo
        .store()
        .pack_session()
        .unwrap()
        .visit_object(&seq_oid, |k, p| (k, p.to_vec()))
        .unwrap();
    assert_eq!(seq_loaded, (ObjectKind::Blob, seq_bytes.to_vec()));

    // (b) Existing fanout directory with cached loose_buckets entry lacking the new OID.
    let seed_bytes = b"bucket-seed-0\n".to_vec();
    let seed_oid = RawObject::new(ObjectKind::Blob, seed_bytes.as_slice())
        .oid(format)
        .unwrap();
    let target_prefix = seed_oid.to_hex()[..2].to_string();
    let mut n = 1u32;
    let (bucket_bytes, bucket_oid) = loop {
        let cand = format!("bucket-probe-{n}\n").into_bytes();
        let oid = RawObject::new(ObjectKind::Blob, cand.as_slice())
            .oid(format)
            .unwrap();
        if oid != seed_oid && oid.to_hex().starts_with(&target_prefix) {
            break (cand, oid);
        }
        n += 1;
    };
    repo.store_mut()
        .put(
            format,
            &RawObject::new(ObjectKind::Blob, seed_bytes.as_slice()),
        )
        .unwrap();
    let bucket_hex = bucket_oid.to_hex();
    assert!(repo.store().find_oid_prefix(&bucket_hex[..8], 2).is_empty());

    fs::write(dir.path().join("probe_bucket.txt"), &bucket_bytes).unwrap();
    snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(201),
        &policy,
    )
    .unwrap();
    assert_eq!(
        repo.store().find_oid_prefix(&bucket_hex[..8], 2),
        vec![bucket_oid]
    );
    let bucket_loaded = repo
        .store()
        .pack_session()
        .unwrap()
        .visit_object(&bucket_oid, |k, p| (k, p.to_vec()))
        .unwrap();
    assert_eq!(bucket_loaded, (ObjectKind::Blob, bucket_bytes));

    // (c) Parallel path (>= 16 cache-miss files) refreshes primed loose caches on same Repository.
    let mut par_expected = Vec::with_capacity(16);
    for i in 0..16usize {
        let payload = format!("parallel-cache-sync-item-{i:02}\n").into_bytes();
        let oid = RawObject::new(ObjectKind::Blob, payload.as_slice())
            .oid(format)
            .unwrap();
        par_expected.push((i, payload, oid));
    }
    let _ = repo.store().pack_session().unwrap();
    for (_, _, oid) in &par_expected {
        let hex = oid.to_hex();
        assert!(repo.store().find_oid_prefix(&hex[..8], 2).is_empty());
    }
    for (i, payload, _) in &par_expected {
        fs::write(dir.path().join(format!("par_{i:02}.txt")), payload).unwrap();
    }
    snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(202),
        &policy,
    )
    .unwrap();
    let session = repo.store().pack_session().unwrap();
    for (_, payload, oid) in &par_expected {
        let hex = oid.to_hex();
        assert!(repo.store().find_oid_prefix(&hex[..8], 2).contains(oid));
        let loaded = session.visit_object(oid, |k, p| (k, p.to_vec())).unwrap();
        assert_eq!(loaded, (ObjectKind::Blob, payload.clone()));
    }
}

#[test]
fn snapshot_refuses_to_amend_commit_reachable_from_remote_ref_or_published() {
    use crate::absorb::write_flat_tree;
    use crate::store::KineticCommitSpec;

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("README.md"), b"base\n").unwrap();
    let mut repo = init_repo(dir.path());
    let blob_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"base\n"),
        )
        .unwrap();
    let mut flat_base = BTreeMap::new();
    flat_base.insert("README.md".to_string(), (TreeMode::File, blob_base));
    let base_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat_base).unwrap();
    let root_bytes = Commit {
        tree: base_tree,
        parents: Vec::new(),
        author: sig(100),
        committer: sig(100),
        message: "root\n".into(),
        gpgsig: None,
    }
    .encode()
    .unwrap();
    let root_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, root_bytes),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &root_oid, None)
        .unwrap();
    repo.refs_mut()
        .update("refs/remotes/origin/main", &root_oid, None)
        .unwrap();

    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    let blob_pushed = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"pushed\n"),
        )
        .unwrap();
    let mut flat_pushed = BTreeMap::new();
    flat_pushed.insert("README.md".to_string(), (TreeMode::File, blob_pushed));
    let pushed_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat_pushed).unwrap();
    fs::write(dir.path().join("README.md"), b"pushed\n").unwrap();
    let pushed_uid = crate::envelope::ChangeUid::generate();
    let (pushed_oid, _) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: pushed_tree,
                parents: vec![root_oid],
                author: sig(110),
                committer: sig(110),
                message: "feat: pushed lane commit\n".into(),
                change_uid: pushed_uid,
                predecessors: Vec::new(),
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &pushed_oid, None)
        .unwrap();
    repo.refs_mut()
        .update("refs/remotes/origin/main", &pushed_oid, None)
        .unwrap();
    // Bind workspace `@` directly to the pushed commit (as after pushing `la`).
    let (heads, mut view) = kstore.journal().current_view().unwrap();
    view.workspaces.insert(
        "default".into(),
        crate::journal::WorkspaceView {
            workspace_id: "default".into(),
            commit_oid: pushed_oid.to_hex(),
            change_uid: Some(pushed_uid.to_base32()),
        },
    );
    kstore
        .journal()
        .commit_op(heads, &view, "dev", "default", vec!["arks".into()], "bind")
        .unwrap();

    // Uncommitted sibling edit lands in working tree; snapshot MUST NOT amend `pushed_oid`!
    fs::write(dir.path().join("sibling.txt"), b"sibling\n").unwrap();
    let report = snapshot_working_copy(
        &mut repo,
        &kstore,
        dir.path(),
        "default",
        "dev",
        sig(120),
        &SnapshotPolicy::default(),
    )
    .unwrap();
    assert!(report.changed);
    assert_ne!(report.commit_oid, pushed_oid.to_hex());
    let child_oid = Oid::from_hex(&report.commit_oid).unwrap();
    let child_commit = Commit::decode(&repo.get_object(&child_oid).unwrap().payload).unwrap();
    assert_eq!(
        child_commit.parents,
        vec![pushed_oid],
        "snapshot must spawn child on immutable commit rather than amending it"
    );
    assert_eq!(
        repo.refs().resolve("refs/heads/main").unwrap(),
        pushed_oid,
        "refs/heads/main must stay at pushed_oid"
    );
}
