use super::*;
use crate::envelope::{ChangeUid, Visibility};
use arks_hash::ObjectFormat;
use arks_object::Signature;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn init_repo(dir: &Path) -> Repository {
    let git_dir = dir.join(".git");
    fs::create_dir_all(git_dir.join("objects")).unwrap();
    fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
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

fn mk_commit(
    repo: &mut Repository,
    kstore: &KineticStore,
    parents: Vec<Oid>,
    files: &[(&str, TreeMode, &[u8])],
    msg: &str,
    ts: i64,
) -> Oid {
    let mut flat = BTreeMap::new();
    for &(path, mode, bytes) in files {
        let oid = repo
            .store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Blob, bytes))
            .unwrap();
        flat.insert(path.to_string(), (mode, oid));
    }
    let tree = write_flat_tree(repo, ObjectFormat::Sha1, &flat).unwrap();
    let (oid, _) = kstore
        .create_kinetic_commit(
            repo,
            KineticCommitSpec {
                tree_oid: tree,
                parents,
                author: sig(ts),
                committer: sig(ts),
                message: msg.into(),
                change_uid: ChangeUid::generate(),
                predecessors: vec![],
                conflict_manifest: None,
                provenance: None,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .unwrap();
    oid
}

fn read_commit_file(repo: &Repository, commit_oid: Oid, path: &str) -> Option<(TreeMode, Vec<u8>)> {
    let c = Commit::decode(&repo.get_object(&commit_oid).unwrap().payload).unwrap();
    let flat = flatten_tree_with_mode(repo, OidKind::Sha1, c.tree).unwrap();
    let (mode, oid) = flat.get(path).copied()?;
    Some((mode, repo.get_object(&oid).unwrap().payload))
}

#[test]
fn absorb_multi_commit_line_offset_shift_preserves_exact_content() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let base = mk_commit(
        &mut repo,
        &kstore,
        vec![],
        &[("app.txt", TreeMode::File, b"header\nmiddle\nfooter\n")],
        "base\n",
        1,
    );
    let c0 = mk_commit(
        &mut repo,
        &kstore,
        vec![base],
        &[(
            "app.txt",
            TreeMode::File,
            b"header\nc0_a\nc0_b\nmiddle\nfooter\n",
        )],
        "c0\n",
        2,
    );
    let c1 = mk_commit(
        &mut repo,
        &kstore,
        vec![c0],
        &[(
            "app.txt",
            TreeMode::File,
            b"header\nc0_a\nc0_b\nmiddle\nc1_a\nc1_b\nfooter\n",
        )],
        "c1\n",
        3,
    );
    // Draft expands c0's 2 lines into 5 lines (shifting c1 by +3!) AND edits c1's lines.
    let draft = mk_commit(
        &mut repo,
        &kstore,
        vec![c1],
        &[(
            "app.txt",
            TreeMode::File,
            b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n",
        )],
        "draft\n",
        4,
    );

    let outcome = apply_absorb(
        &mut repo,
        &kstore,
        Some(base),
        &[c0, c1],
        draft,
        "dev",
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
        true,
    )
    .unwrap();

    assert_eq!(outcome.plan.absorbed.len(), 2);
    assert!(outcome.plan.unattributed.is_empty());

    let new_c0 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c0)
        .unwrap()
        .1;
    let new_c1 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c1)
        .unwrap()
        .1;

    assert_eq!(
        read_commit_file(&repo, new_c0, "app.txt").unwrap().1,
        b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nfooter\n"
    );
    assert_eq!(
        read_commit_file(&repo, new_c1, "app.txt").unwrap().1,
        b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n"
    );
    assert_eq!(
        read_commit_file(&repo, outcome.new_tip_oid, "app.txt")
            .unwrap()
            .1,
        b"header\nc0_1\nc0_2\nc0_3\nc0_4\nc0_5\nmiddle\nc1_X\nc1_Y\nfooter\n"
    );
}

#[test]
fn absorb_supports_file_deletion_mode_change_and_symlink_hunks() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let base = mk_commit(
        &mut repo,
        &kstore,
        vec![],
        &[("base.txt", TreeMode::File, b"immutable\n")],
        "base\n",
        1,
    );
    let c0 = mk_commit(
        &mut repo,
        &kstore,
        vec![base],
        &[
            ("base.txt", TreeMode::File, b"immutable\n"),
            ("temp.txt", TreeMode::File, b"drop me\n"),
            ("run.sh", TreeMode::File, b"#!/bin/sh\necho ok\n"),
            ("latest", TreeMode::Symlink, b"v1"),
        ],
        "c0 adds files\n",
        2,
    );
    let c1 = mk_commit(
        &mut repo,
        &kstore,
        vec![c0],
        &[
            ("base.txt", TreeMode::File, b"immutable\n"),
            ("temp.txt", TreeMode::File, b"drop me\n"),
            ("run.sh", TreeMode::File, b"#!/bin/sh\necho ok\n"),
            ("latest", TreeMode::Symlink, b"v1"),
            ("keep.txt", TreeMode::File, b"c1 file\n"),
        ],
        "c1 adds keep\n",
        3,
    );
    // Draft deletes temp.txt, makes run.sh executable, and retargets symlink latest -> v2.
    let draft = mk_commit(
        &mut repo,
        &kstore,
        vec![c1],
        &[
            ("base.txt", TreeMode::File, b"immutable\n"),
            ("run.sh", TreeMode::Executable, b"#!/bin/sh\necho ok\n"),
            ("latest", TreeMode::Symlink, b"v2"),
            ("keep.txt", TreeMode::File, b"c1 file\n"),
        ],
        "draft fixes\n",
        4,
    );

    let outcome = apply_absorb(
        &mut repo,
        &kstore,
        Some(base),
        &[c0, c1],
        draft,
        "dev",
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
        true,
    )
    .unwrap();

    assert_eq!(outcome.plan.absorbed.len(), 3);
    assert!(outcome.plan.unattributed.is_empty());

    let new_c0 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c0)
        .unwrap()
        .1;
    let new_c1 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c1)
        .unwrap()
        .1;

    assert!(read_commit_file(&repo, new_c0, "temp.txt").is_none());
    assert_eq!(
        read_commit_file(&repo, new_c0, "run.sh").unwrap().0,
        TreeMode::Executable
    );
    assert_eq!(
        read_commit_file(&repo, new_c0, "latest").unwrap(),
        (TreeMode::Symlink, b"v2".to_vec())
    );

    assert!(read_commit_file(&repo, new_c1, "temp.txt").is_none());
    assert_eq!(
        read_commit_file(&repo, new_c1, "run.sh").unwrap().0,
        TreeMode::Executable
    );
    assert_eq!(
        read_commit_file(&repo, new_c1, "latest").unwrap(),
        (TreeMode::Symlink, b"v2".to_vec())
    );
    assert_eq!(
        read_commit_file(&repo, new_c1, "keep.txt").unwrap().1,
        b"c1 file\n"
    );
}

#[test]
fn absorb_preserves_crlf_and_handles_adjacent_multi_hunks() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let base = mk_commit(
        &mut repo,
        &kstore,
        vec![],
        &[("win.txt", TreeMode::File, b"hdr\r\nsep1\r\nsep2\r\nftr")],
        "base\n",
        1,
    );
    let c0 = mk_commit(
        &mut repo,
        &kstore,
        vec![base],
        &[(
            "win.txt",
            TreeMode::File,
            b"hdr\r\nc0_a\r\nc0_b\r\nsep1\r\nc0_c\r\nsep2\r\nftr",
        )],
        "c0\n",
        2,
    );
    let c1 = mk_commit(
        &mut repo,
        &kstore,
        vec![c0],
        &[(
            "win.txt",
            TreeMode::File,
            b"hdr\r\nc0_a\r\nc0_b\r\nsep1\r\nc0_c\r\nsep2\r\nc1_x\r\nftr_c1",
        )],
        "c1\n",
        3,
    );
    // Draft performs a pure insertion inside c0, expands c0's second hunk, and edits c1's
    // lines including the trailing no-EOF-newline line while preserving CRLF everywhere.
    let draft = mk_commit(
        &mut repo,
        &kstore,
        vec![c1],
        &[(
            "win.txt",
            TreeMode::File,
            b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nc1_X\r\nftr_c1_fixed",
        )],
        "draft\n",
        4,
    );

    let outcome = apply_absorb(
        &mut repo,
        &kstore,
        Some(base),
        &[c0, c1],
        draft,
        "dev",
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
        true,
    )
    .unwrap();

    assert_eq!(outcome.plan.absorbed.len(), 3);
    assert!(outcome.plan.unattributed.is_empty());

    let new_c0 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c0)
        .unwrap()
        .1;
    let new_c1 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c1)
        .unwrap()
        .1;

    let c0_bytes = read_commit_file(&repo, new_c0, "win.txt").unwrap().1;
    let c1_bytes = read_commit_file(&repo, new_c1, "win.txt").unwrap().1;
    let tip_bytes = read_commit_file(&repo, outcome.new_tip_oid, "win.txt")
        .unwrap()
        .1;

    assert_eq!(
        c0_bytes,
        b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nftr"
    );
    assert_eq!(
        c1_bytes,
        b"hdr\r\nc0_a\r\nc0_ins\r\nc0_b\r\nsep1\r\nc0_c1\r\nc0_c2\r\nsep2\r\nc1_X\r\nftr_c1_fixed"
    );
    assert_eq!(tip_bytes, c1_bytes);

    // Direct boundary checks: adjacent insertion + replacements on CRLF.
    let adj = apply_line_replacements(
        b"a\r\nb\r\nc\r\nd\r\n",
        &[
            LineReplacement {
                target_start: 2,
                target_end: 3,
                replacement: vec![b"C\r\n".to_vec()],
            },
            LineReplacement {
                target_start: 1,
                target_end: 1,
                replacement: vec![b"ins\r\n".to_vec()],
            },
            LineReplacement {
                target_start: 1,
                target_end: 2,
                replacement: vec![b"B\r\n".to_vec()],
            },
        ],
    );
    assert_eq!(adj, b"a\r\nins\r\nB\r\nC\r\nd\r\n");

    // Appending after a trailing line with no EOF newline preserves CRLF separator.
    let eof_append = apply_line_replacements(
        b"a\r\nb",
        &[LineReplacement {
            target_start: 2,
            target_end: 2,
            replacement: vec![b"c".to_vec()],
        }],
    );
    assert_eq!(eof_append, b"a\r\nb\r\nc");

    // Rebased fallback: rebase inserts lines right at `target_end` boundary without losing them.
    let rebased = apply_line_replacements_rebased(
        b"a\r\nb\r\nc\r\n",
        b"a\r\nins1\r\nins2\r\nb\r\nc\r\n",
        &[LineReplacement {
            target_start: 0,
            target_end: 1,
            replacement: vec![b"A\r\n".to_vec()],
        }],
    );
    assert_eq!(rebased, b"A\r\nins1\r\nins2\r\nb\r\nc\r\n");
}

#[test]
fn absorb_skips_multi_parent_merge_and_conflicted_stack_commits_fail_closed() {
    // Part 1: multi-parent merge commit in stack must never be mutated, yet preserves
    // its secondary parent when restacked atop an earlier absorbed commit.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("base.txt", TreeMode::File, b"base\n")],
            "base\n",
            1,
        );
        let side = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("base.txt", TreeMode::File, b"base\n"),
                ("side.txt", TreeMode::File, b"from_side\n"),
            ],
            "side\n",
            2,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("base.txt", TreeMode::File, b"base\n"),
                ("c0.txt", TreeMode::File, b"c0_orig\n"),
            ],
            "c0\n",
            3,
        );
        let merge_c1 = mk_commit(
            &mut repo,
            &kstore,
            vec![c0, side],
            &[
                ("base.txt", TreeMode::File, b"base\n"),
                ("side.txt", TreeMode::File, b"from_side\n"),
                ("c0.txt", TreeMode::File, b"c0_orig\n"),
                ("merge_only.txt", TreeMode::File, b"merge_orig\n"),
            ],
            "merge c0 + side\n",
            4,
        );
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![merge_c1],
            &[
                ("base.txt", TreeMode::File, b"base\n"),
                ("side.txt", TreeMode::File, b"from_side\n"),
                ("c0.txt", TreeMode::File, b"c0_fixed\n"),
                ("merge_only.txt", TreeMode::File, b"merge_edited\n"),
            ],
            "draft\n",
            5,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, merge_c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 1);
        assert_eq!(outcome.plan.absorbed[0].path, "c0.txt");
        assert_eq!(outcome.plan.absorbed[0].target_commit_oid, c0.to_hex());
        assert_eq!(outcome.plan.unattributed.len(), 1);
        assert_eq!(outcome.plan.unattributed[0].path, "merge_only.txt");
        assert_eq!(
            outcome.plan.unattributed[0].reason,
            "target commit is a multi-parent merge commit"
        );

        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        let new_merge = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == merge_c1)
            .unwrap()
            .1;
        let decoded_merge = Commit::decode(&repo.get_object(&new_merge).unwrap().payload).unwrap();
        assert_eq!(decoded_merge.parents, vec![new_c0, side]);
        assert_eq!(
            read_commit_file(&repo, new_merge, "c0.txt").unwrap().1,
            b"c0_fixed\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_merge, "merge_only.txt")
                .unwrap()
                .1,
            b"merge_orig\n"
        );
        assert_eq!(
            read_commit_file(&repo, outcome.new_tip_oid, "merge_only.txt")
                .unwrap()
                .1,
            b"merge_edited\n"
        );
    }

    // Part 2: stack commit with unresolved algebraic conflict refuses absorption on
    // conflicted paths while preserving its `conflict_ref` when clean paths absorb.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[
                ("conflict.txt", TreeMode::File, b"orig\n"),
                ("clean.txt", TreeMode::File, b"base_clean\n"),
            ],
            "base\n",
            1,
        );
        let ours = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("conflict.txt", TreeMode::File, b"ours_line\n"),
                ("clean.txt", TreeMode::File, b"base_clean\n"),
            ],
            "ours\n",
            2,
        );
        let theirs = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[
                ("conflict.txt", TreeMode::File, b"theirs_line\n"),
                ("clean.txt", TreeMode::File, b"base_clean\ntarget_clean\n"),
            ],
            "theirs\n",
            3,
        );
        let (conflicted_c, conflicted_env, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &theirs,
                &base,
                &ours,
                "dev",
                MutationCause::Rebase,
                SameChangePolicy::Accept,
                &ResolverRegistry::default(),
                true,
            )
            .unwrap();
        assert!(conflicted_env.conflict_ref.is_some());

        let orig_conflict_bytes = read_commit_file(&repo, conflicted_c, "conflict.txt")
            .unwrap()
            .1;
        let edited_conflict_str = String::from_utf8(orig_conflict_bytes.clone())
            .unwrap()
            .replace("theirs_line\n", "theirs_edited\n");
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![conflicted_c],
            &[
                (
                    "conflict.txt",
                    TreeMode::File,
                    edited_conflict_str.as_bytes(),
                ),
                (
                    "clean.txt",
                    TreeMode::File,
                    b"base_clean\ntarget_clean_fixed\n",
                ),
            ],
            "draft\n",
            4,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(ours),
            &[conflicted_c],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 1);
        assert_eq!(outcome.plan.absorbed[0].path, "clean.txt");
        assert_eq!(outcome.plan.unattributed.len(), 1);
        assert_eq!(outcome.plan.unattributed[0].path, "conflict.txt");
        assert_eq!(
            outcome.plan.unattributed[0].reason,
            "target commit has unresolved conflict on this path"
        );

        let (_, new_conflicted_oid, new_conflicted_env) = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == conflicted_c)
            .unwrap();
        let preserved_cid = new_conflicted_env
            .conflict_ref
            .as_deref()
            .expect("conflict_ref must be preserved");
        let preserved_manifest = kstore.get_conflict_manifest(preserved_cid).unwrap();
        assert!(
            preserved_manifest
                .paths
                .iter()
                .any(|p| p.path == "conflict.txt")
        );
        assert_eq!(
            read_commit_file(&repo, *new_conflicted_oid, "clean.txt")
                .unwrap()
                .1,
            b"base_clean\ntarget_clean_fixed\n"
        );
        assert_eq!(
            read_commit_file(&repo, *new_conflicted_oid, "conflict.txt")
                .unwrap()
                .1,
            orig_conflict_bytes
        );
    }
}

#[test]
fn absorb_tracks_lines_through_renamed_file_in_stack() {
    // Part 1: commit k renames `old.txt -> new.txt` with >= 50% line overlap and modifies
    // one line; `@` edits both the line introduced by commit k and an immutable base line.
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("old.txt", TreeMode::File, b"l1\nl2\nl3\nl4\nl5\nl6\n")],
            "base\n",
            1,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[("new.txt", TreeMode::File, b"l1\nl2\nl3\nl4_c0\nl5\nl6\n")],
            "c0 renames old -> new and edits l4\n",
            2,
        );
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[(
                "new.txt",
                TreeMode::File,
                b"l1_base_change\nl2\nl3\nl4_fixed\nl5\nl6\n",
            )],
            "draft\n",
            3,
        );

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();

        assert_eq!(outcome.plan.absorbed.len(), 1);
        assert_eq!(outcome.plan.absorbed[0].path, "new.txt");
        assert_eq!(outcome.plan.absorbed[0].target_commit_oid, c0.to_hex());
        assert_eq!(outcome.plan.unattributed.len(), 1);
        assert_eq!(
            outcome.plan.unattributed[0].reason,
            "touched line originates in immutable trunk/base"
        );

        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        assert!(read_commit_file(&repo, new_c0, "old.txt").is_none());
        assert_eq!(
            read_commit_file(&repo, new_c0, "new.txt").unwrap().1,
            b"l1\nl2\nl3\nl4_fixed\nl5\nl6\n"
        );
        assert_eq!(
            read_commit_file(&repo, outcome.new_tip_oid, "new.txt")
                .unwrap()
                .1,
            b"l1_base_change\nl2\nl3\nl4_fixed\nl5\nl6\n"
        );
    }

    // Part 2: `c0` edits `alpha.txt`, `c1` renames `alpha.txt -> beta.txt` (exact OID match),
    // and `@` fixes `c0`'s line inside `beta.txt` -> attributes cleanly back to `c0` (`alpha.txt`).
    {
        let dir = TempDir::new().unwrap();
        let mut repo = init_repo(dir.path());
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let base = mk_commit(
            &mut repo,
            &kstore,
            vec![],
            &[("alpha.txt", TreeMode::File, b"a1\na2\na3\na4\na5\na6\n")],
            "base\n",
            1,
        );
        let c0 = mk_commit(
            &mut repo,
            &kstore,
            vec![base],
            &[("alpha.txt", TreeMode::File, b"a1\na2\na3\na4_c0\na5\na6\n")],
            "c0 edits alpha\n",
            2,
        );
        let c1 = mk_commit(
            &mut repo,
            &kstore,
            vec![c0],
            &[("beta.txt", TreeMode::File, b"a1\na2\na3\na4_c0\na5\na6\n")],
            "c1 renames alpha -> beta\n",
            3,
        );
        let draft = mk_commit(
            &mut repo,
            &kstore,
            vec![c1],
            &[(
                "beta.txt",
                TreeMode::File,
                b"a1\na2\na3\na4_fixed\na5\na6\n",
            )],
            "draft\n",
            4,
        );

        let draft_tree = Commit::decode(&repo.get_object(&draft).unwrap().payload)
            .unwrap()
            .tree;
        let dry_plan = plan_absorb(&repo, &kstore, Some(base), &[c0, c1], draft_tree).unwrap();
        assert_eq!(dry_plan.absorbed.len(), 1);
        assert_eq!(dry_plan.absorbed[0].path, "beta.txt");
        assert_eq!(dry_plan.absorbed[0].target_commit_oid, c0.to_hex());
        assert!(dry_plan.unattributed.is_empty());

        let outcome = apply_absorb(
            &mut repo,
            &kstore,
            Some(base),
            &[c0, c1],
            draft,
            "dev",
            SameChangePolicy::Accept,
            &ResolverRegistry::default(),
            true,
        )
        .unwrap();
        let new_c0 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c0)
            .unwrap()
            .1;
        let new_c1 = outcome
            .rewritten
            .iter()
            .find(|(old, _, _)| *old == c1)
            .unwrap()
            .1;
        assert_eq!(
            read_commit_file(&repo, new_c0, "alpha.txt").unwrap().1,
            b"a1\na2\na3\na4_fixed\na5\na6\n"
        );
        assert_eq!(
            read_commit_file(&repo, new_c1, "beta.txt").unwrap().1,
            b"a1\na2\na3\na4_fixed\na5\na6\n"
        );
        assert!(read_commit_file(&repo, new_c1, "alpha.txt").is_none());
        assert_eq!(
            read_commit_file(&repo, outcome.new_tip_oid, "beta.txt")
                .unwrap()
                .1,
            b"a1\na2\na3\na4_fixed\na5\na6\n"
        );
    }
}

#[test]
fn absorb_folds_mutable_gitlink_and_flags_immutable_base_gitlink() {
    let dir = TempDir::new().unwrap();
    let mut repo = init_repo(dir.path());
    let kstore = KineticStore::open(repo.common_dir()).unwrap();

    let foreign_oid = |byte: u8| -> Oid {
        let hex = format!("{byte:02x}").repeat(20);
        Oid::from_hex(&hex).unwrap()
    };
    let mk_gitlink_commit =
        |repo: &mut Repository, parents: Vec<Oid>, entries: &[(&str, Oid)], ts: i64| -> Oid {
            let mut flat = BTreeMap::new();
            for &(path, oid) in entries {
                flat.insert(path.to_string(), (TreeMode::Gitlink, oid));
            }
            let tree = write_flat_tree(repo, ObjectFormat::Sha1, &flat).unwrap();
            let (oid, _) = kstore
                .create_kinetic_commit(
                    repo,
                    KineticCommitSpec {
                        tree_oid: tree,
                        parents,
                        author: sig(ts),
                        committer: sig(ts),
                        message: format!("commit-{ts}\n"),
                        change_uid: ChangeUid::generate(),
                        predecessors: vec![],
                        conflict_manifest: None,
                        provenance: None,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: true,
                    },
                )
                .unwrap();
            oid
        };

    let pin_base_fixed = foreign_oid(0x11);
    let pin_mut_v1 = foreign_oid(0x21);
    let pin_mut_v2 = foreign_oid(0x22);
    let pin_base_bumped = foreign_oid(0x12);

    let base = mk_gitlink_commit(
        &mut repo,
        vec![],
        &[("libs/imm", pin_base_fixed), ("apps/mut", pin_mut_v1)],
        1,
    );
    let c0 = mk_gitlink_commit(
        &mut repo,
        vec![base],
        &[("libs/imm", pin_base_fixed), ("apps/mut", pin_mut_v1)],
        2,
    );
    // `c1` bumps `apps/mut` while `libs/imm` stays from `base`.
    let c1 = mk_gitlink_commit(
        &mut repo,
        vec![c0],
        &[
            ("libs/imm", pin_base_fixed),
            ("apps/mut", foreign_oid(0x20)),
        ],
        3,
    );
    // Working draft bumps both `apps/mut` (owned by `c1`) and `libs/imm` (immutable base).
    let draft = mk_gitlink_commit(
        &mut repo,
        vec![c1],
        &[("libs/imm", pin_base_bumped), ("apps/mut", pin_mut_v2)],
        4,
    );

    let outcome = apply_absorb(
        &mut repo,
        &kstore,
        Some(base),
        &[c0, c1],
        draft,
        "dev",
        SameChangePolicy::Accept,
        &ResolverRegistry::default(),
        true,
    )
    .unwrap();

    assert_eq!(outcome.plan.absorbed.len(), 1);
    assert_eq!(outcome.plan.absorbed[0].path, "apps/mut");
    assert_eq!(outcome.plan.absorbed[0].target_commit_oid, c1.to_hex());

    assert_eq!(outcome.plan.unattributed.len(), 1);
    assert_eq!(outcome.plan.unattributed[0].path, "libs/imm");

    let new_c1 = outcome
        .rewritten
        .iter()
        .find(|(old, _, _)| *old == c1)
        .unwrap()
        .1;
    let c1_tree = Commit::decode(&repo.get_object(&new_c1).unwrap().payload)
        .unwrap()
        .tree;
    let c1_flat = flatten_tree_with_mode(&repo, OidKind::Sha1, c1_tree).unwrap();
    assert_eq!(
        c1_flat.get("apps/mut"),
        Some(&(TreeMode::Gitlink, pin_mut_v2))
    );
}
