//! `archive` below the top of the work tree packs the files of the current directory (#1925).
//!
//! Primary: <https://git-scm.com/docs/git-archive> (`<path>`). The names, messages and statuses
//! are those of git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn arks(dir: &Path, args: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    command
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap()
}

/// `r` with the files `a/g`, `d/e/i.txt`, `d/g`, `d/h.txt` and `f`, the directory `u` with a
/// file that is in no commit, and `b.git`, a bare clone.
fn repositories() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("r");
    for path in ["a/g", "d/e/i.txt", "d/g", "d/h.txt", "f", "u/x"] {
        fs::create_dir_all(r.join(path).parent().unwrap()).unwrap();
        fs::write(r.join(path), "1\n").unwrap();
    }
    for args in ["init -q -b main", "add a d f", "commit -qm one"] {
        let out = arks(&r, args);
        assert!(out.status.success(), "{args}: {out:?}");
    }
    let out = arks(dir.path(), "clone -q --bare r b.git");
    assert!(out.status.success(), "{out:?}");
    dir
}

/// The names in a tar archive, one after the other.
fn names(tar: &[u8]) -> String {
    let mut found = Vec::new();
    let mut at = 0;
    while at < tar.len() && tar[at] != 0 {
        let text = |from: usize, length: usize| {
            let field = &tar[at + from..at + from + length];
            let end = field.iter().position(|b| *b == 0).unwrap_or(length);
            String::from_utf8(field[..end].to_vec()).unwrap()
        };
        let size = usize::from_str_radix(text(124, 12).trim(), 8).unwrap();
        if !matches!(tar[at + 156], b'g' | b'x') {
            found.push(text(0, 100));
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    found.join(" ")
}

#[test]
fn the_archive_starts_at_the_current_directory() {
    let dir = repositories();
    let all = "a/ a/g d/ d/e/ d/e/i.txt d/g d/h.txt f";
    for (place, args, expected) in [
        ("r", "HEAD", all),
        ("r/d", "HEAD", "e/ e/i.txt g h.txt"),
        ("r/d/e", "HEAD", "i.txt"),
        ("r/d", "--prefix=p/ HEAD", "p/ p/e/ p/e/i.txt p/g p/h.txt"),
        ("r/d", "HEAD g", "g"),
        ("r/d", "HEAD .", "e/ e/i.txt g h.txt"),
        ("r/d", "HEAD e/i.txt g", "e/ e/i.txt g"),
        ("r/d", "HEAD *.txt", "e/ e/i.txt h.txt"),
        ("r/d", "HEAD :!g", "e/ e/i.txt h.txt"),
        ("r", "HEAD *.txt", "d/ d/e/ d/e/i.txt d/h.txt"),
        ("r", "HEAD d/g", "d/ d/g"),
        // The directory is looked for in the tree that is named.
        ("r", "HEAD:d", "e/ e/i.txt g h.txt"),
        ("r/d", "HEAD:d", ""),
        ("r/u", "HEAD", ""),
        // Without a work tree, and in another repository, everything counts from the top.
        ("r/.git", "HEAD", all),
        ("b.git", "HEAD d/g", "d/ d/g"),
        ("r/d", "--remote=BARE HEAD d/g", "d/ d/g"),
        // The same patterns are read there (#1774).
        (
            "r/d",
            "--remote=BARE HEAD *.txt",
            "d/ d/e/ d/e/i.txt d/h.txt",
        ),
        ("r/d", "--remote=BARE HEAD :!d", "a/ a/g f"),
    ] {
        let bare = dir.path().join("b.git");
        let args = args.replace("BARE", &bare.to_string_lossy());
        let out = arks(&dir.path().join(place), &format!("archive {args}"));
        assert_eq!(names(&out.stdout), expected, "{place}: {args}: {out:?}");
        assert_eq!(out.status.code(), Some(0), "{place}: {args}");
    }
}

#[test]
fn a_path_outside_or_without_a_file_is_refused() {
    let dir = repositories();
    let outside = "matches files outside the current directory";
    let nothing = "did not match any files";
    for (place, path, words) in [
        ("r/d", "..", outside),
        ("r/d", "../f", outside),
        ("r/d", ":/f", outside),
        ("r/d", "d/g", nothing),
        ("r/d", "nope", nothing),
        ("r/u", ".", nothing),
        ("r", "g", nothing),
    ] {
        let out = arks(&dir.path().join(place), &format!("archive HEAD {path}"));
        let errors = String::from_utf8_lossy(&out.stderr);
        let expected = format!("fatal: pathspec '{path}' {words}\n");
        assert_eq!(errors, expected, "{place}");
        assert_eq!(out.status.code(), Some(128), "{place}: {path}");
        assert!(out.stdout.is_empty(), "{place}: {path}");
    }
}
