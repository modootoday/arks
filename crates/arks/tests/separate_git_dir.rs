//! End-to-end CLI tests: `--separate-git-dir` of `clone` and `init`, also with a place that is
//! taken. What is expected comes from runs of git, which each case repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/git-clone>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("LC_ALL", "C");
    command.output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) {
    let out = run(ARKS, dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// Gives `case` arks, and git where there is one, each with an empty directory.
fn both(case: impl Fn(&str, &Path)) {
    for program in [ARKS, "git"] {
        if program == "git" && Command::new("git").arg("--version").output().is_err() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        case(program, tmp.path());
    }
}

/// The names in a directory; `None` when it is not there.
fn names(dir: PathBuf) -> Option<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    Some(names)
}

fn source(dir: &Path) {
    let source = dir.join("source");
    fs::create_dir(&source).unwrap();
    ok(&source, &["init", "-q", "-b", "main"]);
    fs::write(source.join("f"), "1\n").unwrap();
    ok(&source, &["add", "f"]);
    ok(&source, &["commit", "-q", "-m", "one"]);
}

/// Clones with the option and gives what it said. Nothing may be made.
fn refused(program: &str, dir: &Path, git_dir: &str, more: &[&str]) -> String {
    let option = format!("--separate-git-dir={git_dir}");
    let mut args = vec!["clone", "-q", &option];
    args.extend(more);
    args.extend(["source", "t"]);
    let out = run(program, dir, &args);
    assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {out:?}");
    assert_eq!(names(dir.join("t")), None, "{program} {args:?}");
    String::from_utf8(out.stderr).unwrap().trim().to_string()
}

#[test]
fn a_directory_with_files_is_left_alone() {
    both(|program, dir| {
        source(dir);
        fs::create_dir(dir.join("g")).unwrap();
        fs::write(dir.join("g/mine"), "1").unwrap();
        for more in [&[][..], &["--reference", "none"]] {
            let text = refused(program, dir, "g", more);
            let wanted = "fatal: repository path 'g' already exists and is not an empty directory.";
            assert_eq!(text, wanted, "{program} {more:?}");
            let left = names(dir.join("g"));
            assert_eq!(left, Some(vec!["mine".to_string()]), "{program} {more:?}");
        }
        let text = refused(program, dir, "g/mine", &[]);
        assert!(
            text.contains("'g/mine' already exists"),
            "{program}: {text}"
        );
    });
}

#[test]
fn an_empty_directory_is_left_alone() {
    both(|program, dir| {
        source(dir);
        fs::create_dir(dir.join("g")).unwrap();
        for more in [&[][..], &["--reference", "none"]] {
            let text = refused(program, dir, "g", more);
            assert_eq!(text, "fatal: g already exists", "{program} {more:?}");
            assert_eq!(names(dir.join("g")), Some(vec![]), "{program} {more:?}");
        }
    });
}

#[test]
fn no_directory_is_made_above_it() {
    both(|program, dir| {
        source(dir);
        // Windows takes `x/..` out of the path; see `a_directory_in_or_beside_the_target_is_used`.
        let places: &[&str] = if cfg!(windows) {
            &["x/g"]
        } else {
            &["t/x/../g", "x/g"]
        };
        for git_dir in places {
            let text = refused(program, dir, git_dir, &[]);
            assert!(
                text.starts_with("fatal: Invalid path '"),
                "{program} {git_dir}: {text}"
            );
        }
        assert_eq!(names(dir.join("x")), None, "{program}");
    });
}

#[cfg(unix)]
#[test]
fn a_link_to_a_directory_with_files_is_left_alone() {
    both(|program, dir| {
        source(dir);
        fs::create_dir(dir.join("o")).unwrap();
        fs::write(dir.join("o/mine"), "1").unwrap();
        std::os::unix::fs::symlink("o", dir.join("g")).unwrap();
        for more in [&[][..], &["--reference", "none"]] {
            refused(program, dir, "g", more);
            assert!(dir.join("g").is_symlink(), "{program} {more:?}");
            let left = names(dir.join("o"));
            assert_eq!(left, Some(vec!["mine".to_string()]), "{program} {more:?}");
        }
    });
}

#[test]
fn a_new_directory_is_used() {
    both(|program, dir| {
        source(dir);
        let args = ["clone", "-q", "--separate-git-dir=g", "source", "t"];
        let out = run(program, dir, &args);
        assert!(out.status.success(), "{program}: {out:?}");
        assert!(dir.join("g/HEAD").is_file(), "{program}");
        assert!(dir.join("t/.git").is_file(), "{program}");
    });
}

/// The path that `init` and `clone` write into the `.git` file, and that `init` tells, is the one
/// of git, on Windows `C:/...`, and git finds the repository there.
#[test]
fn the_file_names_the_directory_as_git_does() {
    both(|program, dir| {
        source(dir);
        let top = dir.canonicalize().unwrap().display().to_string();
        let top = match top.strip_prefix(r"\\?\") {
            Some(path) => path.replace('\\', "/"),
            None => top,
        };
        for (target, args) in [
            (
                "t",
                &["clone", "-q", "--separate-git-dir=g", "source", "t"][..],
            ),
            ("n", &["init", "--separate-git-dir=h", "n"]),
        ] {
            let out = run(program, dir, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            let (git_dir, told) = match target {
                "t" => ("g", String::new()),
                _ => (
                    "h",
                    format!("Initialized empty Git repository in {top}/h/\n"),
                ),
            };
            assert_eq!(String::from_utf8(out.stdout).unwrap(), told, "{program}");
            let text = fs::read_to_string(dir.join(target).join(".git")).unwrap();
            assert_eq!(text, format!("gitdir: {top}/{git_dir}\n"), "{program}");
            let git = Command::new("git").arg("--version").output().is_ok();
            for reader in [Some(ARKS), git.then_some("git")].into_iter().flatten() {
                let out = run(reader, &dir.join(target), &["status", "--porcelain"]);
                assert!(out.status.success(), "{program}, {reader}: {out:?}");
            }
        }
    });
}

#[test]
fn a_directory_above_the_target_is_refused() {
    both(|program, dir| {
        source(dir);
        for (git_dir, target) in [("g", "g/t"), ("g", "g/x/t"), ("t", "t")] {
            let option = format!("--separate-git-dir={git_dir}");
            let out = run(program, dir, &["clone", "-q", &option, "source", target]);
            assert_eq!(out.status.code(), Some(128), "{program} {target}: {out:?}");
            let text = String::from_utf8(out.stderr).unwrap();
            let wanted = format!("fatal: {git_dir} already exists\n");
            assert_eq!(text, wanted, "{program} {target}");
            assert!(!dir.join(target).exists(), "{program} {target}");
        }
    });
}

#[test]
fn a_directory_in_or_beside_the_target_is_used() {
    both(|program, dir| {
        source(dir);
        fs::create_dir(dir.join("empty")).unwrap();
        let mut places = vec![
            ("t/g", "t"),
            ("x/t/g", "x/t"),
            ("y/g", "y/t"),
            ("empty/g", "empty"),
            ("z/../h", "z"),
        ];
        if cfg!(windows) {
            places.push(("w/x/../g", "w"));
        }
        for (git_dir, target) in places {
            let option = format!("--separate-git-dir={git_dir}");
            let out = run(program, dir, &["clone", "-q", &option, "source", target]);
            assert!(out.status.success(), "{program} {target}: {out:?}");
            let target = dir.join(target);
            assert!(
                dir.join(git_dir).join("HEAD").is_file(),
                "{program} {git_dir}"
            );
            assert!(target.join(".git").is_file() && target.join("f").is_file());
        }
    });
}
