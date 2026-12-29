//! `read-tree -u` where a sparse checkout leaves files out: compared with stock git, which is only
//! a test oracle. <https://git-scm.com/docs/git-read-tree> ("SPARSE CHECKOUT")
#![cfg(unix)]

use std::process::Command;

/// `topic` adds `out/new` and changes `out/f`, `dirs` has a directory at `out/f`.
const SETUP: &str = "set -e; git init -q -b main .
mkdir in out; echo '*.ign' > .gitignore; echo one > in/a; echo one > out/f; echo one > other
git add .; git commit -qm base; git switch -q -c topic; echo two > out/f; echo new > out/new
echo two > other; git add .; git commit -qm topic; git switch -q -c dirs main; git rm -q out/f
mkdir -p out/f; echo x > out/f/x; echo y > out/f/y; git add .; git commit -qm dirs
git switch -q main";

/// The index, and every file with its text.
const STATE: &str = "echo \"= $?\"; git ls-files -s -t; git diff --cached --name-status
find . -path ./.git -prune -o -type f -print | LC_ALL=C sort |
while read -r f; do echo \"$f: $(cat \"$f\")\"; done";

const FORMS: [&str; 4] = [
    "-m -u HEAD topic",
    "--reset -u HEAD topic",
    "--reset -u topic",
    "--reset -u HEAD",
];

fn run(program: &str, script: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("{SETUP}\n{script}\n{STATE}")])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", tmp.path())
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Both programs end the same way. Gives what they leave.
fn same(prepare: &str, form: &str) -> String {
    let script = format!("{prepare}; set +e; $P read-tree {form}");
    let [git, arks] = ["git", env!("CARGO_BIN_EXE_arks")].map(|program| run(program, &script));
    assert_eq!(arks, git, "{script}");
    git
}

const PLAIN: &str = "git sparse-checkout set --no-cone /in/ /other";

#[test]
fn what_is_staged_below_a_new_file_outside() {
    let below = format!(
        "{PLAIN}; mkdir -p out/new; echo mine > out/new/x
git add --sparse out/new/x; echo later > out/new/x"
    );
    let left = same(&below, FORMS[0]);
    assert!(left.contains("\tout/new/x\n"), "{left}");
    assert!(!left.contains("\tout/new\n"), "{left}");
    assert!(left.contains("out/new/x: later"), "{left}");
}

#[test]
fn a_directory_becomes_a_file_outside() {
    for set in [PLAIN, "git sparse-checkout set in"] {
        for file in ["true", "mkdir -p out/f; echo hidden > out/f/x.ign"] {
            let dirs = format!("git switch -q dirs; {set}; {file}");
            for form in ["-m -u HEAD main", "--reset -u main", "--reset -u HEAD main"] {
                let left = same(&dirs, form);
                assert!(left.contains("\tout/f\n"), "{left}");
                assert!(!left.contains(" 0\tout/f/x\n"), "{left}");
            }
        }
    }
}

/// An untracked file outside stays, and one of an entry goes with `--reset`.
#[test]
fn a_file_that_stands_outside() {
    for there in [
        "mkdir -p out; echo mine > out/new",
        "mkdir -p out/new; echo mine > out/new/y",
        "mkdir -p out; echo one > out/f; touch -t 200101010000 out/f",
        "mkdir -p out; echo mine > out/f",
    ] {
        for form in FORMS {
            same(&format!("{PLAIN}; {there}"), form);
        }
    }
}

/// The patterns take `out` in again: a file that changes is written and has no mark.
#[test]
fn a_changed_file_inside_loses_its_mark() {
    let patterns = "printf '/in/\\n/other\\n/out/\\n' > .git/info/sparse-checkout";
    let left = same(&format!("{PLAIN}; {patterns}"), FORMS[0]);
    assert!(left.contains("out/f: two"), "{left}");
    assert!(left.contains("out/new: new"), "{left}");
}

/// Edits outside that `--reset` keeps: an entry that does not change, beside two or three trees.
#[test]
fn an_edited_file_outside_with_reset() {
    for edit in [
        "echo mine > out/f",
        "echo staged > out/f; git add --sparse out/f; echo mine > out/f",
        "echo mine > out/f; git update-index --no-skip-worktree --assume-unchanged out/f",
    ] {
        let edited = format!("{PLAIN}; mkdir -p out; {edit}");
        for form in ["--reset -u HEAD main", "--reset -u main HEAD HEAD"] {
            let left = same(&edited, form);
            assert!(left.contains("./out/f: mine"), "{left}");
        }
        same(&edited, "--reset -u HEAD");
    }
}

#[test]
fn a_directory_in_the_place_of_a_file_outside() {
    for set in [PLAIN, "git sparse-checkout set in"] {
        let there = format!("{set}; mkdir -p out/f; echo mine > out/f/x");
        for form in [FORMS[1], FORMS[2], "--reset -u HEAD dirs"] {
            let left = same(&there, form);
            assert!(left.contains("= 0\n"), "{left}");
            assert!(left.contains("./out/f/x: mine"), "{left}");
        }
    }
}

/// `sparse.expectFilesOutsideOfPatterns`: files with the mark are not looked at.
#[test]
fn files_that_are_expected_outside() {
    let expect = "git config sparse.expectFilesOutsideOfPatterns true; mkdir -p out";
    for form in FORMS {
        let left = same(&format!("{PLAIN}; {expect}; echo mine > out/f"), form);
        assert!(left.contains("= 0\n"), "{left}");
        assert!(left.contains("./out/f: mine"), "{left}");
        same(&format!("{PLAIN}; {expect}; echo mine > out/new"), form);
    }
    let gone = format!("{PLAIN}; {expect}; echo mine > out/f");
    for form in ["--reset -u dirs", "-m -u HEAD dirs"] {
        same(&gone, form);
    }
}
