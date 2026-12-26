//! Both sides add lines at the same place, and one side's lines repeat what stands before
//! them: a conflict in every command that merges files.
//!
//! git-merge(1), "How conflicts are presented": "when both sides made changes to the same
//! area ... Git cannot randomly pick one side over the other, and asks you to resolve it".
//! <https://git-scm.com/docs/git-merge#_how_conflicts_are_presented>
//!
//! The expectations are taken from stock git 2.43.0 (host, advisory); each case runs with
//! stock git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn commit(dir: &Path, text: &str, message: &str) {
    fs::write(dir.join("f"), text).unwrap();
    arks(dir, &["add", "f"]);
    arks(dir, &["commit", "-q", "-m", message]);
}

/// Base, ours and theirs.
type Versions = [&'static str; 3];

const SHORTEST: Versions = ["a\n}\n", "X\na\n}\n}\n", "a\n}\na\n"];
const FUNCTIONS: Versions = [
    "fn a() {\n  one\n}\n",
    "use x\nfn a() {\n  one\n}\nfn b() {\n  one\n}\n",
    "fn a() {\n  one\n}\nfn c() {\n  one\n}\n",
];

fn repository([base, ours, theirs]: Versions) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    commit(r, base, "base");
    arks(r, &["checkout", "-q", "-b", "side"]);
    commit(r, theirs, "theirs");
    let patch = arks(r, &["format-patch", "-1", "--stdout"]);
    fs::write(r.join(".git/p.patch"), patch).unwrap();
    arks(r, &["checkout", "-q", "main"]);
    fs::write(r.join("f"), theirs).unwrap();
    arks(r, &["stash", "-q"]);
    commit(r, ours, "ours");
    tmp
}

#[test]
fn every_merging_command_reports_the_conflict() {
    for versions in [SHORTEST, FUNCTIONS] {
        for args in [
            &["merge", "side"][..],
            &["cherry-pick", "side"],
            &["rebase", "side"],
            &["stash", "pop"],
            &["am", "-3", ".git/p.patch"],
            &["apply", "--3way", ".git/p.patch"],
        ] {
            for tool in tools() {
                let tmp = repository(versions);
                let r = tmp.path();
                let out = command(tool, r).args(args).output().unwrap();
                let file = fs::read_to_string(r.join("f")).unwrap();
                assert!(!out.status.success(), "{tool} {args:?}: {file}");
                let markers = file
                    .lines()
                    .filter(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "));
                assert_eq!(markers.count(), 2, "{tool} {args:?}: {file}");
                let unmerged = arks(r, &["ls-files", "-u"]);
                assert_eq!(unmerged.lines().count(), 3, "{tool} {args:?}: {unmerged}");
            }
        }
        for tool in tools() {
            let tmp = repository(versions);
            let out = command(tool, tmp.path())
                .args(["merge-tree", "--write-tree", "main", "side"])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{tool} merge-tree");
        }
    }
}
