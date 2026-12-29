//! What the first argument of `reset` names, a revision or a path: git-reset(1) and gitcli(7).
//! Each case runs in a new repository, and with stock git as well where it is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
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
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("spawn")
}

fn ok(root: &Path, args: &[&str]) -> String {
    let out = run(ARKS, root, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {err}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `a.txt`, `b.txt` and `d/c` are edited and staged, `new` is staged, and there are branches
/// `b.txt` and `side`.
fn repository(root: &Path) {
    fs::create_dir_all(root.join("d")).unwrap();
    ok(root, &["init", "-q", "-b", "main", "."]);
    let write = |names: &[&str], text: &str| {
        for name in names {
            fs::write(root.join(name), text).unwrap();
        }
        ok(root, &["add", "."]);
    };
    write(&["a.txt", "b.txt", "d/c"], "one\n");
    ok(root, &["commit", "-q", "-m", "one"]);
    ok(root, &["branch", "b.txt"]);
    ok(root, &["branch", "side"]);
    write(&["a.txt", "b.txt", "d/c", "new"], "edited by hand\n");
}

/// The paths that are not staged any more, or the first line of a refusal, after which
/// everything has to be as it was. The files keep their content either way.
fn unstaged_by(program: &str, dir: &str, args: &[&str]) -> String {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("r");
    repository(&root);
    fs::write(tmp.path().join("side"), "beside\n").unwrap();
    fs::write(tmp.path().join("b.txt"), "beside\n").unwrap();
    let staged = || ok(&root, &["diff", "--cached", "--name-only"]);
    let (before, head) = (staged(), ok(&root, &["rev-parse", "HEAD"]));
    let out = run(program, &root.join(dir), args);
    let after = staged();
    assert_eq!(ok(&root, &["rev-parse", "HEAD"]), head, "{args:?}");
    for name in ["a.txt", "b.txt", "d/c", "new"] {
        let text = fs::read_to_string(root.join(name)).unwrap();
        assert_eq!(text, "edited by hand\n", "{args:?}: {name}");
    }
    if out.status.success() {
        let gone = before.lines().filter(|p| !after.lines().any(|q| q == *p));
        return gone.collect::<Vec<_>>().join(" ");
    }
    assert_eq!(out.status.code(), Some(128), "{args:?}");
    assert_eq!(before, after, "{args:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    let first = err.lines().next().unwrap_or_default();
    first.trim_start_matches("fatal: ").to_string()
}

fn unstaged_in(dir: &str, args: &[&str]) -> String {
    let args = [&["reset", "-q"], args].concat();
    let arks = unstaged_by(ARKS, dir, &args);
    if Command::new("git").arg("--version").output().is_ok() {
        assert_eq!(arks, unstaged_by("git", dir, &args), "git: {args:?}");
    }
    arks
}

fn unstaged(args: &[&str]) -> String {
    unstaged_in("", args)
}

fn ambiguous(arg: &str, what: &str) -> String {
    format!("ambiguous argument '{arg}': {what}")
}

const NEITHER: &str = "unknown revision or path not in the working tree.";

#[test]
fn a_branch_with_the_name_of_a_file_is_refused() {
    let both = ambiguous("b.txt", "both revision and filename");
    assert_eq!(unstaged(&["--hard", "b.txt"]), both);
    assert_eq!(unstaged(&["b.txt"]), both);
    assert_eq!(unstaged(&["--soft", "b.txt"]), both);
    assert_eq!(unstaged(&["--keep", "b.txt"]), both);
    assert_eq!(unstaged(&["b.txt", "a.txt"]), both);
    assert_eq!(unstaged(&["--", "b.txt"]), "b.txt");
    assert_eq!(unstaged(&["b.txt", "--"]), "a.txt b.txt d/c new");
    assert_eq!(unstaged(&["side", "b.txt"]), "b.txt");
}

#[test]
fn an_argument_that_names_nothing_is_refused() {
    for mode in ["--mixed", "--hard"] {
        let neither = |arg| assert_eq!(unstaged(&[mode, arg]), ambiguous(arg, NEITHER));
        neither("nope");
        neither(":!nope");
        neither(":/nope");
    }
    assert_eq!(unstaged(&["nope", "a.txt"]), ambiguous("nope", NEITHER));
    assert_eq!(unstaged_in("d", &["a.txt"]), ambiguous("a.txt", NEITHER));
    // Only the first argument is asked.
    assert_eq!(unstaged(&["a.txt", "nope"]), "a.txt");
    assert_eq!(unstaged(&["--", "nope"]), "");
}

#[test]
fn alone_before_two_dashes_it_has_to_be_a_revision() {
    let tree = "Failed to resolve 'a.txt' as a valid tree.";
    assert_eq!(unstaged(&["a.txt", "--", "b.txt"]), tree);
    let revision = "Failed to resolve 'nope' as a valid revision.";
    assert_eq!(unstaged(&["nope", "--"]), revision);
    assert_eq!(unstaged(&["--hard", "nope", "--"]), revision);
}

#[test]
fn two_arguments_before_two_dashes_are_read_as_without_them() {
    assert_eq!(unstaged(&["a.txt", "b.txt", "--"]), "a.txt b.txt");
    assert_eq!(unstaged(&["a.txt", "nope", "--"]), "a.txt");
    assert_eq!(
        unstaged(&["a.txt", "b.txt", "--", "new"]),
        "a.txt b.txt new"
    );
    assert_eq!(unstaged(&["*.txt", "new", "--"]), "a.txt b.txt new");
    assert_eq!(unstaged(&["side", "a.txt", "--"]), "a.txt");
    assert_eq!(
        unstaged(&["nope", "a.txt", "--"]),
        ambiguous("nope", NEITHER)
    );
    let both = ambiguous("b.txt", "both revision and filename");
    assert_eq!(unstaged(&["b.txt", "a.txt", "--"]), both);
}

/// Started beside the work tree `r`, where files have the names of two branches.
#[test]
fn outside_of_the_work_tree_a_branch_is_taken() {
    let reset = |args: &[&str]| {
        let place = ["--git-dir=r/.git", "--work-tree=r", "reset", "-q"];
        let args = [&place[..], args].concat();
        let arks = unstaged_by(ARKS, "..", &args);
        if Command::new("git").arg("--version").output().is_ok() {
            assert_eq!(arks, unstaged_by("git", "..", &args), "git: {args:?}");
        }
        arks
    };
    assert_eq!(reset(&["side"]), "a.txt b.txt d/c new");
    assert_eq!(reset(&["b.txt"]), "a.txt b.txt d/c new");
    assert_eq!(reset(&["--soft", "side"]), "");
    assert_eq!(reset(&["side", "a.txt"]), "a.txt");
    assert_eq!(reset(&[":/new"]), ambiguous(":/new", NEITHER));
    assert_eq!(reset(&["nope"]), ambiguous("nope", NEITHER));
}

#[test]
fn what_is_only_a_path_or_only_a_revision_is_taken() {
    assert_eq!(unstaged(&["a.txt"]), "a.txt");
    assert_eq!(unstaged(&["*.txt"]), "a.txt b.txt");
    assert_eq!(unstaged_in("d", &[":/new"]), "new");
    assert_eq!(unstaged(&["side"]), "a.txt b.txt d/c new");
    assert_eq!(unstaged(&["HEAD^{tree}", "a.txt"]), "a.txt");
    let paths = "Cannot do hard reset with paths.";
    assert_eq!(unstaged(&["--hard", "a.txt"]), paths);
}
