//! Which files `rm` removes: gitglossary(7) "pathspec" and the `--*-pathspecs` options of
//! git(1). Each case runs in a new repository, and with stock git as well where it is
//! installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const VARIABLES: [&str; 4] = [
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

fn run(program: &str, dir: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        cmd.env_remove(name);
    }
    for name in VARIABLES {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Pathspec Tester")
        .env("GIT_AUTHOR_EMAIL", "pathspec@example.com")
        .env("GIT_COMMITTER_NAME", "Pathspec Tester")
        .env("GIT_COMMITTER_EMAIL", "pathspec@example.com")
        .envs(env.iter().copied())
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, &[], args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

const FILES: [&str; 6] = ["Up.log", "[ab].txt", "a.txt", "b.txt", "d/c.txt", "d/e/f"];

fn repository(root: &Path) {
    fs::create_dir_all(root.join("d/e")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    for name in FILES {
        fs::write(root.join(name), "one\n").unwrap();
    }
    fs::write(root.join(".git/info/attributes"), "d/* mine\n").unwrap();
    ok(root, &["add", "."]);
    ok(root, &["commit", "-q", "-m", "one"]);
}

struct Case<'a> {
    dir: &'a str,
    env: &'a [(&'a str, &'a str)],
    args: &'a [&'a str],
}

/// Run a case and give the removed files, or the message of a refusal, after which every
/// file has to be there. Stock git has to do the same.
fn removed(case: &Case<'_>) -> String {
    let arks = removed_by(ARKS, case);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(arks, removed_by("git", case), "git: {:?}", case.args);
    }
    arks
}

fn removed_by(program: &str, case: &Case<'_>) -> String {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let out = run(program, &root.join(case.dir), case.env, case.args);
    let missing: Vec<&str> = FILES
        .into_iter()
        .filter(|name| !root.join(name).exists())
        .collect();
    let tracked = ok(&root, &["ls-files"]);
    let tracked: Vec<&str> = tracked.lines().collect();
    for name in FILES {
        assert_eq!(tracked.contains(&name), !missing.contains(&name), "{name}");
    }
    if out.status.success() {
        return missing.join(" ");
    }
    assert_eq!(out.status.code(), Some(128), "{:?}", case.args);
    assert!(missing.is_empty(), "{:?} removed {missing:?}", case.args);
    let err = String::from_utf8_lossy(&out.stderr);
    err.trim_end().replace("fatal: ", "")
}

fn rm(args: &[&str]) -> String {
    removed(&Case {
        dir: "",
        env: &[],
        args,
    })
}

#[test]
fn a_pattern_for_directories_removes_no_file() {
    let message = "pathspec '*/' did not match any files";
    assert_eq!(rm(&["rm", "-r", "-q", "*/"]), message);
    assert_eq!(rm(&["rm", "-rf", "-q", "*/"]), message);
    assert_eq!(rm(&["rm", "-r", "-q", "a.txt", "*/"]), message);
    assert_eq!(rm(&["rm", "-r", "-q", "--ignore-unmatch", "*/"]), "");
}

#[test]
fn an_uncommitted_edit_survives_a_pattern_for_directories() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    fs::write(root.join("a.txt"), "edited\n").unwrap();
    let out = run(ARKS, &root, &[], &["rm", "-rf", "*/"]);
    assert_eq!(out.status.code(), Some(128));
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "edited\n");
}

#[test]
fn the_global_options_hold() {
    let all = "[ab].txt a.txt b.txt";
    assert_eq!(rm(&["rm", "-q", "[ab]*.txt"]), "a.txt b.txt");
    assert_eq!(rm(&["rm", "-q", "*.txt"]), format!("{all} d/c.txt"));
    let cases = [
        (
            "--literal-pathspecs",
            "GIT_LITERAL_PATHSPECS",
            "[ab].txt",
            "[ab].txt",
        ),
        (
            "--noglob-pathspecs",
            "GIT_NOGLOB_PATHSPECS",
            "[ab].txt",
            "[ab].txt",
        ),
        ("--glob-pathspecs", "GIT_GLOB_PATHSPECS", "*.txt", all),
        (
            "--icase-pathspecs",
            "GIT_ICASE_PATHSPECS",
            "UP.LOG",
            "Up.log",
        ),
    ];
    for (option, variable, arg, want) in cases {
        assert_eq!(rm(&[option, "rm", "-q", arg]), want);
        for (value, want) in [
            ("1", Some(want)),
            ("true", Some(want)),
            ("0", None),
            ("", None),
        ] {
            let args = ["rm", "-q", arg];
            let case = |env| Case {
                dir: "",
                env,
                args: &args,
            };
            let env = [(variable, value)];
            match want {
                Some(want) => assert_eq!(removed(&case(&env)), want, "{variable}={value}"),
                // Without git: 2.43.0 stops at the file `[ab].txt`, 2.56.1 does not.
                None => assert_eq!(
                    removed_by(ARKS, &case(&env)),
                    removed_by(ARKS, &case(&[])),
                    "{variable}={value}"
                ),
            }
        }
    }
    assert_eq!(
        rm(&["--literal-pathspecs", "rm", "-q", "?.txt"]),
        "pathspec '?.txt' did not match any files"
    );
}

#[test]
fn global_options_that_cannot_be_read() {
    assert_eq!(
        rm(&["--glob-pathspecs", "--noglob-pathspecs", "rm", "a.txt"]),
        "global 'glob' and 'noglob' pathspec settings are incompatible"
    );
    assert_eq!(
        rm(&["--literal-pathspecs", "--icase-pathspecs", "rm", "a.txt"]),
        "global 'literal' pathspec setting is incompatible with all other global pathspec settings"
    );
    let bogus = removed(&Case {
        dir: "",
        env: &[("GIT_LITERAL_PATHSPECS", "maybe")],
        args: &["rm", "a.txt"],
    });
    assert_eq!(
        bogus,
        "bad boolean environment value 'maybe' for 'GIT_LITERAL_PATHSPECS'"
    );
}

#[test]
fn magic() {
    assert_eq!(rm(&["rm", "-q", ":(glob)*.txt", ":!b*"]), "[ab].txt a.txt");
    assert_eq!(rm(&["rm", "-q", "-r", ":!*.txt"]), "Up.log d/e/f");
    assert_eq!(rm(&["rm", "-q", ":(icase)UP*"]), "Up.log");
    assert_eq!(rm(&["rm", "-q", "-r", ":(top,attr:mine)"]), "d/c.txt");
    assert_eq!(rm(&["rm", "-q", "a.txt", ":(exclude)a.txt"]), "");
    assert_eq!(
        rm(&["rm", "-q", ":(nope)a.txt"]),
        "Invalid pathspec magic 'nope' in ':(nope)a.txt'"
    );
}

#[test]
fn a_directory_needs_r() {
    assert_eq!(rm(&["rm", "d"]), "not removing 'd' recursively without -r");
    assert_eq!(
        rm(&["rm", ":!a.txt"]),
        "not removing '.' recursively without -r"
    );
    assert_eq!(rm(&["rm", "-q", "d/*"]), "d/c.txt d/e/f");
    assert_eq!(rm(&["rm", "-q", "-r", "d", ":!d/e"]), "d/c.txt");
}

#[test]
fn in_a_subdirectory() {
    let rm = |args: &[&str]| {
        removed(&Case {
            dir: "d",
            env: &[],
            args,
        })
    };
    assert_eq!(rm(&["rm", "-q", "*.txt"]), "d/c.txt");
    assert_eq!(rm(&["rm", "-q", "-r", "."]), "d/c.txt d/e/f");
    assert_eq!(rm(&["rm", "-q", "-r", ":!e"]), "d/c.txt");
    assert_eq!(rm(&["rm", "-q", "../a.txt", ":/b.txt"]), "a.txt b.txt");
}

#[test]
fn a_file_of_pathspecs_has_magic_too() {
    let tmp = TempDir::new().unwrap();
    let list = tmp.path().join("list");
    fs::write(&list, "*.txt\n:!a.txt\n\"d\"\n").unwrap();
    let option = format!("--pathspec-from-file={}", list.display());
    assert_eq!(
        rm(&["rm", "-q", "-r", &option]),
        "[ab].txt b.txt d/c.txt d/e/f"
    );
    fs::write(&list, "[ab].txt\n").unwrap();
    assert_eq!(
        rm(&["--literal-pathspecs", "rm", "-q", &option]),
        "[ab].txt"
    );
}

/// git(1): an option is "equivalent to setting" its variable, which a hook inherits.
#[cfg(unix)]
#[test]
fn a_hook_gets_the_options() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    let hook = root.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(
        &hook,
        "#!/bin/sh\necho \"$GIT_LITERAL_PATHSPECS $GIT_ICASE_PATHSPECS\" >>\"${GIT_DIR:-.git}/seen\"\n",
    )
    .unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    let commit = ["commit", "-q", "--allow-empty", "-m", "two"];
    ok(&root, &[&["--literal-pathspecs"][..], &commit].concat());
    ok(&root, &commit);
    let seen = fs::read_to_string(root.join(".git/seen")).unwrap();
    assert_eq!(seen, "1 \n \n");
}

/// gitattributes(5): a `.gitattributes` file missing from the work tree is read from the
/// index, so what it excludes is not removed.
#[test]
fn attributes_come_from_the_index_when_the_file_is_missing() {
    for program in ["git", ARKS] {
        if Command::new(program).arg("--version").output().is_err() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root);
        fs::write(root.join(".gitattributes"), "a.* keep\n").unwrap();
        fs::write(root.join("d/.gitattributes"), "c.* keep\n").unwrap();
        ok(&root, &["add", "."]);
        ok(&root, &["commit", "-q", "-m", "two"]);
        fs::remove_file(root.join(".gitattributes")).unwrap();
        fs::remove_file(root.join("d/.gitattributes")).unwrap();
        let out = run(
            program,
            &root,
            &[],
            &["rm", "-q", "-r", ".", ":(exclude,attr:keep)"],
        );
        assert!(out.status.success(), "{program}");
        assert_eq!(ok(&root, &["ls-files"]), "a.txt\nd/c.txt\n", "{program}");
        assert!(root.join("a.txt").exists() && root.join("d/c.txt").exists());
    }
}

/// Every match of a wildcard counts, also when there is a file with the name of the argument.
/// As git 2.56.1; 2.43.0 stops at that file. So this has fixed values.
#[cfg(unix)]
#[test]
fn a_file_with_the_name_of_a_wildcard() {
    let files = ["s!r", "s*r", "sar", "sbr"];
    for (args, stay) in [
        (&["s*r"][..], &[][..]),
        (&["s*", "a.txt", ":!s*r"], &files),
        (&["s*r", ":(exclude,literal)s*r"], &["s*r"]),
    ] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("r");
        repository(&root);
        for name in files {
            fs::write(root.join(name), "one\n").unwrap();
        }
        ok(&root, &["add", "."]);
        ok(&root, &["commit", "-q", "-m", "two"]);
        ok(&root, &[&["rm", "-q"], args].concat());
        let left = files.iter().filter(|name| root.join(name).exists());
        assert!(left.eq(stay), "{args:?}");
    }
}
