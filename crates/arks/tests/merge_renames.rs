//! Merges in which a file was renamed: the text of every side is in the result or in the
//! conflict, with the stages and the words of git (#1610).
//!
//! Primary: <https://git-scm.com/docs/git-merge>, <https://git-scm.com/docs/merge-strategies>,
//! <https://git-scm.com/docs/git-config> (`merge.renames`). The rows are measured with git
//! 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Merge Tester");
        command.env(format!("GIT_{who}_EMAIL"), "merge@example.com");
        command.env(format!("GIT_{who}_DATE"), "1700000000 +0000");
    }
    command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap()
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `mv <a> <b>`, `rm <a>`, `new <a>` or `edit <a> <word>`, which replaces the first line.
fn change(root: &Path, steps: &str) {
    for step in steps.split(", ") {
        match step.split(' ').collect::<Vec<_>>()[..] {
            ["mv", from, to] => drop(ok(root, &["mv", from, to])),
            ["rm", path] => drop(ok(root, &["rm", "-q", path])),
            ["new", path] => fs::write(root.join(path), format!("new {path}\n")).unwrap(),
            ["edit", path, word] => {
                let text = fs::read_to_string(root.join(path)).unwrap();
                let rest = text.split_once('\n').unwrap().1;
                fs::write(root.join(path), format!("{word}\n{rest}")).unwrap();
            }
            _ => panic!("{step}"),
        }
        if let ["new" | "edit", path, ..] = step.split(' ').collect::<Vec<_>>()[..] {
            ok(root, &["add", path]);
        }
    }
    ok(root, &["commit", "-q", "-m", steps]);
}

/// Exit code, stages and words, then the files.
fn merged(program: &str, command: &[&str], ours: &str, theirs: &str) -> (String, String) {
    let tmp = TempDir::new().unwrap();
    let root = &tmp.path().join("r");
    fs::create_dir(root).unwrap();
    ok(root, &["init", "-q", "-b", "main"]);
    ok(root, &["config", "core.autocrlf", "false"]);
    for (name, first) in [("f", 100), ("g", 200)] {
        let text: String = (first..first + 20).map(|n| format!("{n}\n")).collect();
        fs::write(root.join(name), text).unwrap();
        ok(root, &["add", name]);
    }
    ok(root, &["commit", "-q", "-m", "base"]);
    ok(root, &["checkout", "-q", "-b", "side"]);
    change(root, theirs);
    ok(root, &["checkout", "-q", "main"]);
    change(root, ours);
    let out = run(program, root, command);
    let stages = ok(root, &["ls-files", "--stage"]);
    let names = stages.lines().map(|line| {
        let (entry, path) = line.split_once('\t').unwrap();
        format!("{path}:{}", entry.rsplit(' ').next().unwrap())
    });
    let names = names.collect::<Vec<_>>().join(" ");
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut words: Vec<&str> = said.lines().filter(|l| l.starts_with("CONFLICT")).collect();
    words.sort_unstable();
    let head = format!(
        "{} {names}\n{}",
        out.status.code().unwrap(),
        words.join("\n")
    );
    let mut files = stages;
    for name in ["f", "g", "n", "m"] {
        if let Ok(text) = fs::read_to_string(root.join(name)) {
            files.push_str(&format!("== {name}\n{text}"));
        }
    }
    (head, files)
}

const ROWS: [(&str, &str, &str); 13] = [
    ("mv f n", "edit f T", "0 g:0 n:0\n"),
    (
        "mv f n",
        "mv f m",
        "1 f:1 g:0 m:3 n:2\nCONFLICT (rename/rename): f renamed to n in HEAD and to m in side.",
    ),
    (
        "mv f n, edit n O",
        "mv f m, edit m T",
        "1 f:1 g:0 m:3 n:2\nCONFLICT (rename/rename): f renamed to n in HEAD and to m in side.",
    ),
    (
        "mv f n",
        "mv g n",
        "1 n:2 n:3\nCONFLICT (add/add): Merge conflict in n",
    ),
    (
        "mv f n, edit g O",
        "mv g n, edit f T",
        "1 n:2 n:3\nCONFLICT (add/add): Merge conflict in n",
    ),
    (
        "mv f n",
        "rm f",
        "1 g:0 n:1 n:2\nCONFLICT (rename/delete): f renamed to n in HEAD, but deleted in side.",
    ),
    (
        "mv f n, edit n O",
        "rm f",
        "1 g:0 n:1 n:2\nCONFLICT (rename/delete): f renamed to n in HEAD, but deleted in side.",
    ),
    (
        "rm f",
        "mv f n",
        "1 g:0 n:1 n:3\nCONFLICT (rename/delete): f renamed to n in side, but deleted in HEAD.",
    ),
    (
        "rm f",
        "mv f n, edit n T",
        "1 g:0 n:1 n:3\nCONFLICT (modify/delete): n deleted in HEAD and modified in side.  \
         Version side of n left in tree.\n\
         CONFLICT (rename/delete): f renamed to n in side, but deleted in HEAD.",
    ),
    (
        "mv f n",
        "new n",
        "1 g:0 n:2 n:3\nCONFLICT (add/add): Merge conflict in n",
    ),
    (
        "mv f n",
        "new n, edit f T",
        "1 g:0 n:2 n:3\nCONFLICT (add/add): Merge conflict in n",
    ),
    (
        "mv f n, edit n O",
        "new n, edit f T",
        "1 g:0 n:2 n:3\nCONFLICT (rename involved in collision): rename of f -> n has content \
         conflicts AND collides with another path; this may result in nested conflict markers.",
    ),
    (
        "mv f n, edit n O",
        "mv f n, edit n T",
        "1 g:0 n:1 n:2 n:3\nCONFLICT (content): Merge conflict in n",
    ),
];

#[test]
fn a_renamed_file_is_merged_as_git_does() {
    let has_git = Command::new("git").arg("--version").output().is_ok();
    for (ours, theirs, expected) in ROWS {
        let mine = merged(ARKS, &["merge", "side"], ours, theirs);
        let (head, words) = mine.0.split_once('\n').unwrap();
        let (code, said) = expected.split_once('\n').unwrap();
        assert_eq!(head, code, "{ours} | {theirs}");
        for line in said.lines() {
            assert!(words.contains(line), "{ours} | {theirs}: {words}");
        }
        if !has_git {
            continue;
        }
        for command in ["merge", "cherry-pick", "rebase"] {
            let row = format!("{command}: {ours} | {theirs}");
            let mine = merged(ARKS, &[command, "side"], ours, theirs);
            assert_eq!(
                mine,
                merged("git", &[command, "side"], ours, theirs),
                "{row}"
            );
        }
    }
}

/// A rename against a deletion with `rebase --apply`: the version before and the renamed one are
/// in the index. git 2.43.0 leaves the renamed one alone there.
#[test]
fn rebase_apply_stops_at_a_rename_against_a_deletion() {
    let has_git = Command::new("git").arg("--version").output().is_ok();
    for (ours, theirs, stages) in [
        ("mv f n", "rm f", "1 g:0 n:1 n:3"),
        ("mv f n, edit n O", "rm f", "1 g:0 n:1 n:3"),
        ("rm f", "mv f n", "1 g:0 n:1 n:2"),
        ("rm f", "mv f n, edit n T", "1 g:0 n:1 n:2"),
    ] {
        let command = &["rebase", "--apply", "side"];
        let mine = merged(ARKS, command, ours, theirs);
        assert_eq!(mine.0.lines().next(), Some(stages), "{ours} | {theirs}");
        if has_git {
            let git = merged("git", command, ours, theirs);
            let git = git.0.lines().next().unwrap().to_owned();
            let is_as_git = git == stages || git == stages.replace(" n:1", "");
            assert!(is_as_git, "{ours} | {theirs}: {git}");
        }
    }
}

/// Without the search a rename is a deleted and a new file.
#[test]
fn renames_can_be_left_out() {
    let apart = "1 f:1 f:3 g:0 n:0";
    let together = "0 g:0 n:0";
    for (command, expected) in [
        (&["merge", "-X", "no-renames", "side"][..], apart),
        (&["cherry-pick", "-X", "no-renames", "side"], apart),
        (&["-c", "merge.renames=false", "merge", "side"], apart),
        (&["-c", "diff.renames=false", "merge", "side"], apart),
        (
            &[
                "-c",
                "merge.renames=false",
                "merge",
                "-Xfind-renames",
                "side",
            ],
            together,
        ),
        (&["merge", "-X", "find-renames=100%", "side"], together),
        (&["merge", "side"], together),
    ] {
        let mine = merged(ARKS, command, "mv f n", "edit f T");
        assert_eq!(mine.0.lines().next(), Some(expected), "{command:?}");
    }
    // The renamed file was edited: it is 95% alike.
    let edited = |option| {
        merged(
            ARKS,
            &["merge", option, "side"],
            "mv f n, edit n O",
            "edit g T",
        )
        .0
    };
    assert!(edited("-Xfind-renames=90%").starts_with("0 "));
    let edited = |option| {
        merged(
            ARKS,
            &["merge", option, "side"],
            "mv f n, edit n O",
            "edit f T",
        )
        .0
    };
    assert!(edited("-Xfind-renames=90%").starts_with("1 g:0 n:1 n:2 n:3"));
    assert!(edited("-Xfind-renames=99%").starts_with("1 f:1 f:3 g:0 n:0"));
}

/// Two merge bases in which `f` has another name: the base of the merge has both names, with
/// the conflict of the two versions in each.
#[test]
fn several_merge_bases_are_merged_with_their_renames() {
    let bases = |program: &str, ours: &str, theirs: &str| {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        fs::create_dir(root).unwrap();
        ok(root, &["init", "-q", "-b", "main"]);
        ok(root, &["config", "core.autocrlf", "false"]);
        let text: String = (100..120).map(|n| format!("{n}\n")).collect();
        fs::write(root.join("f"), text).unwrap();
        ok(root, &["add", "f"]);
        ok(root, &["commit", "-q", "-m", "base"]);
        ok(root, &["checkout", "-q", "-b", "side"]);
        change(root, theirs);
        ok(root, &["branch", "theirs"]);
        ok(root, &["checkout", "-q", "main"]);
        change(root, ours);
        ok(root, &["branch", "ours"]);
        // Each side takes the other commit and writes both files anew.
        for (branch, other) in [("side", "ours"), ("main", "theirs")] {
            ok(root, &["checkout", "-q", branch]);
            ok(root, &["merge", "-q", "-s", "ours", "-m", "both", other]);
            for name in ["n", "m"] {
                fs::write(root.join(name), format!("{branch} {name}\n")).unwrap();
                ok(root, &["add", name]);
            }
            ok(root, &["commit", "-q", "-m", "anew"]);
        }
        let out = run(program, root, &["merge", "side"]);
        let stages = ok(root, &["ls-files", "--stage"]);
        let base = |name: &str| ok(root, &["show", &format!(":1:{name}")]);
        (out.status.code(), stages, base("n"), base("m"))
    };
    let has_git = Command::new("git").arg("--version").output().is_ok();
    let rows = [
        ("mv f n", "mv f m", "100\n"),
        ("mv f n, edit n O", "mv f m, edit m T", "<<<<<<<<<< "),
    ];
    for (ours, theirs, first) in rows {
        let mine = bases(ARKS, ours, theirs);
        assert_eq!(mine.0, Some(1), "{ours} | {theirs}");
        assert_eq!(mine.2, mine.3, "{ours} | {theirs}");
        assert!(mine.2.starts_with(first), "{ours} | {theirs}: {}", mine.2);
        if has_git {
            assert_eq!(mine, bases("git", ours, theirs), "{ours} | {theirs}");
        }
    }
}

/// An uncommitted edit is in the way only where the merge writes.
#[test]
fn an_edit_in_a_file_that_stays_does_not_stop_the_merge() {
    for command in ["merge", "cherry-pick"] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        ok(root, &["init", "-q", "-b", "main"]);
        ok(root, &["config", "core.autocrlf", "false"]);
        change(root, "new f, new g");
        ok(root, &["checkout", "-q", "-b", "side"]);
        change(root, "edit f T");
        ok(root, &["checkout", "-q", "main"]);
        change(root, "new n");
        fs::write(root.join("n"), "not committed\n").unwrap();
        ok(root, &[command, "side"]);
        let text = |name: &str| fs::read_to_string(root.join(name)).unwrap();
        assert_eq!(text("n"), "not committed\n", "{command}");
        assert_eq!(text("f"), "T\n", "{command}");
        fs::write(root.join("f"), "in the way\n").unwrap();
        ok(root, &["reset", "-q", "HEAD~1"]);
        let out = run(ARKS, root, &[command, "side"]);
        assert!(!out.status.success(), "{command}: {out:?}");
        assert_eq!(text("f"), "in the way\n", "{command}");
        assert_eq!(text("n"), "not committed\n", "{command}");
    }
}

/// Their side deleted a file that our side changed: our file stays as the user has it, with an
/// edit that is not committed.
#[test]
fn a_file_that_they_deleted_stays_as_the_user_has_it() {
    for command in [
        &["merge", "side"][..],
        &["cherry-pick", "side"],
        &["cherry-pick", "-n", "side"],
    ] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        ok(root, &["init", "-q", "-b", "main"]);
        ok(root, &["config", "core.autocrlf", "false"]);
        change(root, "new f, new g");
        ok(root, &["checkout", "-q", "-b", "side"]);
        ok(root, &["rm", "-q", "f"]);
        ok(root, &["commit", "-q", "-m", "gone"]);
        ok(root, &["checkout", "-q", "main"]);
        change(root, "edit f O");
        fs::write(root.join("f"), "not committed\n").unwrap();
        let out = run(ARKS, root, command);
        assert_eq!(out.status.code(), Some(1), "{command:?}: {out:?}");
        let stages = ok(root, &["ls-files", "-s", "f"]);
        assert_eq!(stages.lines().count(), 2, "{command:?}: {stages}");
        let left = fs::read_to_string(root.join("f")).unwrap();
        assert_eq!(left, "not committed\n", "{command:?}");
    }
}

/// Both sides renamed a file and their side changed it: the change goes into our file too, so an
/// edit there that is not committed stops the command before anything is written.
#[test]
fn an_edit_in_a_file_that_both_sides_renamed_stays() {
    for (command, abort, code) in [
        (&["merge", "side"][..], None, 2),
        (&["cherry-pick", "side"], None, 128),
        (
            &["am", "-q", "-3", "../m.patch"],
            Some(["am", "--abort"]),
            128,
        ),
    ] {
        let tmp = TempDir::new().unwrap();
        let root = &tmp.path().join("r");
        fs::create_dir(root).unwrap();
        ok(root, &["init", "-q", "-b", "main"]);
        ok(root, &["config", "core.autocrlf", "false"]);
        let text: String = (100..120).map(|n| format!("{n}\n")).collect();
        fs::write(root.join("f"), &text).unwrap();
        ok(root, &["add", "f"]);
        ok(root, &["commit", "-q", "-m", "base"]);
        ok(root, &["checkout", "-q", "-b", "side"]);
        change(root, "mv f m, edit m T");
        let patch = ok(root, &["format-patch", "--stdout", "-1"]);
        fs::write(tmp.path().join("m.patch"), patch).unwrap();
        ok(root, &["checkout", "-q", "main"]);
        change(root, "mv f n");
        let edited = text + "not committed\n";
        fs::write(root.join("n"), &edited).unwrap();
        let out = run(ARKS, root, command);
        assert_eq!(out.status.code(), Some(code), "{command:?}: {out:?}");
        let left = || fs::read_to_string(root.join("n")).unwrap();
        assert_eq!(left(), edited, "{command:?}");
        assert!(!root.join("m").exists(), "{command:?}");
        if let Some(abort) = abort {
            ok(root, &abort);
            assert_eq!(left(), edited, "{abort:?}");
        }
    }
}
