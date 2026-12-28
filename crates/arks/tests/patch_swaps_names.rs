//! Patches and mails in which a file gets the name of another one, compared with git: the exit
//! code, the files, the index and the commit.
//! Cite: <https://git-scm.com/docs/git-apply>, <https://git-scm.com/docs/git-am>.

use std::fs;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const FILES: [&str; 4] = ["f", "g", "h", "d/a"];
const APPLY: [&[&str]; 6] = [
    &["apply"],
    &["apply", "--index"],
    &["apply", "--cached"],
    &["apply", "--3way"],
    &["apply", "-R"],
    &["apply", "--index", "-R"],
];
const AM: [&[&str]; 2] = [&["am"], &["am", "-3"]];

fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// A file whose lines tell where it comes from, long enough for `git diff -B`.
fn contents(name: &str) -> String {
    (1..=99).map(|line| format!("{name} {line}\n")).collect()
}

/// A repository in `dir` with one commit of `FILES`.
fn prepare(dir: &Path) {
    fs::create_dir_all(dir.join("d")).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    for name in FILES {
        fs::write(dir.join(name), contents(name)).unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "one"]);
}

/// The names below `dir` with their contents, without `.git`.
fn files(dir: &Path, below: &str, found: &mut Vec<String>) {
    for entry in fs::read_dir(dir.join(below)).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let path = format!("{below}{name}");
        if path == ".git" {
            continue;
        }
        if dir.join(&path).is_dir() {
            found.push(format!("{path}/"));
            files(dir, &format!("{path}/"), found);
        } else {
            let text = fs::read_to_string(dir.join(&path)).unwrap();
            found.push(format!("{path}: {text}"));
        }
    }
}

/// What the commands `steps` leave when `program` runs them one after the other.
fn left(program: &str, setup: &dyn Fn(&Path), steps: &[&[&str]]) -> String {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    prepare(&dir);
    setup(&dir);
    let codes = steps.iter().map(|args| run(program, &dir, args).0);
    let codes: Vec<_> = codes.collect();
    let mut found = Vec::new();
    files(&dir, "", &mut found);
    found.sort();
    let index = git(&dir, &["ls-files", "-s"]);
    let commit = git(&dir, &["ls-tree", "-r", "HEAD"]);
    format!("{codes:?}\n{}\n{index}\n{commit}", found.join("\n"))
}

fn check(name: &str, setup: &dyn Fn(&Path), steps: &[&[&str]]) {
    let expected = left("git", setup, steps);
    assert_eq!(left(ARKS, setup, steps), expected, "{name}: {steps:?}");
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

fn renamed(old: &str, new: &str) -> String {
    format!(
        "diff --git a/{old} b/{new}\nsimilarity index 100%\nrename from {old}\nrename to {new}\n"
    )
}

/// A rename that changes the second line as well.
fn edited(old: &str, new: &str) -> String {
    format!(
        "diff --git a/{old} b/{new}\nsimilarity index 90%\nrename from {old}\nrename to {new}\n\
         --- a/{old}\n+++ b/{new}\n@@ -1,3 +1,3 @@\n {old} 1\n-{old} 2\n+{old} two\n {old} 3\n"
    )
}

fn mail(patch: &str) -> String {
    format!(
        "From 1111111111111111111111111111111111111111 Mon Sep 17 00:00:00 2001\n\
         From: A <a@example.com>\nDate: Tue, 14 Nov 2023 22:13:20 +0000\n\
         Subject: [PATCH] two\n\n---\n{patch}-- \n2.43.0\n"
    )
}

/// The patches that git applies as a whole.
fn patches() -> Vec<(&'static str, String)> {
    vec![
        ("two names", renamed("f", "g") + &renamed("g", "f")),
        ("two edited files", edited("f", "g") + &edited("g", "f")),
        (
            "three names",
            renamed("f", "g") + &renamed("g", "h") + &renamed("h", "f"),
        ),
        (
            "three names, the other way",
            renamed("h", "f") + &renamed("g", "h") + &renamed("f", "g"),
        ),
        ("a chain", renamed("f", "g") + &renamed("g", "n")),
        (
            "a chain from its end",
            renamed("g", "n") + &renamed("f", "g"),
        ),
        ("a directory", edited("d/a", "h") + &edited("h", "d/a")),
        ("the name of its directory", renamed("d/a", "d")),
    ]
}

#[test]
fn apply_keeps_every_file() {
    if !has_git() {
        return;
    }
    for (name, patch) in patches() {
        let setup = |dir: &Path| fs::write(dir.join("../p"), &patch).unwrap();
        for command in APPLY {
            // Taken back, these two would write over a file that is there.
            if command.contains(&"-R") && name.starts_with("a chain") {
                continue;
            }
            let command = [command, &["../p"]].concat();
            check(name, &setup, &[&command]);
        }
    }
}

#[test]
fn apply_and_its_reverse_give_the_files_back() {
    if !has_git() {
        return;
    }
    for (name, patch) in patches() {
        let setup = |dir: &Path| fs::write(dir.join("../p"), &patch).unwrap();
        check(
            name,
            &setup,
            &[&["apply", "../p"], &["apply", "-R", "../p"]],
        );
        let forth = ["apply", "--index", "../p"];
        let back = ["apply", "--index", "-R", "../p"];
        check(name, &setup, &[&forth, &back]);
    }
}

#[test]
fn a_mail_keeps_every_file() {
    if !has_git() {
        return;
    }
    for (name, patch) in patches() {
        let setup = |dir: &Path| fs::write(dir.join("../m"), mail(&patch)).unwrap();
        for command in AM {
            let command = [command, &["../m"]].concat();
            check(name, &setup, &[&command]);
        }
    }
}

#[test]
fn a_mail_that_needs_a_merge_keeps_every_file() {
    if !has_git() {
        return;
    }
    let setup = |dir: &Path| {
        let edit = |name: &str, line: usize| {
            let old = format!("{name} {line}\n");
            contents(name).replace(&old, &format!("{name} other {line}\n"))
        };
        fs::write(dir.join("f"), edit("g", 2)).unwrap();
        fs::write(dir.join("g"), edit("f", 2)).unwrap();
        git(dir, &["commit", "-q", "-a", "-m", "two"]);
        let mail = git(dir, &["format-patch", "-1", "--stdout", "-B", "-M"]);
        assert!(mail.contains("rename from f") && mail.contains("rename from g"));
        fs::write(dir.join("../m"), mail).unwrap();
        git(dir, &["reset", "-q", "--hard", "HEAD~1"]);
        fs::write(dir.join("h"), "another file\n").unwrap();
        fs::write(dir.join("f"), edit("f", 3)).unwrap();
        git(dir, &["commit", "-q", "-a", "-m", "other"]);
    };
    check("a line beside the change", &setup, &[&["am", "-3", "../m"]]);
}

#[test]
fn a_change_and_a_rename_in_one_patch() {
    if !has_git() {
        return;
    }
    let change =
        "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n f 1\n-f 2\n+f new\n f 3\n";
    let patch = change.to_owned() + &renamed("f", "n");
    let setup = |dir: &Path| fs::write(dir.join("../p"), &patch).unwrap();
    for command in &APPLY[..3] {
        let command = [command, &["../p"][..]].concat();
        check("a change, then a rename", &setup, &[&command]);
    }
}

/// An empty directory gives way, but not on Windows. With a file in it git stops after it has taken
/// the old name away.
#[test]
fn a_directory_has_the_new_name() {
    if !has_git() {
        return;
    }
    for name in ["empty", "full", "d"] {
        let setup = |dir: &Path| {
            fs::create_dir(dir.join("empty")).unwrap();
            fs::create_dir(dir.join("full")).unwrap();
            fs::write(dir.join("full/u"), "not tracked\n").unwrap();
            fs::write(dir.join("../p"), renamed("f", name)).unwrap();
        };
        check(name, &setup, &[&["apply", "../p"]]);
        check(name, &setup, &[&["apply", "--index", "../p"]]);
    }
}

/// The file `g` is in the place of the directory that the new name needs.
/// git stops here too after it has taken the old name away.
#[test]
#[cfg_attr(windows, ignore = "Git for Windows ends with 0 here, arks with 128")]
fn a_file_has_the_name_of_the_directory() {
    if !has_git() {
        return;
    }
    let setup = |dir: &Path| fs::write(dir.join("../p"), renamed("f", "g/n")).unwrap();
    check("g/n", &setup, &[&["apply", "../p"]]);
    check("g/n", &setup, &[&["apply", "--index", "../p"]]);
}

/// The second patch file finds the files as the first one leaves them.
#[test]
fn two_patch_files() {
    if !has_git() {
        return;
    }
    let pairs = [
        ("n", renamed("f", "n"), renamed("n", "m")),
        ("back", renamed("f", "n"), renamed("n", "f")),
        ("edited", edited("f", "n"), renamed("n", "f")),
        (
            "both swap",
            renamed("f", "g") + &renamed("g", "f"),
            renamed("f", "g") + &renamed("g", "f"),
        ),
    ];
    for (name, one, two) in pairs {
        let setup = |dir: &Path| {
            fs::write(dir.join("../p1"), &one).unwrap();
            fs::write(dir.join("../p2"), &two).unwrap();
        };
        for command in &APPLY[..3] {
            let command = [command, &["../p1", "../p2"][..]].concat();
            check(name, &setup, &[&command]);
        }
    }
}

/// The first `count` lines that `program` prints after `setup`.
fn said(program: &str, setup: &dyn Fn(&Path), args: &[&str], count: usize) -> Vec<String> {
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    prepare(&dir);
    setup(&dir);
    let (_, text) = run(program, &dir, args);
    text.lines().take(count).map(str::to_owned).collect()
}

fn removed(name: &str) -> String {
    let lines: String = contents(name).lines().map(|l| format!("-{l}\n")).collect();
    format!(
        "diff --git a/{name} b/{name}\ndeleted file mode 100644\n--- a/{name}\n+++ /dev/null\n\
         @@ -1,99 +0,0 @@\n{lines}"
    )
}

/// A file that keeps its name is not written over by one that is renamed.
#[test]
fn a_name_that_is_taken_is_refused() {
    if !has_git() {
        return;
    }
    let patches = [
        ("tracked", renamed("f", "g")),
        ("tracked, and a change", edited("f", "g")),
        ("not tracked", renamed("f", "u")),
        ("not tracked, and a change", edited("f", "u")),
        (
            "a hunk that does not fit",
            edited("f", "g").replace("f 2", "f 7"),
        ),
        ("no such file", renamed("no", "g")),
        ("deleted before", removed("g") + &renamed("f", "g")),
        ("deleted after", renamed("f", "g") + &removed("g")),
        (
            "a chain onto a deleted file",
            removed("h") + &renamed("g", "h") + &renamed("f", "g"),
        ),
    ];
    for (name, patch) in patches {
        let setup = |dir: &Path| {
            fs::write(dir.join("u"), "not tracked\n").unwrap();
            fs::write(dir.join("../p"), &patch).unwrap();
            fs::write(dir.join("../m"), mail(&patch)).unwrap();
        };
        for command in APPLY {
            let command = [command, &["../p"]].concat();
            check(name, &setup, &[&command]);
        }
        check(name, &setup, &[&["am", "../m"]]);
    }
    let setup = |dir: &Path| {
        fs::write(dir.join("u"), "not tracked\n").unwrap();
        fs::write(dir.join("../p"), renamed("f", "g") + &renamed("h", "u")).unwrap();
    };
    for command in &APPLY[..3] {
        let command = [command, &["../p"][..]].concat();
        let expected = said("git", &setup, &command, 2);
        assert_eq!(said(ARKS, &setup, &command, 2), expected, "{command:?}");
    }
}

/// An edit in the file that has the name stays as well.
#[test]
fn a_mail_does_not_replace_a_file_of_another_name() {
    if !has_git() {
        return;
    }
    for edit in [false, true] {
        let setup = |dir: &Path| {
            git(dir, &["branch", "up"]);
            fs::write(dir.join("z"), "ours\n").unwrap();
            git(dir, &["add", "z"]);
            git(dir, &["commit", "-q", "-m", "our z"]);
            git(dir, &["checkout", "-q", "up"]);
            git(dir, &["mv", "f", "z"]);
            git(dir, &["commit", "-q", "-m", "rename f to z"]);
            let mail = git(dir, &["format-patch", "-M", "-1", "--stdout"]);
            fs::write(dir.join("../m"), mail).unwrap();
            git(dir, &["checkout", "-q", "main"]);
            if edit {
                fs::write(dir.join("z"), "ours\nedited\n").unwrap();
            }
        };
        for command in AM {
            let command = [command, &["../m"]].concat();
            check("a file of ours", &setup, &[&command]);
        }
    }
}

/// `apply --3way` writes over the file where the `index` line names contents to merge.
#[test]
fn a_merge_takes_the_name() {
    if !has_git() {
        return;
    }
    for is_named in [false, true] {
        let setup = |dir: &Path| {
            let old = git(dir, &["rev-parse", "HEAD:f"]);
            let index = format!("index {}..{} 100644\n--- a/f", old.trim(), "1".repeat(40));
            let patch = match is_named {
                true => edited("f", "u").replace("--- a/f", &index),
                false => edited("f", "u"),
            };
            fs::write(dir.join("../p"), patch).unwrap();
            fs::write(dir.join("u"), "not tracked\n").unwrap();
        };
        check("not tracked", &setup, &[&["apply", "--3way", "../p"]]);
    }
}

/// Where the file system ignores case, `apply` and `am` find the old file at the new name and
/// refuse; `am -3` renames it. Elsewhere it is a rename like any other.
#[test]
fn a_rename_in_case_only() {
    if !has_git() {
        return;
    }
    for (old, new) in [("f", "F"), ("d/a", "D/a")] {
        for patch in [renamed(old, new), edited(old, new)] {
            let setup = |dir: &Path| {
                fs::write(dir.join("../p"), &patch).unwrap();
                fs::write(dir.join("../m"), mail(&patch)).unwrap();
            };
            for command in &APPLY[..4] {
                let command = [command, &["../p"][..]].concat();
                check(new, &setup, &[&command]);
            }
            check(new, &setup, &[&["am", "../m"]]);
        }
    }
}
