//! `status --porcelain` and `status -s` show unmerged paths, so that a script
//! does not take a stopped merge for a clean work tree.
//!
//! Git behaviour: git-status(1), "Short Format"
//! <https://git-scm.com/docs/git-status#_short_format>.

use arks_index::{Index, IndexEntry, sort_entries};
use arks_oid::{Oid, OidKind};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arks");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let o = child.wait_with_output().unwrap();
    assert_eq!(
        o.status.code(),
        Some(0),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}

/// Every unmerged state: the code, and the index stages that a merge leaves.
const STATES: [(&str, &[u16]); 7] = [
    ("AA", &[2, 3]),
    ("AU", &[2]),
    ("DD", &[1]),
    ("DU", &[1, 3]),
    ("UA", &[3]),
    ("UD", &[1, 2]),
    ("UU", &[1, 2, 3]),
];

/// A path `d/<code>` in each state, beside an edited, a staged new and an
/// untracked file.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    arks(&root, &["init", "-q", "-b", "main"], "");
    arks(&root, &["config", "core.autocrlf", "false"], "");
    fs::write(root.join("edited"), "1\n").unwrap();
    arks(&root, &["add", "edited"], "");
    arks(&root, &["commit", "-qm", "one"], "");
    let blob = arks(&root, &["hash-object", "-w", "--stdin"], "text\n");
    let oid = Oid::from_hex(blob.trim()).unwrap();
    let path = root.join(".git/index");
    let mut index = Index::read_path(&path, OidKind::Sha1).unwrap();
    for (code, stages) in STATES {
        let name = format!("d/{code}");
        for stage in stages {
            index.entries.push(IndexEntry {
                ctime_sec: 0,
                ctime_nsec: 0,
                mtime_sec: 0,
                mtime_nsec: 0,
                dev: 0,
                ino: 0,
                mode: 0o100644,
                uid: 0,
                gid: 0,
                size: 0,
                oid,
                flags: (stage << 12) | name.len() as u16,
                flags_extended: None,
                path: name.clone(),
            });
        }
        if code != "DD" {
            fs::write(root.join(&name), "text\n").unwrap();
        }
    }
    sort_entries(&mut index.entries);
    index.write_path(&path, OidKind::Sha1).unwrap();
    fs::write(root.join("edited"), "2\n").unwrap();
    fs::write(root.join("new"), "1\n").unwrap();
    arks(&root, &["add", "new"], "");
    fs::write(root.join("untracked"), "1\n").unwrap();
    (dir, root)
}

#[test]
fn short_formats_show_every_unmerged_state() {
    let (_dir, root) = repo();
    let unmerged = |prefix: &str| -> String {
        STATES
            .iter()
            .map(|(code, _)| format!("{code} {prefix}{code}\n"))
            .collect()
    };
    let all = format!("{} M edited\nA  new\n?? untracked\n", unmerged("d/"));
    assert_eq!(arks(&root, &["status", "--porcelain"], ""), all);
    assert_eq!(arks(&root, &["status", "-s"], ""), all);
    assert_eq!(
        arks(&root, &["status", "--porcelain", "-z"], ""),
        all.replace('\n', "\0")
    );

    // `-s` names paths from the current directory, `--porcelain` from the top.
    let below = root.join("d");
    let only = |args: &[&str]| arks(&below, args, "");
    assert_eq!(only(&["status", "-s", "."]), unmerged(""));
    assert_eq!(only(&["status", "--porcelain", "."]), unmerged("d/"));
}

#[test]
fn a_path_limits_the_unmerged_paths_too() {
    let (_dir, root) = repo();
    let of = |args: &[&str]| arks(&root, args, "");
    assert_eq!(
        of(&["status", "--porcelain", "--", "d/UU", "edited"]),
        "UU d/UU\n M edited\n"
    );
    assert_eq!(of(&["status", "--porcelain", "--", "new"]), "A  new\n");
}

#[test]
fn a_stopped_merge_is_not_a_clean_work_tree() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let run = |args: &[&str]| arks(root, args, "");
    run(&["init", "-q", "-b", "main"]);
    let commit = |text: &str| {
        fs::write(root.join("f"), text).unwrap();
        run(&["add", "f"]);
        run(&["commit", "-qm", "f"]);
    };
    commit("1\n");
    run(&["checkout", "-q", "-b", "side"]);
    commit("side\n");
    run(&["checkout", "-q", "main"]);
    commit("main\n");
    let merge = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(["merge", "side"])
        .current_dir(root)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .unwrap();
    assert_eq!(merge.status.code(), Some(1));
    assert_eq!(run(&["status", "--porcelain"]), "UU f\n");
    assert_eq!(run(&["status", "-s"]), "UU f\n");
}
