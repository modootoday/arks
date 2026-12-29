//! End-to-end CLI tests for two gitattributes that the classic verbs
//! ignored (#1016): `merge=<driver>` (built-in `union` / `binary` and custom
//! `merge.<name>.driver` commands) and `export-ignore` in `archive`.
//!
//! Git behaviour: gitattributes(5)
//! <https://git-scm.com/docs/gitattributes#_performing_a_three_way_merge>
//! and git-archive(1) <https://git-scm.com/docs/git-archive> ("ATTRIBUTES").

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Attr Tester")
        .env("GIT_AUTHOR_EMAIL", "attr@example.com")
        .env("GIT_COMMITTER_NAME", "Attr Tester")
        .env("GIT_COMMITTER_EMAIL", "attr@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn numbered(line3: &str) -> String {
    (1..=6)
        .map(|n| {
            if n == 3 {
                format!("{line3}\n")
            } else {
                format!("{n}\n")
            }
        })
        .collect()
}

/// `main` and `side` both rewrite line 3 of `a` (to `M` and `S`), with
/// `attributes` committed as `.gitattributes` before they diverge.
fn diverged(attributes: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join("a"), numbered("3")).unwrap();
    fs::write(root.join(".gitattributes"), attributes).unwrap();
    out(&root, &["add", "a", ".gitattributes"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["switch", "-q", "-c", "side"]);
    fs::write(root.join("a"), numbered("S")).unwrap();
    out(&root, &["commit", "-qam", "side"]);
    out(&root, &["switch", "-q", "main"]);
    fs::write(root.join("a"), numbered("M")).unwrap();
    out(&root, &["commit", "-qam", "main"]);
    (dir, root)
}

fn a(root: &Path) -> String {
    fs::read_to_string(root.join("a")).unwrap()
}

/// No temporary file of a merge driver is left in the work tree.
fn assert_no_leftovers(root: &Path) {
    let left: Vec<String> = fs::read_dir(root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".merge_file"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn custom_driver_decides_the_merge() {
    // `true` keeps our version and reports a clean merge.
    let (_dir, root) = diverged("a merge=ours\n");
    out(&root, &["config", "merge.ours.driver", "true"]);
    out(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(a(&root), numbered("M"));
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "mm");
    assert_no_leftovers(&root);

    // The driver's result is whatever it leaves in %A.
    let (_dir, root) = diverged("a merge=theirs\n");
    out(&root, &["config", "merge.theirs.driver", "cp %B %A"]);
    out(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(a(&root), numbered("S"));
    assert_eq!(out(&root, &["status", "--porcelain"]), "");
    assert_no_leftovers(&root);
}

#[test]
fn failing_driver_leaves_a_conflict_with_its_output() {
    let (_dir, root) = diverged("a merge=fail\n");
    out(
        &root,
        &[
            "config",
            "merge.fail.driver",
            "echo driver %P %L > %A; exit 1",
        ],
    );
    let merge = arks(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(merge.status.code(), Some(1));
    assert_eq!(a(&root), "driver a 7\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "UU a\n");
    assert_eq!(out(&root, &["log", "-1", "--format=%s"]).trim(), "main");
    assert_no_leftovers(&root);
}

#[test]
fn builtin_union_and_binary_drivers() {
    let (_dir, root) = diverged("a merge=union\n");
    out(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(a(&root), "1\n2\nM\nS\n4\n5\n6\n");
    assert_eq!(out(&root, &["status", "--porcelain"]), "");

    // `-merge` (and `merge=binary`): our version stays, the path conflicts.
    for attributes in ["a -merge\n", "a merge=binary\n"] {
        let (_dir, root) = diverged(attributes);
        let merge = arks(&root, &["merge", "-q", "side", "-m", "mm"]);
        assert_eq!(merge.status.code(), Some(1), "{attributes}");
        assert_eq!(a(&root), numbered("M"), "{attributes}");
        assert_eq!(
            out(&root, &["status", "--porcelain"]),
            "UU a\n",
            "{attributes}"
        );
    }

    // A driver name without `merge.<name>.driver` falls back to the text merge.
    let (_dir, root) = diverged("a merge=nodriver\n");
    let merge = arks(&root, &["merge", "-q", "side", "-m", "mm"]);
    assert_eq!(merge.status.code(), Some(1));
    assert!(a(&root).contains("<<<<<<< HEAD\nM\n=======\nS\n>>>>>>> side\n"));
}

/// Member names of a tar stream: the first field of each 512-byte header.
fn member_names(tar: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut at = 0;
    while at + 512 <= tar.len() {
        let header = &tar[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let name = header[..100].iter().take_while(|b| **b != 0);
        let size = String::from_utf8_lossy(&header[124..135]).into_owned();
        let size = usize::from_str_radix(size.trim_matches(['\0', ' ']), 8).unwrap_or(0);
        if header[156] != b'g' {
            names.push(name.map(|b| *b as char).collect());
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    names
}

#[test]
fn archive_leaves_out_export_ignore_paths() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    fs::create_dir_all(root.join("sub/keep")).unwrap();
    fs::create_dir_all(root.join("sub/skip")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "1\n").unwrap();
    fs::write(root.join("d/t.txt"), "2\n").unwrap();
    fs::write(root.join("sub/keep/k.txt"), "3\n").unwrap();
    fs::write(root.join("sub/skip/s.txt"), "4\n").unwrap();
    fs::write(root.join("sub/notes.md"), "5\n").unwrap();
    fs::write(root.join("top.md"), "6\n").unwrap();
    fs::write(
        root.join(".gitattributes"),
        "d export-ignore\n.gitattributes export-ignore\n",
    )
    .unwrap();
    fs::write(
        root.join("sub/.gitattributes"),
        "skip export-ignore\n*.md export-ignore\n",
    )
    .unwrap();
    out(
        &root,
        &[
            "add",
            "a",
            "d/t.txt",
            "sub/keep/k.txt",
            "sub/skip/s.txt",
            "sub/notes.md",
            "top.md",
            ".gitattributes",
            "sub/.gitattributes",
        ],
    );
    out(&root, &["commit", "-qm", "init"]);

    let names = |root: &Path, args: &[&str]| -> Vec<String> {
        let o = arks(root, args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        member_names(&o.stdout)
    };

    // The subdirectory's rule applies below it only: `top.md` stays.
    assert_eq!(
        names(&root, &["archive", "--format=tar", "HEAD"]),
        ["a", "sub/", "sub/keep/", "sub/keep/k.txt", "top.md"]
    );
    // `$GIT_DIR/info/attributes` is read too.
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/attributes"), "sub export-ignore\n").unwrap();
    assert_eq!(
        names(&root, &["archive", "--format=tar", "HEAD"]),
        ["a", "top.md"]
    );
}

/// The attributes of a directory (`d/`) and a path named that is left out.
#[test]
fn archive_follows_export_ignore_of_directories_and_named_paths() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d/s")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    for name in ["a", "b", "d/s/c", "d/t"] {
        fs::write(root.join(name), "1\n").unwrap();
    }
    let attributes = root.join(".gitattributes");
    fs::write(
        &attributes,
        "a export-ignore\ns/ export-ignore\nb/ export-ignore\n",
    )
    .unwrap();
    out(&root, &["add", "."]);
    out(&root, &["commit", "-qm", "init"]);
    fs::write(&attributes, "d/t export-ignore\n").unwrap();
    let rows: [(&[&str], &[&str]); 8] = [
        (&["HEAD"], &[".gitattributes", "b", "d/", "d/t"]),
        (&["HEAD", "a"], &[]),
        (&["HEAD", "a", "./d"], &["d/", "d/t"]),
        (&["HEAD", "d/s/c"], &[]),
        (&["HEAD", "."], &[".gitattributes", "b", "d/", "d/t"]),
        (&["HEAD", "d/*"], &["d/", "d/t"]),
        (&["HEAD", "*c"], &[]),
        (&["HEAD", ":!b"], &[".gitattributes", "d/", "d/t"]),
    ];
    for (args, expected) in rows {
        let o = arks(&root, &[&["archive"], args].concat());
        assert!(o.status.success(), "{args:?}: {o:?}");
        assert_eq!(member_names(&o.stdout), expected, "{args:?}");
    }
    for name in ["nope", "b/"] {
        let o = arks(&root, &["archive", "HEAD", "a", name]);
        assert_eq!(o.status.code(), Some(128), "{name}");
        let text = format!("fatal: pathspec '{name}' did not match any files\n");
        assert_eq!(String::from_utf8_lossy(&o.stderr), text);
    }
}

/// The archive of a directory that is left out itself, or lies in such a one, is empty.
#[test]
fn archive_in_a_directory_with_export_ignore_is_empty() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d/s")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    for name in ["d/s/c", "d/t"] {
        fs::write(root.join(name), "1\n").unwrap();
    }
    let rows: [(&str, &[&str], &[&str]); 5] = [
        ("d export-ignore\n", &[], &[]),
        ("d/ export-ignore\nd/s -export-ignore\n", &[], &[]),
        ("s export-ignore\n", &["t"], &[]),
        ("d export-ignore=x\n", &["s/", "s/c", "t"], &["c"]),
        ("t export-ignore\n", &["s/", "s/c"], &["c"]),
    ];
    for (attributes, in_d, in_s) in rows {
        fs::write(root.join(".gitattributes"), attributes).unwrap();
        out(&root, &["add", "."]);
        out(&root, &["commit", "-qm", "attributes"]);
        for (start, expected) in [("d", in_d), ("d/s", in_s)] {
            for args in [&["archive", "HEAD"][..], &["archive", "HEAD", "."]] {
                let o = arks(&root.join(start), args);
                assert!(o.status.success(), "{attributes} {start}: {o:?}");
                let names = member_names(&o.stdout);
                assert_eq!(names, expected, "{attributes} {start} {args:?}");
            }
        }
    }
}
