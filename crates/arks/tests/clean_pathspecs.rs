//! What `clean <pathspec>...` deletes: git-clean(1) and gitglossary(7) "pathspec".
//! The same dry runs with arks and with stock git in one repository, and some real ones.
//! Skipped when `git` is not on PATH.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const VARIABLES: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in VARIABLES {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Clean Tester")
        .env("GIT_AUTHOR_EMAIL", "clean@example.com")
        .env("GIT_COMMITTER_NAME", "Clean Tester")
        .env("GIT_COMMITTER_EMAIL", "clean@example.com")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) {
    let out = run("git", dir, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
}

/// Tracked files, untracked ones, ignored ones (`*.o` and all in `ign`), empty directories
/// (with a `/` at the end), and repositories of their own in `r1`, `r2/n`, `a3/r3`,
/// `a8/r4` and `a9/r5`.
const TRACKED: &str = "d/c s/x a.txt tr/t";
const UNTRACKED: &str = "u.txt a1/f a2/d/f a3/c a3/d/f a4/d/ a5/ a6/c a6/d/e/f A7/f.TXT \
    b1/f b1/i.o b2/f b2/d/i.o b3/i.o b3/d/f ign/f ign/s/g o/ign/f p/ign/f p/w p/q/z \
    tr/ign/f tr/un/f tr/i.o tr/v tr/e/ r1/k r2/n/k r2/f a3/r3/k \
    a8/w a8/ign/f a8/r4/k a9/ign/f a9/r5/k";
const REPOSITORIES: [&str; 5] = ["r1", "r2/n", "a3/r3", "a8/r4", "a9/r5"];

fn repository(root: &Path) {
    let write = |name: &str| {
        let path = root.join(name);
        if name.ends_with('/') {
            fs::create_dir_all(path).unwrap();
        } else {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "text\n").unwrap();
        }
    };
    fs::create_dir_all(root).unwrap();
    git(root, &["init", "-q", "."]);
    TRACKED.split_whitespace().for_each(write);
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "one"]);
    UNTRACKED.split_whitespace().for_each(write);
    for name in REPOSITORIES {
        git(root, &["init", "-q", name]);
    }
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(root.join(".git/info/exclude"), "ign/\n*.o\n").unwrap();
}

fn told(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = run(program, dir, args);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

/// Each line is the arguments of one run.
const ARGUMENTS: &str = "\
    *
    */
    ??/
    ??/*
    ??/d/
    */d/
    a?/?/
    a*
    *f
    *.txt
    ign/*
    ign/nope
    :(glob)*
    :(glob)*/
    :(glob)*/*
    :(glob)**/
    :(glob)**/f
    :(glob)a*/*
    :(literal)a1
    :(icase)a7/*.txt
    :(icase)a7
    :/a1
    a1
    a1/
    a4
    a6 a6/d/e
    a6/ a6/d/e
    a6* a6/d/e
    a6 a6/d*
    a6 *.txt
    a6 x/*
    ??/ p/ign/f
    ??/ a3/d/f
    :(glob)?/ p/q/z
    a6/d/e/f a6*
    b1 b2 b3
    b1/ b2/*
    b?/
    tr
    tr/*
    tr/ign
    p p/ign
    r1
    r1/ r2
    r2/n
    r2/*
    a3 a3/r3
    a3/r3/k
    a8
    a8/
    a9/*
    a9 :!a9/r5
    :!a*
    :!*/
    :!a1
    :!a1/
    :!ign
    :!tr/ign/f
    :!*.o
    a6 :!a6/d
    a6 :!a6
    b1 :!b1/i.o
    b1 :!b1/f
    b3 :!b3/d
    a1 :!?
    :!? a1
    a6/c :!*
    * :!*/
    * :!p/*
    nope
    nope/x
    nope/x u.txt
    d/nope/x
    d/c/x
    a1/f/x
    a1/nope/x a1/nope/y
    :(icase)d/nope/x
    ?/
    ??/
    */r5
    */r?
    ?/*
    :(glob)*/
    :(glob)*/*
    a3 :!a3/r3
    . :(glob)*/
    :(glob)*/ .
    . */
    . a2/ :(glob)a?/
    ign2
    ign2/x
    tr/ign2
    tr/ignx/y tr/ignz
    tr/i
    tr/i :!k
    tr/igx
    a1 :!tr/ign2
    :(icase)TR/IGN2
    :(glob)tr/ign2*
    tr/ign2/x
    tr/ign2/
    ../x";

#[test]
fn a_dry_run_names_what_git_names() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let mut wrong = String::new();
    let mut compare = |dir: &Path, args: &[&str]| {
        let (git, arks) = (
            told("git", dir, args),
            told(env!("CARGO_BIN_EXE_arks"), dir, args),
        );
        if git != arks {
            wrong += &format!("{args:?}\n  git:  {git:?}\n  arks: {arks:?}\n");
        }
    };
    for options in ["-nfd", "-nf", "-nfdx", "-nfdX", "-nffd", "-nffdx", "-nffdX"] {
        for line in ARGUMENTS.lines() {
            let mut args = vec!["clean", options, "--"];
            args.extend(line.split_whitespace());
            compare(&root, &args);
        }
        compare(&root, &["clean", options]);
        for line in ["../a1", "../a*", "*", "nope/x", ":/a1", ":!x"] {
            compare(&root.join("s"), &["clean", options, "--", line]);
        }
        for line in ["d", "d/*", "../a6", "*"] {
            compare(&root.join("a6"), &["clean", options, "--", line]);
        }
    }
    // An argument with `icase` leads to a directory in an untracked one only from there.
    for options in ["-nfd", "-nfdx"] {
        for line in [
            "*",
            ":(icase)*",
            ":(icase)F",
            ":(icase)..",
            ":(icase)* ../..",
        ] {
            for dir in ["a6/d", "a6/d/e", "tr/un"] {
                let mut args = vec!["clean", options, "--"];
                args.extend(line.split_whitespace());
                compare(&root.join(dir), &args);
            }
        }
    }
    // With `-X` it takes an ignored directory above the current one, whatever it names.
    for (dir, rule) in [
        ("a6/d/e", "a6/"),
        ("a6/d", "d/"),
        ("a6/d", "a6/"),
        ("tr/un", "un/"),
    ] {
        for line in ["f", ":(icase)f", ":(icase)nope", "*"] {
            for options in ["-nfd", "-nfdx", "-nfdX", "-nfX"] {
                compare(&root.join(dir), &["clean", options, "-e", rule, "--", line]);
            }
        }
    }
    for option in ["--literal", "--glob", "--noglob", "--icase"] {
        let option = format!("{option}-pathspecs");
        for options in ["-nfd", "-nfdx", "-nfdX"] {
            compare(&root.join("a6/d"), &[&option, "clean", options]);
            compare(
                &root.join("a6/d"),
                &[&option, "clean", options, "--", ":!a1"],
            );
        }
        for line in ["*", "a?/*", "A1", ":!a1"] {
            compare(&root, &[&option, "clean", "-nfd", "--", line]);
        }
        for line in ["d", "../a1", ":/a1", ":!d"] {
            compare(&root.join("a6"), &[&option, "clean", "-nfd", "--", line]);
        }
    }
    assert_eq!(wrong, "");
}

/// What is left after a run that deletes.
fn left(program: &str, args: &[&str]) -> Vec<String> {
    fn list(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().unwrap() == ".git" {
                continue;
            }
            out.push(path.strip_prefix(root).unwrap().display().to_string());
            if path.is_dir() {
                list(&path, root, out);
            }
        }
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let out = run(program, &root, args);
    let mut paths = vec![String::from_utf8_lossy(&out.stdout).into_owned()];
    list(&root, &root, &mut paths);
    paths[1..].sort();
    paths
}

#[test]
fn the_same_paths_are_left() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for args in [
        &["clean", "-fd", "--", "*/"][..],
        &["clean", "-fd", "--", "a?/*", ":!a6/c"],
        &["clean", "-fd", "--", "a3", "r2"],
        &["clean", "-ffd", "--", "a3", "r2", "r1"],
        &["clean", "-fdX", "--", "*/"],
        &["clean", "-fd", "--", "b1", "b2", ":!*.o"],
    ] {
        let arks = left(env!("CARGO_BIN_EXE_arks"), args);
        assert_eq!(arks, left("git", args), "{args:?}");
    }
}

/// A repository below a directory that no argument names stays, with all that is beside it.
#[test]
fn a_repository_two_levels_down_stays() {
    let left = |program: &str, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root);
        fs::create_dir_all(root.join("deep/two/r4")).unwrap();
        git(&root, &["init", "-q", "deep/two/r4"]);
        for name in ["deep/f", "deep/two/f", "deep/two/r4/k"] {
            fs::write(root.join(name), "text\n").unwrap();
        }
        run(program, &root, args);
        let there = |name: &&str| root.join(name).exists();
        let names = ["deep/f", "deep/two/f", "deep/two/r4/k", "r1/k"];
        names.into_iter().filter(there).collect::<Vec<_>>()
    };
    let has_git = Command::new("git").arg("--version").output().is_ok();
    let all = &["deep/f", "deep/two/f", "deep/two/r4/k"][..];
    for (args, expected) in [
        (&["clean", "-ffd", "--", ":(glob)*/"][..], all),
        (&["clean", "-ffdx", "--", ":(glob)*/", ":!a1"], all),
        (&["clean", "-ffd", "--", "deep", "r1"], &[]),
    ] {
        assert_eq!(left(env!("CARGO_BIN_EXE_arks"), args), expected, "{args:?}");
        if has_git {
            assert_eq!(left("git", args), expected, "git {args:?}");
        }
    }
}

/// With one `-f` a repository does not count beside a directory that a pattern names: that one
/// stays when no argument names something in it, also with `-X` and an ignored repository.
#[test]
fn a_repository_that_stays_does_not_take_its_neighbours() {
    let left = |program: &str, args: &[&str]| {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        git(root, &["init", "-q", "."]);
        for (name, inner) in [("p", "a"), ("q", "a/c")] {
            fs::create_dir_all(root.join(name).join(inner)).unwrap();
            fs::write(root.join(name).join(inner).join("x"), "x\n").unwrap();
            git(root, &["init", "-q", &format!("{name}/r")]);
        }
        run(program, root, args);
        let there = |name: &&str| root.join(name).exists();
        let names = ["p/a/x", "p/r/.git", "q/a/c/x", "q/r/.git"];
        names.into_iter().filter(there).collect::<Vec<_>>()
    };
    let has_git = Command::new("git").arg("--version").output().is_ok();
    let two = &[":(glob)?/*", ":(glob)?/*/"][..];
    let repository = &[":(glob)?/*", "p/r/", "q/r/"][..];
    let named = &[":(glob)?/*", "p/a", "q/a"][..];
    for (option, paths, expected) in [
        ("-fd", two, &["p/r/.git", "q/a/c/x", "q/r/.git"][..]),
        (
            "-fd",
            repository,
            &["p/a/x", "p/r/.git", "q/a/c/x", "q/r/.git"],
        ),
        ("-fd", named, &["p/r/.git", "q/r/.git"]),
        ("-ffd", repository, &[]),
        (
            "-fdX -e r/",
            &two[..1],
            &["p/a/x", "p/r/.git", "q/a/c/x", "q/r/.git"],
        ),
    ] {
        let mut args = vec!["clean"];
        args.extend(option.split(' ').chain(["--"]).chain(paths.iter().copied()));
        assert_eq!(
            left(env!("CARGO_BIN_EXE_arks"), &args),
            expected,
            "{args:?}"
        );
        if has_git {
            assert_eq!(left("git", &args), expected, "git {args:?}");
        }
    }
}

/// An exclusion before a file does not widen what is looked at (git 2.56.1; 2.43.0 deletes
/// `d/ign` here).
#[test]
fn an_exclusion_that_comes_first_selects_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    for dir in ["b", "d/ign"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for name in ["b/x", "d/a"] {
        fs::write(root.join(name), "text\n").unwrap();
    }
    git(&root, &["add", "b/x", "d/a"]);
    fs::write(root.join(".git/info/exclude"), "ign/\n").unwrap();
    fs::write(root.join("d/ign/k"), "text\n").unwrap();
    let args = &["clean", "-fdX", "--", ":!d", "b/x"];
    let (code, out, err) = told(env!("CARGO_BIN_EXE_arks"), &root, args);
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", ""));
    assert!(root.join("d/ign/k").exists());
}

/// A directory whose name is also a pattern, untracked or in the place of a tracked file.
#[cfg(unix)]
#[test]
fn a_directory_with_the_name_of_a_pattern() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for tracked in [false, true] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root);
        if tracked {
            fs::write(root.join("*.d"), "text\n").unwrap();
            git(&root, &["add", ":(literal)*.d"]);
            fs::remove_file(root.join("*.d")).unwrap();
        }
        fs::create_dir(root.join("*.d")).unwrap();
        fs::write(root.join("*.d/in"), "text\n").unwrap();
        for options in ["-nf", "-nfd", "-nfdx", "-nfdX"] {
            for line in ["*.d", "*.d/", "*.d *n", "*.d :!*n", ":(icase)*.D", "*.d/*"] {
                let mut args = vec!["clean", options, "--"];
                args.extend(line.split_whitespace());
                let arks = told(env!("CARGO_BIN_EXE_arks"), &root, &args);
                assert_eq!(arks, told("git", &root, &args), "{tracked} {args:?}");
            }
        }
    }
}
