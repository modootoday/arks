use super::lines::{LineBuf, alnum_score};
use super::output::date_width;
use super::*;
use arks_object::{Commit, RawObject, Signature};

#[test]
fn date_widths() {
    assert_eq!(date_width("iso"), 25);
    assert_eq!(date_width("relative"), 22);
    assert_eq!(date_width("format:%Y"), 4);
    assert_eq!(date_width("local"), 30);
}

#[test]
fn merge_runs() {
    let e = |lno, s_lno, num, origin| Entry {
        lno,
        s_lno,
        num,
        origin,
        ignored: false,
    };
    let m = merge_adjacent(vec![e(2, 2, 1, 0), e(0, 0, 2, 0), e(3, 9, 1, 0)]);
    assert_eq!(m.len(), 2);
    assert_eq!(m[0].num, 3);
}

#[test]
fn scores() {
    assert_eq!(alnum_score(&[b"alpha\n", b"beta\n"]), 10);
    let lb = LineBuf::from_bytes(b"alpha\nbeta\ngamma".to_vec());
    assert_eq!(lb.len(), 3);
    assert_eq!(lb.line(0), b"alpha\n");
    assert_eq!(lb.line(1), b"beta\n");
    assert_eq!(lb.line(2), b"gamma");
    assert_eq!(lb.alnum_score_range(0, 2), 10);
}

fn init_test_repo() -> (tempfile::TempDir, Repository) {
    let tmp = tempfile::TempDir::new().unwrap();
    let git_dir = tmp.path().join(".git");
    std::fs::create_dir_all(git_dir.join("objects")).unwrap();
    std::fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
    std::fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git_dir.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
    )
    .unwrap();
    let repo = Repository::open(&git_dir).unwrap();
    (tmp, repo)
}

fn build_tree(repo: &mut Repository, files: &BTreeMap<String, Vec<u8>>) -> Oid {
    use arks_object::{ObjectKind, Tree, TreeEntry, TreeMode};
    use arks_store::{ObjectFormat, ObjectStore};

    #[derive(Default)]
    struct Dir {
        files: BTreeMap<String, Oid>,
        dirs: BTreeMap<String, Dir>,
    }

    fn insert(dir: &mut Dir, comps: &[&str], oid: Oid) {
        if comps.len() == 1 {
            dir.files.insert(comps[0].to_string(), oid);
        } else {
            let child = dir.dirs.entry(comps[0].to_string()).or_default();
            insert(child, &comps[1..], oid);
        }
    }

    fn flush(repo: &mut Repository, dir: &Dir) -> Oid {
        let mut entries = Vec::new();
        for (name, &oid) in &dir.files {
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.clone(),
                oid,
            });
        }
        for (name, sub) in &dir.dirs {
            let oid = flush(repo, sub);
            entries.push(TreeEntry {
                mode: TreeMode::Tree,
                name: name.clone(),
                oid,
            });
        }
        let bytes = Tree::new(entries).unwrap().encode().unwrap();
        repo.store_mut()
            .put(ObjectFormat::Sha1, &RawObject::new(ObjectKind::Tree, bytes))
            .unwrap()
    }

    let mut root = Dir::default();
    for (path, data) in files {
        let blob = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, data.clone()),
            )
            .unwrap();
        let comps: Vec<&str> = path.split('/').collect();
        insert(&mut root, &comps, blob);
    }
    flush(repo, &root)
}

fn make_commit(
    repo: &mut Repository,
    files: &BTreeMap<String, Vec<u8>>,
    parents: Vec<Oid>,
    author: &str,
    ts: i64,
    msg: &str,
) -> Oid {
    use arks_object::ObjectKind;
    use arks_store::{ObjectFormat, ObjectStore};

    let tree = build_tree(repo, files);
    let sig = Signature {
        name: author.into(),
        email: format!("{author}@example.com"),
        timestamp: ts,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    repo.store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap()
}

fn run_blame_str(repo: &Repository, work: &Path, args: &[&str]) -> String {
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut buf = Vec::new();
    run_in_repo(repo, work, &args, false, &mut buf).unwrap();
    String::from_utf8(buf).unwrap()
}

fn porcelain_line_commits(porcelain: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur_oid = String::new();
    for line in porcelain.lines() {
        if let Some(rest) = line.strip_prefix('\t') {
            out.push((cur_oid.clone(), rest.to_string()));
        } else {
            let first = line.split_whitespace().next().unwrap_or("");
            if first.len() == 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
                cur_oid = first.to_string();
            }
        }
    }
    out
}

#[test]
fn linear_passthrough_and_clean_vs_dirty_worktree_blame() {
    let (tmp, mut repo) = init_test_repo();
    let work = tmp.path();
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert(
        "pkg_01/src/lib.rs".into(),
        b"line1\nline2\nline3\nline4\n".to_vec(),
    );
    files.insert("pkg_02/other.txt".into(), b"init\n".to_vec());

    let mut commits = Vec::new();
    let c0 = make_commit(&mut repo, &files, vec![], "Alice", 1_700_000_000, "c0");
    commits.push(c0);

    for i in 1..=20 {
        if i == 5 {
            files.insert(
                "pkg_01/src/lib.rs".into(),
                b"line1\nline2_c5\nline3\nline4\n".to_vec(),
            );
        } else if i == 14 {
            files.insert(
                "pkg_01/src/lib.rs".into(),
                b"line1\nline2_c5\nline3\nline4_c14\n".to_vec(),
            );
        } else if i % 2 == 0 {
            files.insert("pkg_02/other.txt".into(), format!("v{i}\n").into_bytes());
        } else {
            files.insert(
                "pkg_01/src/sibling.rs".into(),
                format!("sib{i}\n").into_bytes(),
            );
        }
        let prev = *commits.last().unwrap();
        let c = make_commit(
            &mut repo,
            &files,
            vec![prev],
            &format!("Dev{i}"),
            1_700_000_000 + i * 60,
            &format!("commit {i}"),
        );
        commits.push(c);
    }
    let head = *commits.last().unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &head, None)
        .unwrap();

    // Materialize clean working tree matching HEAD.
    let target_abs = work.join("pkg_01/src/lib.rs");
    std::fs::create_dir_all(target_abs.parent().unwrap()).unwrap();
    std::fs::write(&target_abs, &files["pkg_01/src/lib.rs"]).unwrap();
    let target_arg = target_abs.to_string_lossy().into_owned();

    // 1. Clean working tree short-circuit matches explicit `HEAD` byte-for-byte.
    let out_clean = run_blame_str(&repo, work, &[&target_arg]);
    let out_head = run_blame_str(&repo, work, &["HEAD", &target_arg]);
    assert_eq!(out_clean, out_head);
    assert!(!out_clean.contains("Not Committed Yet"));
    assert!(!out_clean.contains("00000000"));

    // 2. Verify exact per-line commit attribution through 20 linear commits.
    let porc = run_blame_str(&repo, work, &["--porcelain", &target_arg]);
    let blamed = porcelain_line_commits(&porc);
    assert_eq!(
        blamed,
        vec![
            (commits[0].to_hex(), "line1".into()),
            (commits[5].to_hex(), "line2_c5".into()),
            (commits[0].to_hex(), "line3".into()),
            (commits[14].to_hex(), "line4_c14".into()),
        ]
    );

    // 3. Root boundary marker (`^`) vs `--root` and `--score-debug` both work cleanly.
    let root_default = run_blame_str(&repo, work, &["--", &target_arg]);
    assert!(root_default.lines().next().unwrap().starts_with('^'));
    let root_flag = run_blame_str(&repo, work, &["--root", "--", &target_arg]);
    assert!(!root_flag.lines().next().unwrap().starts_with('^'));
    let score_dbg = run_blame_str(&repo, work, &["--score-debug", "--", &target_arg]);
    assert_eq!(score_dbg.lines().count(), 4);

    // 4. Dirty working tree blames modified line on 00000000 / Not Committed Yet while
    // untouched lines keep their exact historical commits.
    std::fs::write(&target_abs, b"line1\nline2_c5\nline3_dirty\nline4_c14\n").unwrap();
    let dirty_porc = run_blame_str(&repo, work, &["--porcelain", &target_arg]);
    let dirty_blamed = porcelain_line_commits(&dirty_porc);
    assert_eq!(
        dirty_blamed,
        vec![
            (commits[0].to_hex(), "line1".into()),
            (commits[5].to_hex(), "line2_c5".into()),
            ("0".repeat(40), "line3_dirty".into()),
            (commits[14].to_hex(), "line4_c14".into()),
        ]
    );
    let dirty_default = run_blame_str(&repo, work, &[&target_arg]);
    assert!(dirty_default.contains("Not Committed Yet"));
}

#[test]
fn merge_and_rename_blame_with_linear_passthrough() {
    let (tmp, mut repo) = init_test_repo();
    let work = tmp.path();

    // Base commit
    let mut base = BTreeMap::new();
    base.insert(
        "src/old.txt".into(),
        b"alpha\nbeta\ngamma\ndelta\n".to_vec(),
    );
    let c_base = make_commit(&mut repo, &base, vec![], "Base", 1_700_000_000, "base");

    // Branch A edits line 2, then has 3 unrelated linear pass-through commits.
    let mut br_a = base.clone();
    br_a.insert(
        "src/old.txt".into(),
        b"alpha\nbeta_A\ngamma\ndelta\n".to_vec(),
    );
    let c_a1 = make_commit(&mut repo, &br_a, vec![c_base], "Alice", 1_700_001_000, "a1");
    let mut cur_a = c_a1;
    for i in 1..=3 {
        br_a.insert("other/a.txt".into(), format!("a{i}\n").into_bytes());
        cur_a = make_commit(
            &mut repo,
            &br_a,
            vec![cur_a],
            "Alice",
            1_700_001_000 + i * 100,
            &format!("a_noop_{i}"),
        );
    }

    // Branch B edits line 4, then has 3 unrelated linear pass-through commits.
    let mut br_b = base.clone();
    br_b.insert(
        "src/old.txt".into(),
        b"alpha\nbeta\ngamma\ndelta_B\n".to_vec(),
    );
    let c_b1 = make_commit(&mut repo, &br_b, vec![c_base], "Bob", 1_700_001_050, "b1");
    let mut cur_b = c_b1;
    for i in 1..=3 {
        br_b.insert("other/b.txt".into(), format!("b{i}\n").into_bytes());
        cur_b = make_commit(
            &mut repo,
            &br_b,
            vec![cur_b],
            "Bob",
            1_700_001_050 + i * 100,
            &format!("b_noop_{i}"),
        );
    }

    // Merge A and B combining both edits.
    let mut merged = br_a.clone();
    merged.insert("other/b.txt".into(), br_b["other/b.txt"].clone());
    merged.insert(
        "src/old.txt".into(),
        b"alpha\nbeta_A\ngamma\ndelta_B\n".to_vec(),
    );
    let c_merge = make_commit(
        &mut repo,
        &merged,
        vec![cur_a, cur_b],
        "Merger",
        1_700_005_000,
        "merge",
    );

    // Whole-file rename `src/old.txt` -> `src/new.txt` with an edit on line 3.
    let mut renamed = merged.clone();
    renamed.remove("src/old.txt");
    renamed.insert(
        "src/new.txt".into(),
        b"alpha\nbeta_A\ngamma_R\ndelta_B\n".to_vec(),
    );
    let c_ren = make_commit(
        &mut repo,
        &renamed,
        vec![c_merge],
        "Renamer",
        1_700_006_000,
        "rename",
    );

    // Add 4 untouched commits after the rename.
    let mut tip = c_ren;
    for i in 1..=4 {
        renamed.insert("other/post.txt".into(), format!("p{i}\n").into_bytes());
        tip = make_commit(
            &mut repo,
            &renamed,
            vec![tip],
            "Post",
            1_700_006_000 + i * 100,
            &format!("post_{i}"),
        );
    }
    repo.refs_mut()
        .update("refs/heads/main", &tip, None)
        .unwrap();

    let new_abs = work.join("src/new.txt");
    std::fs::create_dir_all(new_abs.parent().unwrap()).unwrap();
    std::fs::write(&new_abs, &renamed["src/new.txt"]).unwrap();
    let new_arg = new_abs.to_string_lossy().into_owned();

    let porc = run_blame_str(&repo, work, &["--porcelain", &new_arg]);
    let blamed = porcelain_line_commits(&porc);
    assert_eq!(
        blamed,
        vec![
            (c_base.to_hex(), "alpha".into()),
            (c_a1.to_hex(), "beta_A".into()),
            (c_ren.to_hex(), "gamma_R".into()),
            (c_b1.to_hex(), "delta_B".into()),
        ]
    );
}
