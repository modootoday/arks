//! What `stripspace`, `commit` and `tag` make of blanks at the end of a line, against stock git.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str], input: &[u8]) -> (Option<i32>, String) {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The program may end without reading its input.
    let _ = child.stdin.take().unwrap().write_all(input);
    let out = child.wait_with_output().unwrap();
    (out.status.code(), out.stdout.escape_ascii().to_string())
}

fn repository() -> Option<tempfile::TempDir> {
    Command::new("git").arg("--version").output().ok()?;
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(run("git", dir.path(), &["init", "-q"], b"").0, Some(0));
    Some(dir)
}

#[test]
fn stripspace_takes_any_bytes_as_git_does() {
    let Some(dir) = repository() else { return };
    let texts: &[&[u8]] = &[
        b"",
        b"\n",
        b"a",
        b"\ta\n b\n\n\nc",
        b"#x\na\n;y\n#\n",
        b"a \t\r\r\n\r\nb",
        "a\u{3000}\n\u{a0}\n".as_bytes(),
        b"\xe9 \n\x0b\n",
        b"a\x0c\n\n\n",
        b" #x\n",
        b"\r\n#a\r\n",
    ];
    let mut wrong = Vec::new();
    for text in texts {
        for sign in ["#", ";"] {
            let sign = format!("core.commentChar={sign}");
            for option in [None, Some("-s"), Some("-c")] {
                let args: Vec<&str> = ["-c", &sign, "stripspace"]
                    .into_iter()
                    .chain(option)
                    .collect();
                let git = run("git", dir.path(), &args, text);
                let arks = run(ARKS, dir.path(), &args, text);
                if git != arks {
                    let text = text.escape_ascii();
                    wrong.push(format!("{text} {args:?}: git {git:?}, arks {arks:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_message_keeps_the_blanks_that_git_keeps() {
    let Some(dir) = repository() else { return };
    let texts = [
        "a\u{3000}\n",
        "a\n\u{a0}\n\nb\n",
        "a\u{b}\n",
        "a\u{c} \nb\n",
        "a\r\r\n\nb \t\n",
    ];
    let mut wrong = Vec::new();
    for text in texts {
        let seen = ["git", ARKS].map(|program| {
            let commit = ["commit", "-q", "--allow-empty", "-F", "-"];
            let ended = run(program, dir.path(), &commit, text.as_bytes()).0;
            let tagged = ["tag", "-f", "-F", "-", "t"];
            let tag = run(program, dir.path(), &tagged, text.as_bytes()).0;
            let body = |name| {
                let args = ["cat-file", "-p", name];
                let (_, object) = run("git", dir.path(), &args, b"");
                object
                    .split_once("\\n\\n")
                    .map(|(_, body)| body.to_string())
            };
            (ended, body("HEAD"), tag, body("t"))
        });
        if seen[0] != seen[1] {
            wrong.push(format!("{text:?}: git {:?}, arks {:?}", seen[0], seen[1]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
