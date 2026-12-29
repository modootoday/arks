//! `commit --cleanup=scissors` with an editor: the notes for the user stand below the line with the
//! scissors, and the message ends above it, as with stock Git.
//! Cite: <https://git-scm.com/docs/git-commit>, `--cleanup`.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const STOCK_GIT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

/// Keeps what the editor got in `.git/seen`.
const LOOK: &str = "look() { cat \"$1\" >.git/seen; }; look";
/// The same, and writes two lines above it.
const WRITE: &str = "write() { cat \"$1\" >.git/seen; \
                     { echo subject; echo '# kept'; cat .git/seen; } >\"$1\"; }; write";

fn run(program: &str, dir: &Path, editor: &str, args: &[&str]) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "ARKS_EDITOR"] {
        command.env_remove(name);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", editor)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", STOCK_GIT)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    let code = out.status.code().unwrap_or(-1);
    (code, String::from_utf8_lossy(&said).into_owned())
}

/// Exit code and message of the last commit after `args`, and the first lines of the notes.
fn after(program: &str, editor: &str, args: &[&str]) -> (i32, String, Vec<String>) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let git = |args: &[&str]| {
        let (code, said) = run("git", dir, ":", args);
        assert_eq!(code, 0, "git {args:?}: {said}");
        said
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    fs::write(dir.join("a"), "a\n").unwrap();
    git(&["add", "a"]);
    fs::write(dir.join(".git/template"), "from here\n# too\n").unwrap();
    let (code, _) = run(program, dir, editor, args);
    let seen = fs::read_to_string(dir.join(".git/seen")).unwrap_or_default();
    let notes = seen.lines().skip_while(|line| !line.contains(">8"));
    let notes = notes.take(3).map(str::to_string).collect();
    (code, git(&["log", "-1", "--format=%B"]), notes)
}

#[test]
fn the_notes_are_no_part_of_the_message() {
    for (editor, args, code, message) in [
        (WRITE, &["commit", "-q"][..], 0, "subject\n# kept\n\n"),
        (
            WRITE,
            &["commit", "-q", "-e", "-m", "x"],
            0,
            "subject\n# kept\nx\n\n",
        ),
        (
            WRITE,
            &["commit", "-q", "--amend"],
            0,
            "subject\n# kept\nbase\n\n",
        ),
        (LOOK, &["commit", "-q", "-e", "-m", "x"], 0, "x\n\n"),
        // Nothing was written, and a template was left as it is.
        (LOOK, &["commit", "-q"], 1, "base\n\n"),
        (
            LOOK,
            &["commit", "-q", "-t", ".git/template"],
            1,
            "base\n\n",
        ),
        (":", &["commit", "-q", "-e", "-m", "x"], 0, "x\n\n"),
        (":", &["commit", "-q"], 1, "base\n\n"),
    ] {
        for args in [
            [args, &["--cleanup=scissors"]].concat(),
            [&["-c", "commit.cleanup=scissors"], args].concat(),
        ] {
            let arks = after(env!("CARGO_BIN_EXE_arks"), editor, &args);
            assert_eq!(arks, after("git", editor, &args), "{args:?} with {editor}");
            assert_eq!(
                (arks.0, &*arks.1),
                (code, message),
                "{args:?} with {editor}"
            );
            assert_eq!(arks.2.len(), if editor == ":" { 0 } else { 3 }, "{args:?}");
        }
    }
}
