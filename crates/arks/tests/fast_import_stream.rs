//! `fast-import`: which lines a stream may hold, and what the import makes of them.
//! Every expected value is what git 2.43.0 and 2.56.1 give for the same stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const COMMIT: &str = "commit refs/heads/x\ncommitter A <a@example.com> 1700000000 +0000\n\
                      data 1\nm\nM 644 inline f\ndata 1\na\n";

fn arks(dir: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
    (o.status.code().unwrap(), text(&o.stdout), text(&o.stderr))
}

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    assert_eq!(arks(dir.path(), &["init", "-q", "-b", "main"], "").0, 0);
    dir
}

/// The exit code and the message of an import, and whether it wrote the branch `x`.
fn import(options: &[&str], stream: &str) -> (i32, String, bool) {
    let dir = repo();
    let args = [&["fast-import", "--quiet"], options].concat();
    let (code, _, err) = arks(dir.path(), &args, stream);
    let x = arks(
        dir.path(),
        &["rev-parse", "-q", "--verify", "refs/heads/x"],
        "",
    );
    (code, err, x.0 == 0)
}

#[track_caller]
fn taken(stream: &str) {
    assert_eq!(import(&[], stream), (0, String::new(), true), "{stream}");
}

/// The stream ends with 128, says why, and writes no ref.
#[track_caller]
fn refused(stream: &str, why: &str) {
    let (code, err, written) = import(&[], stream);
    assert_eq!((code, written), (128, false), "{stream}\n{err}");
    assert!(err.contains(why), "{stream}\n{err}");
}

#[test]
fn a_feature_that_is_not_known_ends_the_import() {
    for feature in [
        "force",
        "date-format=raw",
        "relative-marks",
        "no-relative-marks",
        "get-mark",
        "cat-blob",
        "ls",
        "notes",
    ] {
        taken(&format!("feature {feature}\n{COMMIT}"));
    }
    taken(&format!("feature done\n{COMMIT}done\n"));
    refused(&format!("feature done\n{COMMIT}"), "stream ends early");
    for feature in [
        "no-such-thing",
        "",
        "done=1",
        "Done",
        "done ",
        "date-format",
        "quiet",
    ] {
        let why = format!("does not support feature {feature}.");
        refused(&format!("feature {feature}\n{COMMIT}"), &why);
    }
    for (feature, named) in [
        ("export-marks=m", "export-marks=m"),
        ("import-marks=m", "import-marks"),
        ("import-marks-if-exists=m", "import-marks-if-exists"),
    ] {
        let why = format!("feature '{named}' forbidden in input");
        refused(&format!("feature {feature}\n{COMMIT}"), &why);
    }
    refused(
        &format!("feature date-format=nonsense\n{COMMIT}"),
        "unknown --date-format argument nonsense",
    );
}

#[test]
fn an_option_for_git_that_is_not_known_ends_the_import() {
    for option in [
        "git quiet",
        "git stats",
        "git allow-unsafe-features",
        "git depth=0x10",
        "git active-branches=5",
        "git big-file-threshold=1k",
        "git max-pack-size=2g",
        // Not for git.
        "hg no-such",
        "quiet",
        "git",
    ] {
        let (code, _, written) = import(&[], &format!("option {option}\n{COMMIT}"));
        assert_eq!((code, written), (0, true), "{option}");
    }
    for option in ["no-such", "force", "quiet=1", "date-format=raw", ""] {
        let why = format!("does not support option: {option}");
        refused(&format!("option git {option}\n{COMMIT}"), why.trim_end());
    }
    for option in [
        "depth=x",
        "depth=",
        "depth=-1",
        "depth=1k",
        "max-pack-size=1.5",
    ] {
        let name = option.split('=').next().unwrap();
        let why = format!("--{name}: argument must be a non-negative integer");
        refused(&format!("option git {option}\n{COMMIT}"), &why);
    }
    refused(
        &format!("option git depth=8192\n{COMMIT}"),
        "--depth cannot exceed 8191",
    );
}

#[test]
fn features_and_options_come_first() {
    taken(&format!(
        "option git quiet\nfeature force\noption hg x\nfeature notes\n{COMMIT}"
    ));
    for before in [
        "# c\n",
        "progress p\n",
        "blob\ndata 1\na\n",
        "reset refs/heads/z\n",
    ] {
        for name in ["force", "no-such"] {
            let why = format!("got feature command '{name}' after data command");
            refused(&format!("{before}feature {name}\n{COMMIT}"), &why);
        }
        let why = "got option command 'quiet' after data command";
        refused(&format!("{before}option git quiet\n{COMMIT}"), why);
    }
    taken(&format!("{COMMIT}option hg x\n"));
    // What an earlier checkpoint wrote stays.
    let stream = format!("{COMMIT}checkpoint\nfeature force\n");
    let (code, _, written) = import(&[], &stream);
    assert_eq!((code, written), (128, true));
}

#[test]
fn the_command_line_counts_more_than_a_feature() {
    let stream = format!("feature date-format=now\n{COMMIT}");
    assert_eq!(import(&["--date-format=raw"], &stream).0, 0);
    assert_eq!(
        import(&["--date-format=now", "--date-format=raw"], COMMIT).0,
        0
    );
    assert_eq!(import(&["--date-format=now"], COMMIT).0, 128);
    assert_eq!(import(&["--depth=5", "--max-pack-size=1m"], COMMIT).0, 0);
    assert_eq!(import(&["--depth=x"], COMMIT).0, 128);
    for wrong in ["--no-such", "-q", "extra", "--date-format"] {
        let (code, _, written) = import(&[wrong], COMMIT);
        assert_eq!((code, written), (129, false), "{wrong}");
    }
}
