//! Where `commit -s`, `cherry-pick -x` and `cherry-pick -s` put their line.
//!
//! Cite: <https://git-scm.com/docs/git-commit> (`--signoff`),
//! <https://git-scm.com/docs/git-cherry-pick> (`-x`) and
//! <https://git-scm.com/docs/git-interpret-trailers> (what a block of trailers is). Every message
//! was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

const LINE: &str = "Signed-off-by: O <o@example.com>";

fn arks(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "O")
            .env(format!("GIT_{who}_EMAIL"), "o@example.com")
            .env(format!("GIT_{who}_DATE"), "1000000000 +0000");
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    arks(dir.path(), &["init", "-q", "-b", "main"]);
    fs::write(dir.path().join("f"), "0\n").unwrap();
    arks(dir.path(), &["add", "f"]);
    arks(dir.path(), &["commit", "-qm", "0"]);
    dir
}

fn message(dir: &Path) -> String {
    arks(dir, &["log", "-1", "--format=%B"])
}

#[test]
fn signoff_opens_a_block_or_joins_one() {
    let dir = repository();
    let signed = |body: &str| {
        let text = format!("s\n\n{body}");
        arks(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-s", "-m", &text],
        );
        let all = message(dir.path());
        all.trim_end().strip_prefix("s\n\n").unwrap().to_string()
    };
    for (body, after) in [
        ("only text", format!("only text\n\n{LINE}")),
        ("Acked-by: A <a@x>", format!("Acked-by: A <a@x>\n{LINE}")),
        (
            "text\nAcked-by: A <a@x>",
            format!("text\nAcked-by: A <a@x>\n\n{LINE}"),
        ),
        (LINE, LINE.to_string()),
        (&format!("text\n{LINE}"), format!("text\n{LINE}")),
        (
            &format!("t1\nt2\nt3\nt4\n{LINE}"),
            format!("t1\nt2\nt3\nt4\n{LINE}\n\n{LINE}"),
        ),
    ] {
        assert_eq!(signed(body), after, "{body:?}");
    }
}

#[test]
fn a_pick_adds_its_lines_to_the_block() {
    let dir = repository();
    let at = dir.path();
    arks(at, &["checkout", "-q", "-b", "src"]);
    fs::write(at.join("f"), "1\n").unwrap();
    arks(at, &["commit", "-qam", "s\n\nAcked-by: A <a@x>"]);
    let source = arks(at, &["rev-parse", "src"]);
    arks(at, &["checkout", "-q", "main"]);
    arks(at, &["cherry-pick", "-x", "-s", "src"]);
    let from = format!("(cherry picked from commit {})", source.trim());
    let block = format!("Acked-by: A <a@x>\n{from}\n{LINE}");
    assert_eq!(message(at).trim_end(), format!("s\n\n{block}"));
}

/// Behind a comment line at the end of the message for these; `commit` puts it before.
#[test]
fn a_comment_line_at_the_end_stays_where_it_is() {
    let dir = repository();
    let at = dir.path();
    let verbatim = ["commit", "-q", "--cleanup=verbatim", "--allow-empty"];
    let commit = |args: &[&str]| arks(at, &[&verbatim[..], args].concat());
    commit(&["-s", "-m", "s\n\ntext\n#x\n"]);
    let before = format!("s\n\ntext\n\n{LINE}\n#x\n\n");
    assert_eq!(message(at), before);

    fs::write(at.join("f"), "1\n").unwrap();
    commit(&["-a", "-m", "s\n\ntext\n#x\n"]);
    let behind = format!("text\n#x\n\n{LINE}\n");
    let mail = arks(at, &["format-patch", "-1", "-s", "--stdout"]);
    assert!(mail.contains(&format!("\n\n{behind}---\n")), "{mail}");
    let mail = arks(at, &["format-patch", "-1", "--stdout"]);
    fs::write(at.join("m"), mail).unwrap();
    arks(at, &["rebase", "-q", "--signoff", "HEAD^"]);
    assert_eq!(message(at), format!("s\n\n{behind}\n"));
    arks(at, &["reset", "-q", "--hard", "HEAD^"]);
    arks(at, &["am", "-q", "-s", "m"]);
    assert_eq!(message(at), format!("s\n\n{behind}\n"));
}

/// `-m` with `--cleanup=verbatim`: the line ends are those of the texts, and none is doubled.
#[test]
fn texts_of_m_keep_their_line_ends() {
    let dir = repository();
    let at = dir.path();
    let rows: [(&[&str], &str); 8] = [
        (&["-m", "a"], "a\n"),
        (&["-m", "a\n"], "a\n"),
        (&["-m", "a\n\n"], "a\n\n"),
        (&["-m", "a\n", "-m", "b"], "a\n\nb\n"),
        (&["-m", "a\n\n", "-m", "b\n"], "a\n\n\nb\n"),
        (&["-m", "", "-m", "b"], "b\n"),
        (&["-m", "b", "-m", ""], "b\n\n"),
        (&["--fixup", "@", "-m", "a\n"], "fixup! b\n\na\n"),
    ];
    for (args, want) in rows {
        let verbatim = ["commit", "-q", "--cleanup=verbatim", "--allow-empty"];
        arks(at, &[&verbatim[..], args].concat());
        // `log` ends the message with a line end of its own.
        assert_eq!(message(at), format!("{want}\n"), "{args:?}");
    }
}

/// A blank line at the end stands between the message and the sign-off, and a message that is
/// signed already keeps a last line without an end.
#[test]
fn blank_lines_at_the_end_are_not_doubled() {
    let dir = repository();
    let at = dir.path();
    let write = |text: &str| {
        fs::write(at.join("m"), text).unwrap();
        [
            "commit",
            "-q",
            "--allow-empty",
            "--cleanup=verbatim",
            "-F",
            "m",
        ]
    };
    arks(
        at,
        &[&write(&format!("s\n\n{LINE}\n#x"))[..], &["-s"]].concat(),
    );
    assert_eq!(message(at), format!("s\n\n{LINE}\n#x\n"));

    fs::write(at.join("f"), "1\n").unwrap();
    arks(at, &["add", "f"]);
    arks(at, &write("s\n\ntext\n\n#x\n\n"));
    let signed = [
        "rebase",
        "-q",
        "--signoff",
        "--force-rebase",
        "--apply",
        "@^",
    ];
    arks(at, &signed);
    assert_eq!(message(at), format!("s\n\ntext\n\n#x\n\n{LINE}\n\n"));
}

/// A message that ends with the sign-off gets a last line end, in a commit and in a mail.
#[test]
fn a_message_that_is_signed_already_ends_its_last_line() {
    for behind in ["", "\n", "\n#x"] {
        let dir = repository();
        let at = dir.path();
        fs::write(at.join("m"), format!("s\n\ntext\n\n{LINE}{behind}")).unwrap();
        fs::write(at.join("f"), "1\n").unwrap();
        arks(at, &["add", "f"]);
        arks(at, &["commit", "-q", "--cleanup=verbatim", "-F", "m"]);
        let (last, end) = match behind {
            "\n#x" => ("#x\n", behind),
            _ => ("", "\n"),
        };
        let mail = arks(at, &["format-patch", "-s", "-1", "--stdout"]);
        let text = format!("s\n\ntext\n\n{LINE}\n{last}");
        assert!(mail.contains(&format!("{text}---\n")), "{behind:?}: {mail}");

        let amend = [
            "commit",
            "-q",
            "--amend",
            "-s",
            "--no-edit",
            "--cleanup=verbatim",
        ];
        arks(at, &amend);
        assert_eq!(message(at), format!("s\n\ntext\n\n{LINE}{end}\n"));

        fs::write(at.join("mail"), mail).unwrap();
        arks(at, &["reset", "-q", "--hard", "@^"]);
        arks(at, &["am", "-q", "mail"]);
        assert_eq!(message(at), format!("{text}\n"));
    }
}
