//! `am -3` merges a mail that does not apply as a whole, compared with git (#1304, #1478).
//! Cite: <https://git-scm.com/docs/git-am> (`--3way`, `--continue`, `--skip`, `--abort`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const BLOCK: &str = "{\n x\n y\n z\n w\n v\n}\n";

/// The exit code and what `program` writes.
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
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// Writes the files (`None` removes one) and commits them.
fn commit(dir: &Path, message: &str, files: &[(&str, Option<&str>)]) {
    for (name, text) in files {
        match text {
            Some(text) => fs::write(dir.join(name), text).unwrap(),
            None => fs::remove_file(dir.join(name)).unwrap(),
        }
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

type Files<'a> = &'a [(&'a str, Option<&'a str>)];

/// `main` has `base` and `ours`; the mail is `theirs` on `base`. `None` without git.
fn repository(outer: &Path, base: Files, theirs: Files, ours: Files) -> Option<PathBuf> {
    Command::new("git").arg("--version").output().ok()?;
    let dir = outer.join("r");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "core.autocrlf", "false"]);
    commit(&dir, "base", base);
    git(&dir, &["checkout", "-qb", "side"]);
    commit(&dir, "side", theirs);
    let mail = git(&dir, &["format-patch", "-1", "--stdout"]);
    fs::write(outer.join("mail"), mail).unwrap();
    git(&dir, &["checkout", "-q", "main"]);
    commit(&dir, "ours", ours);
    Some(dir)
}

/// The files, the index, the status and the commits with their files.
fn state(dir: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = fs::read_to_string(&path).unwrap();
            lines.push(format!("{} {text:?}", path.display()));
        }
    }
    lines.sort();
    lines.push(git(dir, &["ls-files", "-s"]));
    lines.push(git(dir, &["status", "--porcelain"]));
    lines.push(git(dir, &["log", "--format=%s", "--raw", "--no-renames"]));
    let is_stopped = dir.join(".git/rebase-apply").exists();
    lines.push(format!("stopped: {is_stopped}"));
    lines
}

/// `am -3` and then `am` with `then`, with git and with arks from the same state.
fn compare(dir: &Path, name: &str, prepare: &dyn Fn(&Path), then: &str) -> Vec<String> {
    let start = git(dir, &["rev-parse", "main"]);
    let [expected, got] = ["git", ARKS].map(|program| {
        git(dir, &["reset", "-q", "--hard", start.trim()]);
        git(dir, &["clean", "-fdqx"]);
        prepare(dir);
        let (code, _) = run(program, dir, &["am", "-3", "../mail"]);
        let mut seen = vec![format!("{code:?}")];
        seen.extend(state(dir));
        if dir.join(".git/rebase-apply").exists() {
            if then == "--continue" {
                fs::write(dir.join("a"), "resolved\n").unwrap();
                git(dir, &["add", "a"]);
            }
            let (code, _) = run(program, dir, &["am", then]);
            seen.push(format!("{code:?}"));
            seen.extend(state(dir));
            let _ = fs::remove_dir_all(dir.join(".git/rebase-apply"));
        }
        seen
    });
    git(dir, &["reset", "-q", "--hard", start.trim()]);
    git(dir, &["clean", "-fdqx"]);
    assert_eq!(expected, got, "{name}, then {then}");
    got
}

const BASE: Files = &[
    ("a", Some("1\n")),
    ("d", Some("d\n")),
    ("k", Some("k\n")),
    ("z", Some("1\n")),
];
const THEIRS: Files = &[
    ("a", Some("side\n")),
    ("d", None),
    ("n", Some("new\n")),
    ("z", Some("side\n")),
];
const OURS: Files = &[("a", Some("main\n"))];

#[test]
fn the_files_without_a_conflict_are_kept() {
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, OURS) else {
        return;
    };
    for then in ["--continue", "--skip", "--abort"] {
        compare(&dir, "one conflict", &|_| (), then);
    }
    // The commit of `--continue` has every file of the mail.
    let (code, _) = run(ARKS, &dir, &["am", "-3", "../mail"]);
    assert_eq!(code, Some(128));
    fs::write(dir.join("a"), "resolved\n").unwrap();
    git(&dir, &["add", "a"]);
    let (code, _) = run(ARKS, &dir, &["am", "--continue"]);
    assert_eq!(code, Some(0));
    let names = git(&dir, &["show", "--format=", "--name-status", "HEAD"]);
    assert_eq!(names, "M\ta\nD\td\nA\tn\nM\tz\n");
}

#[test]
fn what_the_user_has_changed_stays() {
    type Prepare = fn(&Path);
    let rows: [(&str, Prepare); 6] = [
        ("an untracked file in the way", |dir| {
            fs::write(dir.join("n"), "mine\n").unwrap();
        }),
        ("an untracked file in a directory in the way", |dir| {
            fs::create_dir(dir.join("n")).unwrap();
            fs::write(dir.join("n/x"), "mine\n").unwrap();
        }),
        ("an empty directory in the way", |dir| {
            fs::create_dir(dir.join("n")).unwrap();
        }),
        ("another untracked file", |dir| {
            fs::write(dir.join("u"), "mine\n").unwrap();
        }),
        ("an edit in a file of the mail", |dir| {
            fs::write(dir.join("z"), "1\nmine\n").unwrap();
        }),
        ("an edit in another file", |dir| {
            fs::write(dir.join("k"), "k\nmine\n").unwrap();
        }),
    ];
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, OURS) else {
        return;
    };
    for (name, prepare) in rows {
        for then in ["--continue", "--skip", "--abort"] {
            compare(&dir, name, &prepare, then);
        }
    }
}

#[test]
fn a_change_in_the_index_stops_the_mail() {
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, OURS) else {
        return;
    };
    fs::write(dir.join("k"), "k\nstaged\n").unwrap();
    git(&dir, &["add", "k"]);
    let before = state(&dir);
    let (code, _) = run(ARKS, &dir, &["am", "-3", "../mail"]);
    assert_eq!(code, Some(128));
    assert_eq!(state(&dir), before);
    let (code, _) = run("git", &dir, &["am", "-3", "../mail"]);
    assert_eq!(code, Some(128));
    // Git waits for the next command here; the files and the index are the same.
    let after = state(&dir);
    assert_eq!(after[..after.len() - 1], before[..before.len() - 1]);
}

#[test]
fn a_change_comes_into_the_right_block() {
    let lines = |from: &str, to: &str| -> String {
        let all = (1..=20).map(|n| format!("{n}\n"));
        all.map(|line| if line == from { to.to_owned() } else { line })
            .collect()
    };
    let blocks = BLOCK.repeat(3);
    let mut changed: Vec<&str> = blocks.lines().collect();
    changed[10] = " Z";
    let changed = changed.join("\n") + "\n";
    let shifted = format!("{BLOCK}T\n{blocks}");
    let (start, ten) = (lines("", ""), lines("10\n", "ten\n"));
    let near = lines("8\n", "eight\n");
    let same_line = lines("10\n", "TEN\n");
    // `a` applies as it is, needs the merge, has a conflict.
    for (ours, line) in [(&start, 12), (&near, 19), (&same_line, 19)] {
        let outer = TempDir::new().unwrap();
        let Some(dir) = repository(
            outer.path(),
            &[("a", Some(&start)), ("b", Some(&blocks))],
            &[("a", Some(&ten)), ("b", Some(&changed))],
            &[("a", Some(ours)), ("b", Some(&shifted))],
        ) else {
            return;
        };
        let seen = compare(&dir, &format!("line {line}"), &|_| (), "--continue");
        let name = dir.join("b").display().to_string();
        let b = seen.iter().find(|entry| entry.starts_with(&name)).unwrap();
        let found = b.split("\\n").position(|text| text == " Z");
        assert_eq!(found, Some(line - 1));
    }
}

#[test]
fn a_new_file_with_the_name_of_a_tracked_one() {
    let theirs: Files = &[("a", Some("side\n")), ("n", Some("new\n"))];
    // Another text is a conflict, the same text is not.
    for ours in ["ours\n", "new\n"] {
        for a in ["1\n", "main\n"] {
            let outer = TempDir::new().unwrap();
            let ours: Files = &[("a", Some(a)), ("n", Some(ours))];
            let Some(dir) = repository(outer.path(), &BASE[..1], theirs, ours) else {
                return;
            };
            for then in ["--continue", "--skip", "--abort"] {
                compare(&dir, "a new file", &|_| (), then);
            }
        }
    }
}

#[test]
fn a_mail_that_is_there_already_makes_no_commit() {
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, THEIRS) else {
        return;
    };
    let seen = compare(&dir, "applied already", &|_| (), "--skip");
    assert_eq!(seen[0], "Some(0)");
    assert_eq!(git(&dir, &["log", "-1", "--format=%s"]), "ours\n");
}

#[test]
fn a_file_in_the_place_of_a_directory_stops_the_mail_before_it_writes() {
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, OURS) else {
        return;
    };
    // The mail has `l/n`, and `main` has a file `l`.
    git(&dir, &["checkout", "-q", "side"]);
    fs::create_dir(dir.join("l")).unwrap();
    commit(
        &dir,
        "below",
        &[("a", Some("again\n")), ("l/n", Some("n\n"))],
    );
    let mail = git(&dir, &["format-patch", "-1", "--stdout"]);
    fs::write(outer.path().join("mail"), mail).unwrap();
    git(&dir, &["checkout", "-q", "main"]);
    commit(&dir, "file", &[("l", Some("ours\n"))]);
    let before = state(&dir);
    let (code, _) = run(ARKS, &dir, &["am", "-3", "../mail"]);
    assert_eq!(code, Some(128));
    let after = state(&dir);
    assert_eq!(after[..after.len() - 1], before[..before.len() - 1]);
    let (code, _) = run(ARKS, &dir, &["am", "--abort"]);
    assert_eq!(code, Some(0));
    assert_eq!(state(&dir), before);
}

#[test]
fn a_new_file_is_not_left_out_when_both_sides_rename() {
    let text: String = (1..=20).map(|n| format!("{n}\n")).collect();
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(
        outer.path(),
        &[("b", Some(&text)), ("k", Some("k\n"))],
        &[("b", None), ("n", Some(&text)), ("e", Some("theirs\n"))],
        &[("b", None), ("e", Some(&text))],
    ) else {
        return;
    };
    let (code, _) = run(ARKS, &dir, &["am", "-3", "../mail"]);
    assert_eq!(code, Some(128));
    let is_there = fs::read_to_string(dir.join("e"))
        .unwrap()
        .contains("theirs");
    let is_untouched = git(&dir, &["status", "--porcelain"]).is_empty();
    assert!(is_there || is_untouched);
}

#[test]
fn the_modes_of_the_mail_are_kept() {
    let lines = |third: &str, first: &str| {
        let rest: String = (4..=12).map(|n| format!("{n}\n")).collect();
        format!("{first}\n2\n{third}\n{rest}")
    };
    let (base, theirs) = (lines("3", "1"), lines("side", "1"));
    let outer = TempDir::new().unwrap();
    // The first merge has no conflict, the second one has.
    for ours in [lines("3", "main"), lines("main", "1")] {
        for is_only_modes in [false, true] {
            let new = (!is_only_modes).then_some("new\n");
            let Some(dir) = repository(
                outer.path(),
                &[("a", Some(&base)), ("k", Some("k\n")), ("x", Some("x\n"))],
                &[("a", Some(&theirs)), ("n", Some("new\n"))],
                &[("a", Some(&ours))],
            ) else {
                return;
            };
            git(&dir, &["checkout", "-q", "side"]);
            git(&dir, &["update-index", "--chmod=+x", "k", "n"]);
            if new.is_none() {
                git(&dir, &["rm", "-qf", "--cached", "n"]);
            }
            git(&dir, &["commit", "-q", "--amend", "-m", "side"]);
            let mail = git(&dir, &["format-patch", "-1", "--stdout"]);
            fs::write(outer.path().join("mail"), mail).unwrap();
            git(&dir, &["reset", "-q", "--hard"]);
            git(&dir, &["checkout", "-qf", "main"]);
            for then in ["--continue", "--skip", "--abort"] {
                compare(&dir, "modes", &|_| (), then);
            }
        }
    }
}

#[test]
fn a_mail_without_the_ids_of_its_files_is_not_merged() {
    let outer = TempDir::new().unwrap();
    let Some(dir) = repository(outer.path(), BASE, THEIRS, OURS) else {
        return;
    };
    let mail = fs::read_to_string(outer.path().join("mail")).unwrap();
    let without: String = mail
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("index "))
        .collect();
    fs::write(outer.path().join("mail"), without).unwrap();
    for then in ["--continue", "--skip", "--abort"] {
        let seen = compare(&dir, "no ids", &|_| (), then);
        assert_eq!(seen[0], "Some(128)");
    }
}

#[test]
fn a_new_file_and_a_rename_to_its_name_are_a_conflict() {
    let text: String = (1..=20).map(|n| format!("{n}\n")).collect();
    let renamed: Files = &[("b", None), ("e", Some(&text))];
    let added: Files = &[("e", Some("another text\n"))];
    let outer = TempDir::new().unwrap();
    for (name, theirs, ours) in [
        ("the mail renames", renamed, added),
        ("HEAD renames", added, renamed),
    ] {
        let base: Files = &[("b", Some(&text)), ("k", Some("k\n"))];
        let Some(dir) = repository(outer.path(), base, theirs, ours) else {
            return;
        };
        for then in ["--continue", "--skip", "--abort"] {
            let seen = compare(&dir, name, &|_| (), then);
            assert_eq!(seen[0], "Some(128)");
        }
    }
}

#[test]
fn an_edit_that_the_merge_leaves_alone_is_kept() {
    let theirs: Files = &[("a", Some("1\nside\n")), ("d", Some("new\n"))];
    let base: Files = &[("a", Some("1\n")), ("d", Some("d\n"))];
    // `d` has the text of the mail already; `a` applies, or has a conflict.
    for a in ["1\n", "main\n"] {
        for (edited, is_written) in [("d", false), ("a", true)] {
            let outer = TempDir::new().unwrap();
            let ours: Files = &[("a", Some(a)), ("d", Some("new\n")), ("k", Some("k\n"))];
            let Some(dir) = repository(outer.path(), base, theirs, ours) else {
                return;
            };
            let edit = |dir: &Path| fs::write(dir.join(edited), "edited\n").unwrap();
            for then in ["--continue", "--abort"] {
                let seen = compare(&dir, &format!("edit in {edited}"), &edit, then);
                let is_refused = seen[0] == "Some(128)" && !seen.iter().any(|l| l.contains("UU"));
                assert_eq!(is_refused, is_written, "{edited} {a}");
            }
        }
    }
}
