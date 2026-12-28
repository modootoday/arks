use super::*;
use crate::absorb::{flatten_tree_with_mode, write_flat_tree};
use crate::envelope::{CHANGE_ID_TRAILER_KEY, extract_change_id_trailer};
use crate::error::KineticError;
use crate::format::{is_kinetic_enabled, kinetic_root, lanes_dir};
use crate::store::KineticStore;
use arks_hash::ObjectFormat;
use arks_index::Index;
use arks_lease::IntentLeaseStore;
use arks_object::{Commit, ObjectKind, RawObject, Signature, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;
use tempfile::TempDir;

fn sig(ts: i64) -> Signature {
    Signature {
        name: "Dev".into(),
        email: "dev@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    }
}

fn init_repo_with_files(dir: &Path, files: &[(&str, &[u8])]) -> (Repository, Oid) {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    let mut repo = Repository::open(&git_dir).unwrap();

    let mut flat = BTreeMap::new();
    for &(rel, bytes) in files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, bytes).unwrap();
        let blob = repo
            .store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
            .unwrap();
        flat.insert(rel.to_string(), (TreeMode::File, blob));
    }
    let tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &flat).unwrap();
    let commit = Commit {
        tree,
        parents: Vec::new(),
        author: sig(100),
        committer: sig(100),
        gpgsig: None,
        message: "initial commit\n".into(),
    };
    let payload = commit.encode().unwrap();
    let head_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &head_oid, None)
        .unwrap();
    (repo, head_oid)
}

fn read_commit_file(repo: &Repository, commit_oid: Oid, path: &str) -> Option<String> {
    let raw = repo.get_object(&commit_oid).unwrap();
    let commit = Commit::decode(&raw.payload).unwrap();
    let flat = flatten_tree_with_mode(repo, OidKind::Sha1, commit.tree).unwrap();
    let (_, blob_oid) = flat.get(path).copied()?;
    let bytes = repo.get_object(&blob_oid).unwrap().payload;
    Some(String::from_utf8(bytes).unwrap())
}

#[test]
fn lane_name_validation_and_path_traversal_rejection() {
    for valid in ["a", "feat-auth", "lane_01.fix", "A9-b_c.d", &"x".repeat(64)] {
        assert!(
            validate_lane_name(valid).is_ok(),
            "expected valid lane name: `{valid}`"
        );
    }

    let too_long = "a".repeat(65);
    for bad in [
        "",
        ".",
        "..",
        "a..b",
        "feat/auth",
        "feat\\auth",
        "feat:auth",
        "feat\0auth",
        "feat auth",
        "feat\nauth",
        "-leading",
        "_leading",
        ".leading",
        "trailing.",
        "foo.lock",
        "foo.LOCK",
        "../escape",
        too_long.as_str(),
    ] {
        assert!(
            matches!(validate_lane_name(bad), Err(KineticError::InvalidFormat(_))),
            "expected InvalidFormat for bad lane name: {bad:?}"
        );
    }

    let dir = TempDir::new().unwrap();
    let common = dir.path();
    let path = lane_manifest_path(common, "feat-auth").unwrap();
    assert_eq!(path, lanes_dir(common).join("feat-auth.json"));
    assert!(lane_manifest_path(common, "../etc").is_err());

    for bad_rel in [
        "",
        "/abs/path",
        "a\\b",
        "C:foo",
        "a\0b",
        "a/../b",
        "./a",
        "a//b",
        "dir/",
    ] {
        assert!(
            matches!(
                validate_repo_rel_path(bad_rel),
                Err(KineticError::InvalidFormat(_))
            ),
            "expected InvalidFormat for bad rel path {bad_rel:?}"
        );
    }
}

#[test]
fn read_only_list_and_status_do_not_initialize_kinetic() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) = init_repo_with_files(dir.path(), &[("README.md", b"hello\n")]);

    assert!(!is_kinetic_enabled(repo.common_dir()));
    assert!(list_lanes(repo.common_dir()).unwrap().is_empty());
    assert!(
        list_lanes_filtered(repo.common_dir(), Some(true))
            .unwrap()
            .is_empty()
    );

    let status = lane_status(&mut repo, dir.path(), None).unwrap();
    assert!(status.lanes.is_empty());
    assert!(!is_kinetic_enabled(repo.common_dir()));
    assert!(!kinetic_root(repo.common_dir()).exists());
}

#[test]
fn create_list_and_status_lanes_and_unassigned_changes() {
    let dir = TempDir::new().unwrap();
    let (mut repo, head_oid) = init_repo_with_files(
        dir.path(),
        &[("src/lib.rs", b"line1\nline2\nline3\nline4\nline5\n")],
    );
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let lane_a = create_lane(
        &mut repo,
        &kstore,
        "lane-a",
        None,
        Some("auth work"),
        true,
        "dev",
        "ws-main",
    )
    .unwrap();
    assert_eq!(lane_a.schema, LANE_SCHEMA_VERSION);
    assert_eq!(lane_a.base_commit_oid, head_oid.to_hex());
    assert_eq!(lane_a.head_commit_oid, head_oid.to_hex());
    assert!(lane_a.applied);

    let lane_b = create_lane(
        &mut repo, &kstore, "lane-b", None, None, false, "dev", "ws-main",
    )
    .unwrap();
    assert!(!lane_b.applied);

    assert_eq!(
        list_lanes_filtered(repo.common_dir(), None).unwrap().len(),
        2
    );
    assert_eq!(
        list_lanes_filtered(repo.common_dir(), Some(true))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        list_lanes_filtered(repo.common_dir(), Some(false))
            .unwrap()
            .len(),
        1
    );

    fs::write(dir.path().join("src/new.rs"), b"pub fn x() {}\n").unwrap();
    fs::write(
        dir.path().join("src/lib.rs"),
        b"line1\nline2_mod\nline3\nline4\nline5\n",
    )
    .unwrap();

    let status = lane_status(&mut repo, dir.path(), None).unwrap();
    assert_eq!(status.lanes.len(), 2);
    assert_eq!(status.unassigned_files, vec!["src/new.rs".to_string()]);
    assert_eq!(status.unassigned_hunks.len(), 1);
    assert_eq!(status.unassigned_hunks[0].path, "src/lib.rs");
}

#[test]
fn two_lane_disjoint_same_file_hunks_commit_independently_preserving_sibling_edits() {
    let dir = TempDir::new().unwrap();
    let initial_lib = (1..=20)
        .map(|i| format!("line_{i}\n"))
        .collect::<Vec<_>>()
        .join("");
    let (mut repo, base_oid) = init_repo_with_files(
        dir.path(),
        &[
            ("src/lib.rs", initial_lib.as_bytes()),
            ("README.md", b"v1\n"),
        ],
    );
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo, &kstore, "lane-a", None, None, true, "dev", "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo, &kstore, "lane-b", None, None, true, "dev", "ws-1",
    )
    .unwrap();

    // Both lanes edit disjoint intervals in `src/lib.rs` (lane-a adds 2 extra lines near top!)
    // plus separate new files `src/a.rs` and `src/b.rs`.
    let mut edited_lines: Vec<String> = (1..=20).map(|i| format!("line_{i}\n")).collect();
    edited_lines[1] = "line_2_lane_a_1\nline_2_lane_a_2\nline_2_lane_a_3\n".to_string();
    edited_lines[14] = "line_15_lane_b\n".to_string();
    let edited_lib = edited_lines.join("");
    fs::write(dir.path().join("src/lib.rs"), edited_lib.as_bytes()).unwrap();
    fs::write(dir.path().join("src/a.rs"), b"pub fn a() {}\n").unwrap();
    fs::write(dir.path().join("src/b.rs"), b"pub fn b() {}\n").unwrap();

    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "src/a.rs",
        "dev",
        "ws-1",
    )
    .unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "src/lib.rs:2-4",
        "dev",
        "ws-1",
    )
    .unwrap();

    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "src/b.rs",
        "dev",
        "ws-1",
    )
    .unwrap();
    // Line 15 in base is now lines 17..17 in working tree.
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "src/lib.rs:17-17",
        "dev",
        "ws-1",
    )
    .unwrap();

    let commit_a = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "feat(a): top hunk and a.rs\n",
        sig(200),
        sig(200),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();

    let c_a_oid = Oid::from_hex(&commit_a.commit_oid).unwrap();
    let c_a_obj = Commit::decode(&repo.get_object(&c_a_oid).unwrap().payload).unwrap();
    assert_eq!(c_a_obj.parents, vec![base_oid]);
    assert!(
        c_a_obj.message.contains(CHANGE_ID_TRAILER_KEY),
        "commit must carry Arks-Change-Id trailer"
    );
    assert_eq!(
        extract_change_id_trailer(&c_a_obj.message)
            .unwrap()
            .to_base32(),
        commit_a.change_uid
    );
    assert_eq!(
        read_commit_file(&repo, c_a_oid, "src/a.rs").as_deref(),
        Some("pub fn a() {}\n")
    );
    assert!(
        read_commit_file(&repo, c_a_oid, "src/b.rs").is_none(),
        "lane-a commit must not sweep lane-b's src/b.rs"
    );
    let lib_in_a = read_commit_file(&repo, c_a_oid, "src/lib.rs").unwrap();
    assert!(lib_in_a.contains("line_2_lane_a_1"));
    assert!(
        !lib_in_a.contains("line_15_lane_b"),
        "lane-a commit must not sweep lane-b's hunk in src/lib.rs"
    );
    assert!(lib_in_a.contains("line_15\n"));

    // Sibling lane-b's uncommitted edits MUST remain byte-for-byte intact on disk!
    assert_eq!(
        fs::read_to_string(dir.path().join("src/b.rs")).unwrap(),
        "pub fn b() {}\n"
    );
    let disk_lib = fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
    assert_eq!(disk_lib, edited_lib);

    // `.git/index` stays aligned with HEAD (`base_oid`) so unintegrated lane commits
    // are not left staged for accidental stock `git commit` pickup; `refs/arks/lanes/lane-a`
    // pins `c_a_oid` for GC reachability.
    let index = Index::read_path(&repo.index_path(), OidKind::Sha1).unwrap();
    assert!(!index.entries.iter().any(|e| e.path == "src/a.rs"));
    assert!(!index.entries.iter().any(|e| e.path == "src/b.rs"));
    assert_eq!(
        repo.refs()
            .resolve(&crate::lanes::lane_ref_name("lane-a"))
            .unwrap(),
        c_a_oid
    );

    // lane-b's hunk was refreshed for the +2 line shift and can now commit independently onto base_oid!
    let lane_b_after_a = load_lane(repo.common_dir(), "lane-b").unwrap();
    assert_eq!(lane_b_after_a.owned_hunks.len(), 1);
    assert_eq!(lane_b_after_a.owned_hunks[0].base_start, 17);

    let commit_b = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "feat(b): bottom hunk and b.rs\n",
        sig(201),
        sig(201),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    let c_b_oid = Oid::from_hex(&commit_b.commit_oid).unwrap();
    let c_b_obj = Commit::decode(&repo.get_object(&c_b_oid).unwrap().payload).unwrap();
    assert_eq!(c_b_obj.parents, vec![base_oid]);
    assert!(read_commit_file(&repo, c_b_oid, "src/a.rs").is_none());
    assert_eq!(
        read_commit_file(&repo, c_b_oid, "src/b.rs").as_deref(),
        Some("pub fn b() {}\n")
    );
    let lib_in_b = read_commit_file(&repo, c_b_oid, "src/lib.rs").unwrap();
    assert!(lib_in_b.contains("line_15_lane_b"));
    assert!(!lib_in_b.contains("line_2_lane_a_1"));

    // Composite working tree still contains both lane-a and lane-b changes!
    let final_disk_lib = fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
    assert!(final_disk_lib.contains("line_2_lane_a_1"));
    assert!(final_disk_lib.contains("line_15_lane_b"));
}

#[test]
fn same_hunk_overlap_fails_closed_without_partial_commit() {
    let dir = TempDir::new().unwrap();
    let (mut repo, base_oid) = init_repo_with_files(dir.path(), &[("app.txt", b"a\nb\nc\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo, &kstore, "lane-a", None, None, true, "dev", "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo, &kstore, "lane-b", None, None, true, "dev", "ws-1",
    )
    .unwrap();

    fs::write(dir.path().join("app.txt"), b"a\nb_changed\nc\n").unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "app.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap();

    // Assigning the same hunk to lane-b MUST fail closed.
    let assign_err = assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "app.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap_err();
    assert!(matches!(assign_err, KineticError::LaneConflict(_)));

    // Even if overlapping ownership is manually persisted, commit_lane MUST fail closed.
    let hunks = decompose_file_hunks("app.txt", b"a\nb\nc\n", b"a\nb_changed\nc\n").unwrap();
    let mut lb = load_lane(repo.common_dir(), "lane-b").unwrap();
    lb.owned_hunks = hunks;
    save_lane(repo.common_dir(), &lb).unwrap();

    let commit_err = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "should fail\n",
        sig(200),
        sig(200),
        false,
        "dev",
        "ws-1",
    )
    .unwrap_err();
    assert!(matches!(commit_err, KineticError::LaneConflict(_)));
    assert_eq!(
        load_lane(repo.common_dir(), "lane-a")
            .unwrap()
            .head_commit_oid,
        base_oid.to_hex()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("app.txt")).unwrap(),
        "a\nb_changed\nc\n"
    );
}

#[test]
fn unapply_and_apply_lossless_round_trip_and_conflict_manifest() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) =
        init_repo_with_files(dir.path(), &[("shared.txt", b"1\n2\n3\n4\n5\n6\n7\n8\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo, &kstore, "lane-a", None, None, true, "dev", "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo, &kstore, "lane-b", None, None, true, "dev", "ws-1",
    )
    .unwrap();

    fs::write(
        dir.path().join("shared.txt"),
        b"1\n2_lane_a\n3\n4\n5\n6\n7_lane_b\n8\n",
    )
    .unwrap();
    fs::write(dir.path().join("only_a.txt"), b"from_a\n").unwrap();

    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "only_a.txt",
        "dev",
        "ws-1",
    )
    .unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "shared.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "shared.txt:7-7",
        "dev",
        "ws-1",
    )
    .unwrap();

    let unapplied = unapply_lane(&mut repo, &kstore, dir.path(), "lane-a", "dev", "ws-1").unwrap();
    assert!(!unapplied.lane.applied);
    assert!(unapplied.unapplied_tree_oid.is_some());
    assert!(!dir.path().join("only_a.txt").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
        "1\n2\n3\n4\n5\n6\n7_lane_b\n8\n"
    );

    // Re-apply cleanly restores both `only_a.txt` and `2_lane_a` alongside `7_lane_b`.
    let applied = apply_lane(&mut repo, &kstore, dir.path(), "lane-a", "dev", "ws-1").unwrap();
    assert!(applied.lane.applied);
    assert!(applied.conflict_manifest_id.is_none());
    assert_eq!(
        fs::read_to_string(dir.path().join("only_a.txt")).unwrap(),
        "from_a\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
        "1\n2_lane_a\n3\n4\n5\n6\n7_lane_b\n8\n"
    );

    // Now unapply lane-a again, edit line 2 on disk under lane-b, and apply lane-a -> ConflictManifest!
    unapply_lane(&mut repo, &kstore, dir.path(), "lane-a", "dev", "ws-1").unwrap();
    fs::write(
        dir.path().join("shared.txt"),
        b"1\n2_lane_b_conflict\n3\n4\n5\n6\n7_lane_b\n8\n",
    )
    .unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-b",
        "shared.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap();

    let applied_conflict =
        apply_lane(&mut repo, &kstore, dir.path(), "lane-a", "dev", "ws-1").unwrap();
    assert!(applied_conflict.conflict_manifest_id.is_some());
    assert_eq!(
        applied_conflict.conflicted_paths,
        vec!["shared.txt".to_string()]
    );
    let manifest_id = applied_conflict.conflict_manifest_id.unwrap();
    assert!(
        !kstore
            .get_conflict_manifest(&manifest_id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn kjournal_undo_reverses_commit_lane_and_unapply_cleanly() {
    let dir = TempDir::new().unwrap();
    let (mut repo, base_oid) = init_repo_with_files(dir.path(), &[("file.txt", b"one\ntwo\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo, &kstore, "lane-a", None, None, true, "dev", "ws-1",
    )
    .unwrap();
    fs::write(dir.path().join("file.txt"), b"one\ntwo_edit\n").unwrap();
    fs::write(dir.path().join("extra.txt"), b"extra\n").unwrap();

    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "file.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap();
    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "extra.txt",
        "dev",
        "ws-1",
    )
    .unwrap();

    let committed = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "feat: commit\n",
        sig(210),
        sig(210),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    assert_ne!(committed.commit_oid, base_oid.to_hex());
    assert!(
        load_lane(repo.common_dir(), "lane-a")
            .unwrap()
            .owned_files
            .is_empty()
    );

    // Undo commit_lane -> lane-a returns to base_oid with pending owned_files & owned_hunks restored!
    let preview = kstore.journal().preview_undo(1).unwrap();
    assert!(!preview.heads_removed.is_empty());

    let undone = undo_lane_op(&mut repo, &kstore, dir.path(), 1, "dev", "ws-1").unwrap();
    assert_eq!(undone.restored_lanes, vec!["lane-a".to_string()]);
    let restored_lane = load_lane(repo.common_dir(), "lane-a").unwrap();
    assert_eq!(restored_lane.head_commit_oid, base_oid.to_hex());
    assert_eq!(restored_lane.owned_files, vec!["extra.txt".to_string()]);
    assert_eq!(restored_lane.owned_hunks.len(), 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt")).unwrap(),
        "one\ntwo_edit\n"
    );
}

#[test]
fn absorb_into_lanes_routes_unambiguously_and_fails_closed_on_ambiguity() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) = init_repo_with_files(
        dir.path(),
        &[("a.txt", b"h1\nh2\nh3\n"), ("b.txt", b"x1\nx2\nx3\n")],
    );
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo, &kstore, "lane-a", None, None, true, "dev", "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo, &kstore, "lane-b", None, None, true, "dev", "ws-1",
    )
    .unwrap();

    // Commit an edit to `a.txt` on `lane-a` so ancestor commit provenance identifies `lane-a`.
    fs::write(dir.path().join("a.txt"), b"h1\nh2_by_a\nh3\n").unwrap();
    assign_hunk_spec(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "a.txt:2-2",
        "dev",
        "ws-1",
    )
    .unwrap();
    commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lane-a",
        "feat(a): touch h2\n",
        sig(220),
        sig(220),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();

    // Now edit line 2 in `a.txt` again (unassigned) + touch `b.txt` line 2 (owned by no lane).
    fs::write(dir.path().join("a.txt"), b"h1\nh2_by_a_followup\nh3\n").unwrap();
    fs::write(dir.path().join("b.txt"), b"x1\nx2_ambig\nx3\n").unwrap();

    let dry = absorb_into_lanes(&mut repo, &kstore, dir.path(), None, true, "dev", "ws-1").unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.routed.len(), 1);
    assert_eq!(dry.routed[0].lane, "lane-a");
    assert_eq!(dry.routed[0].path, "a.txt");
    assert_eq!(dry.ambiguous.len(), 1);
    assert_eq!(dry.ambiguous[0].path, "b.txt");
    // Dry run must NOT mutate disk.
    assert!(
        load_lane(repo.common_dir(), "lane-a")
            .unwrap()
            .owned_hunks
            .is_empty()
    );

    // Non-dry-run with ambiguous `b.txt` MUST fail closed.
    let err =
        absorb_into_lanes(&mut repo, &kstore, dir.path(), None, false, "dev", "ws-1").unwrap_err();
    assert!(matches!(err, KineticError::LaneConflict(_)));

    // Revert `b.txt` so only unambiguous `a.txt` remains -> succeeds!
    fs::write(dir.path().join("b.txt"), b"x1\nx2\nx3\n").unwrap();
    let applied =
        absorb_into_lanes(&mut repo, &kstore, dir.path(), None, false, "dev", "ws-1").unwrap();
    assert_eq!(applied.routed.len(), 1);
    assert!(applied.ambiguous.is_empty());
    assert!(applied.op_id.is_some());
    assert_eq!(
        load_lane(repo.common_dir(), "lane-a")
            .unwrap()
            .owned_hunks
            .len(),
        1
    );
}

#[test]
fn auto_attribute_unassigned_supports_arks_lane_and_lease_scopes() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) = init_repo_with_files(
        dir.path(),
        &[
            ("src/auth.rs", b"auth1\nauth2\n"),
            ("src/ui.rs", b"ui1\nui2\n"),
        ],
    );
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    create_lane(
        &mut repo,
        &kstore,
        "lane-auth",
        None,
        None,
        true,
        "dev",
        "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo, &kstore, "lane-ui", None, None, true, "dev", "ws-1",
    )
    .unwrap();

    // Acquire a scoped intent lease on `path:src/auth.rs` bound via `holder = "lane-auth"`.
    let mut lease_store = IntentLeaseStore::open(repo.common_dir()).unwrap();
    lease_store
        .acquire_path(
            "src/auth.rs",
            "lane-auth",
            "ws-1",
            1,
            Duration::from_secs(60),
            "lane:lane-auth",
        )
        .unwrap();

    fs::write(dir.path().join("src/auth.rs"), b"auth1\nauth2_new\n").unwrap();
    fs::write(dir.path().join("src/ui.rs"), b"ui1\nui2_new\n").unwrap();
    fs::write(dir.path().join("src/new_ui.rs"), b"new_ui\n").unwrap();

    // Lease routes `src/auth.rs` to `lane-auth`; preferred `ARKS_LANE=lane-ui` routes the rest to `lane-ui`.
    let out = auto_attribute_unassigned(
        &mut repo,
        &kstore,
        dir.path(),
        Some("lane-ui"),
        &[],
        arks_lease::now_ms(),
        "dev",
        "ws-1",
    )
    .unwrap();
    assert!(out.op_id.is_some());
    assert!(out.skipped_conflicts.is_empty());

    let auth_lane = load_lane(repo.common_dir(), "lane-auth").unwrap();
    assert_eq!(auth_lane.owned_hunks.len(), 1);
    assert_eq!(auth_lane.owned_hunks[0].path, "src/auth.rs");

    let ui_lane = load_lane(repo.common_dir(), "lane-ui").unwrap();
    assert_eq!(ui_lane.owned_files, vec!["src/new_ui.rs".to_string()]);
    assert_eq!(ui_lane.owned_hunks.len(), 1);
    assert_eq!(ui_lane.owned_hunks[0].path, "src/ui.rs");
}

#[test]
fn repeated_lease_attribution_replaces_hunk_without_duplication() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) = init_repo_with_files(dir.path(), &[("p1/v.txt", b"0\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    create_lane(&mut repo, &kstore, "l1", None, None, true, "dev", "ws-1").unwrap();

    let mut lease_store = IntentLeaseStore::open(repo.common_dir()).unwrap();
    lease_store
        .acquire_path("p1", "l1", "ws-1", 1, Duration::from_secs(60), "lane:l1")
        .unwrap();

    for i in 1..=5 {
        fs::write(dir.path().join("p1/v.txt"), format!("{i}\n")).unwrap();
        let _ = auto_attribute_unassigned(
            &mut repo,
            &kstore,
            dir.path(),
            None,
            &[],
            arks_lease::now_ms(),
            "dev",
            "ws-1",
        )
        .unwrap();
        let lane = load_lane(repo.common_dir(), "l1").unwrap();
        assert_eq!(
            lane.owned_hunks.len(),
            1,
            "iteration {i} duplicated hunks: {:?}",
            lane.owned_hunks
        );
    }

    let out = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "l1",
        "feat(p1): 5\n",
        sig(200),
        sig(200),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    assert_eq!(
        read_commit_file(&repo, Oid::from_hex(&out.commit_oid).unwrap(), "p1/v.txt").as_deref(),
        Some("5\n")
    );
}

#[test]
fn broken_sibling_hunk_never_blocks_disjoint_lane_commit() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) =
        init_repo_with_files(dir.path(), &[("p1/v.txt", b"0\n"), ("p2/v.txt", b"0\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    create_lane(&mut repo, &kstore, "l1", None, None, true, "dev", "ws-1").unwrap();
    create_lane(&mut repo, &kstore, "l2", None, None, true, "dev", "ws-1").unwrap();

    // Inject a stale/corrupted hunk into `l2` referencing a hash not present in `wt`.
    let mut l2 = load_lane(repo.common_dir(), "l2").unwrap();
    l2.owned_hunks.push(HunkOwnership {
        path: "p2/v.txt".into(),
        base_start: 1,
        base_count: 1,
        new_start: 1,
        new_count: 1,
        hunk_hash: "0000000000000000".into(),
    });
    save_lane(repo.common_dir(), &l2).unwrap();

    fs::write(dir.path().join("p1/v.txt"), b"1\n").unwrap();
    fs::write(dir.path().join("p2/v.txt"), b"uncommitted-p2\n").unwrap();
    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "l1",
        "p1/v.txt",
        "dev",
        "ws-1",
    )
    .unwrap();

    // Committing `l1` must succeed and preserve `p2/v.txt` untouched on disk.
    let out = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "l1",
        "feat(p1): isolated\n",
        sig(200),
        sig(200),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    assert_eq!(
        read_commit_file(&repo, Oid::from_hex(&out.commit_oid).unwrap(), "p1/v.txt").as_deref(),
        Some("1\n")
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("p2/v.txt")).unwrap(),
        "uncommitted-p2\n"
    );

    // Repair removes the stale broken hunk from `l2` and cleanly rebuilds ownership if leased.
    let mut lease_store = IntentLeaseStore::open(repo.common_dir()).unwrap();
    lease_store
        .acquire_path("p2", "l2", "ws-1", 1, Duration::from_secs(60), "lane:l2")
        .unwrap();
    let rep = repair_lanes(
        &mut repo,
        &kstore,
        dir.path(),
        Some("l2"),
        &[],
        arks_lease::now_ms(),
        "dev",
        "ws-1",
    )
    .unwrap();
    assert_eq!(rep.repaired_lanes[0].removed_stale_hunks, 1);
    assert_eq!(rep.repaired_lanes[0].attributed_hunks, 1);
    let repaired_l2 = load_lane(repo.common_dir(), "l2").unwrap();
    assert_eq!(repaired_l2.owned_hunks.len(), 1);
    assert_ne!(repaired_l2.owned_hunks[0].hunk_hash, "0000000000000000");
}

#[test]
fn commit_lane_waits_for_the_index_lock_and_changes_nothing_beside_one_that_stays() {
    let dir = TempDir::new().unwrap();
    let (mut repo, _) = init_repo_with_files(dir.path(), &[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    create_lane(&mut repo, &kstore, "la", None, None, true, "dev", "ws-1").unwrap();
    create_lane(&mut repo, &kstore, "lb", None, None, true, "dev", "ws-1").unwrap();

    // 1. Transient lock cleared after 200ms: retry succeeds with zero warnings.
    fs::write(dir.path().join("a.txt"), b"a2\n").unwrap();
    assign_file(&mut repo, &kstore, dir.path(), "la", "a.txt", "dev", "ws-1").unwrap();
    let lock_path = repo.index_path().with_extension("lock");
    let lock_file = repo.common_dir().join("index.lock");
    let _ = lock_path;
    fs::write(&lock_file, b"busy").unwrap();
    let lock_clone = lock_file.clone();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        let _ = fs::remove_file(lock_clone);
    });
    let out1 = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "la",
        "feat(a): transient lock\n",
        sig(200),
        sig(200),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    releaser.join().unwrap();
    assert!(
        out1.warnings.is_empty(),
        "unexpected warnings: {:?}",
        out1.warnings
    );

    // 2. A lock that stays: an error, and the lane is as before. The same call works afterwards.
    fs::write(dir.path().join("b.txt"), b"b2\n").unwrap();
    assign_file(&mut repo, &kstore, dir.path(), "lb", "b.txt", "dev", "ws-1").unwrap();
    let before = load_lane(repo.common_dir(), "lb").unwrap();
    let mut commit_lb = || {
        let message = "feat(b): beside a stuck index lock\n";
        let (author, committer) = (sig(300), sig(300));
        commit_lane(
            &mut repo,
            &kstore,
            dir.path(),
            "lb",
            message,
            author,
            committer,
            false,
            "dev",
            "ws-1",
        )
    };
    fs::write(&lock_file, b"stuck").unwrap();
    let refused = commit_lb().unwrap_err().to_string();
    assert!(refused.contains("index.lock"), "{refused}");
    let lb = load_lane(dir.path().join(".git").as_path(), "lb").unwrap();
    assert_eq!(lb.head_commit_oid, before.head_commit_oid);
    assert_eq!(lb.owned_files, before.owned_files);

    fs::remove_file(&lock_file).unwrap();
    let out2 = commit_lb().unwrap();
    assert!(out2.warnings.is_empty(), "{:?}", out2.warnings);
    let lb = load_lane(dir.path().join(".git").as_path(), "lb").unwrap();
    assert_eq!(lb.head_commit_oid, out2.commit_oid);
    assert!(lb.owned_files.is_empty());
}

fn init_plain_subrepo_commit(dir: &Path, file: &str, body: &[u8], ts: i64) -> (Repository, Oid) {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
    )
    .unwrap();
    let mut sub = Repository::open(&git_dir).unwrap();
    fs::write(dir.join(file), body).unwrap();
    let blob = sub
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, body.to_vec()),
        )
        .unwrap();
    let mut flat = BTreeMap::new();
    flat.insert(file.to_string(), (TreeMode::File, blob));
    let tree = write_flat_tree(&mut sub, ObjectFormat::Sha1, &flat).unwrap();
    let commit = Commit {
        tree,
        parents: Vec::new(),
        author: sig(ts),
        committer: sig(ts),
        message: "sub init\n".into(),
        gpgsig: None,
    };
    let payload = commit.encode().unwrap();
    let oid = sub
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap();
    sub.refs_mut()
        .update("refs/heads/main", &oid, None)
        .unwrap();
    (sub, oid)
}

fn commit_subrepo_bump(
    sub: &mut Repository,
    dir: &Path,
    parent: Oid,
    file: &str,
    body: &[u8],
    ts: i64,
) -> Oid {
    fs::write(dir.join(file), body).unwrap();
    let blob = sub
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, body.to_vec()),
        )
        .unwrap();
    let mut flat = BTreeMap::new();
    flat.insert(file.to_string(), (TreeMode::File, blob));
    let tree = write_flat_tree(sub, ObjectFormat::Sha1, &flat).unwrap();
    let commit = Commit {
        tree,
        parents: vec![parent],
        author: sig(ts),
        committer: sig(ts),
        message: "sub bump\n".into(),
        gpgsig: None,
    };
    let payload = commit.encode().unwrap();
    let oid = sub
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap();
    sub.refs_mut()
        .update("refs/heads/main", &oid, None)
        .unwrap();
    oid
}

#[test]
fn issue_797_submodule_gitlink_lane_bump_assign_commit_and_conflict() {
    let dir = TempDir::new().unwrap();
    let (mut repo, base_head) = init_repo_with_files(dir.path(), &[("README.md", b"root\n")]);
    let sub_dir = dir.path().join("apps/brand");
    let (mut sub_repo, sub_c1) = init_plain_subrepo_commit(&sub_dir, "brand.txt", b"v1\n", 10);

    let mut base_flat = BTreeMap::new();
    let readme_blob = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Blob, b"root\n".to_vec()),
        )
        .unwrap();
    base_flat.insert("README.md".into(), (TreeMode::File, readme_blob));
    base_flat.insert("apps/brand".into(), (TreeMode::Gitlink, sub_c1));
    let base_tree = write_flat_tree(&mut repo, ObjectFormat::Sha1, &base_flat).unwrap();
    let base_commit = Commit {
        tree: base_tree,
        parents: vec![base_head],
        author: sig(20),
        committer: sig(20),
        message: "add submodule\n".into(),
        gpgsig: None,
    };
    let payload = base_commit.encode().unwrap();
    let root_oid = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, payload),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &root_oid, None)
        .unwrap();

    let kstore = KineticStore::open(repo.common_dir()).unwrap();
    create_lane(
        &mut repo,
        &kstore,
        "lp",
        Some("refs/heads/main"),
        None,
        true,
        "dev",
        "ws-1",
    )
    .unwrap();
    create_lane(
        &mut repo,
        &kstore,
        "lq",
        Some("refs/heads/main"),
        None,
        true,
        "dev",
        "ws-1",
    )
    .unwrap();

    // Clean initially.
    let clean = lane_status(&mut repo, dir.path(), None).unwrap();
    assert!(clean.unassigned_files.is_empty());
    assert!(clean.gitlink_changes.is_empty());

    // Bump submodule HEAD -> visible in lane_status + gitlink_changes.
    let sub_c2 = commit_subrepo_bump(&mut sub_repo, &sub_dir, sub_c1, "brand.txt", b"v2\n", 30);
    let dirty = lane_status(&mut repo, dir.path(), None).unwrap();
    assert_eq!(dirty.unassigned_files, vec!["apps/brand".to_string()]);
    assert_eq!(
        dirty.gitlink_changes.get("apps/brand"),
        Some(&GitlinkChange {
            old_oid: sub_c1.to_hex(),
            new_oid: sub_c2.to_hex(),
        })
    );

    // Assign & commit gitlink bump on `lp` as 160000.
    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lp",
        "apps/brand",
        "dev",
        "ws-1",
    )
    .unwrap();
    let out = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lp",
        "chore(pins): brand\n",
        sig(40),
        sig(40),
        false,
        "dev",
        "ws-1",
    )
    .unwrap();
    let tree_oid = Oid::from_hex(&out.tree_oid).unwrap();
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, tree_oid).unwrap();
    assert_eq!(flat.get("apps/brand"), Some(&(TreeMode::Gitlink, sub_c2)));

    // Second applied lane bumping the same gitlink differently must hit conflict on commit.
    let sub_c3 = commit_subrepo_bump(&mut sub_repo, &sub_dir, sub_c1, "brand.txt", b"v3\n", 50);
    assert_ne!(sub_c2, sub_c3);
    assign_file(
        &mut repo,
        &kstore,
        dir.path(),
        "lq",
        "apps/brand",
        "dev",
        "ws-1",
    )
    .unwrap();
    let conflict_err = commit_lane(
        &mut repo,
        &kstore,
        dir.path(),
        "lq",
        "chore(pins): conflicting brand\n",
        sig(60),
        sig(60),
        false,
        "dev",
        "ws-1",
    )
    .unwrap_err();
    assert!(
        matches!(conflict_err, KineticError::LaneConflict(_)),
        "expected LaneConflict on overlapping gitlink bump, got: {conflict_err}"
    );
}

/// A command looks at the index, waits for a lock, and another run writes the index meanwhile.
#[test]
fn an_index_changed_during_a_wait_is_synced_from_its_new_state() {
    let dir = TempDir::new().unwrap();
    let (repo, head) = init_repo_with_files(dir.path(), &[("a", b"1\n"), ("b", b"1\n")]);
    let tree = crate::lanes::projection::commit_tree_oid(&repo, &head).unwrap();
    let sync = || crate::lanes::projection::sync_index_to_tree(&repo, Some(dir.path()), tree);
    let path = repo.index_path();
    sync().unwrap();
    let mut index = Index::read_path_seen(&path, OidKind::Sha1).unwrap();
    index.entries.retain(|e| e.path != "a");
    let bytes = index.write(OidKind::Sha1).unwrap();
    fs::write(&path, bytes).unwrap();
    // `a` counts as staged for deletion by the other run; the time of `b` is written anew.
    fs::write(dir.path().join("b"), "22\n").unwrap();
    sync().unwrap();
    let now = Index::read_path(&path, OidKind::Sha1).unwrap();
    let names: Vec<&str> = now.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["b"]);
}

#[test]
fn issue_798_scan_working_tree_prunes_gitignore_and_trusts_clean_index() {
    use std::time::{Duration, SystemTime};

    let dir = TempDir::new().unwrap();
    let (repo, head) = init_repo_with_files(
        dir.path(),
        &[
            (".gitignore", b"node_modules/\n*.log\n"),
            ("pkg/.gitignore", b"dist/\n"),
            ("src/lib.rs", b"pub fn ok() -> i32 { 1 }\n"),
            ("pkg/app.rs", b"pub fn app() -> i32 { 2 }\n"),
        ],
    );

    // Populate gitignored directories that must be pruned without showing up untracked.
    fs::create_dir_all(dir.path().join("node_modules/dep/sub")).unwrap();
    fs::write(dir.path().join("node_modules/dep/sub/index.js"), "ignored").unwrap();
    fs::write(dir.path().join("debug.log"), "ignored").unwrap();
    fs::create_dir_all(dir.path().join("pkg/dist")).unwrap();
    fs::write(dir.path().join("pkg/dist/bundle.js"), "ignored").unwrap();

    // Seed a valid .git/index whose mtime is strictly newer than clean files so the stat cache hits.
    let head_tree = crate::lanes::projection::commit_tree_oid(&repo, &head).unwrap();
    let flat = flatten_tree_with_mode(&repo, OidKind::Sha1, head_tree).unwrap();
    crate::lanes::projection::sync_index_to_tree(&repo, Some(dir.path()), head_tree).unwrap();
    let index_path = repo.index_path();
    let future = SystemTime::now() + Duration::from_secs(10);
    let times = fs::FileTimes::new().set_modified(future);
    fs::OpenOptions::new()
        .write(true)
        .open(&index_path)
        .unwrap()
        .set_times(times)
        .unwrap();

    let state = crate::lanes::projection::scan_working_tree(&repo, dir.path(), &flat).unwrap();
    assert!(
        state.untracked_paths.is_empty(),
        "gitignored files must not appear untracked: {:?}",
        state.untracked_paths
    );
    assert!(state.modified_paths.is_empty());
    assert!(state.deleted_paths.is_empty());
    assert_eq!(
        state.wt_files.get("src/lib.rs").and_then(|e| e.clean_oid),
        flat.get("src/lib.rs").map(|(_, o)| *o),
        "clean tracked file matching index stat cache should record clean_oid without reading body"
    );

    // Editing a file must invalidate the stat cache and surface in modified_paths.
    fs::write(dir.path().join("src/lib.rs"), "pub fn ok() -> i32 { 42 }\n").unwrap();
    let edited = crate::lanes::projection::scan_working_tree(&repo, dir.path(), &flat).unwrap();
    assert!(edited.modified_paths.contains("src/lib.rs"));
    assert!(
        edited
            .wt_files
            .get("src/lib.rs")
            .and_then(|e| e.clean_oid)
            .is_none(),
        "modified file must bypass clean_oid and read fresh working tree bytes"
    );
}
