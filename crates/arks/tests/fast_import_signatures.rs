//! `fast-import`: signed commits and tags, and the numbers of marks.
//! Every expected value is what git 2.56.1 gives for the same stream, without its line on a crash
//! report. The modes that check a signature are not there yet: git ends with 0 there, and the test
//! says how arks refuses them.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import> (`--signed-commits`, `--signed-tags`,
//! "gpgsig", "mark").

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const WHO: &str = "A <a@example.com> 1700000000 +0000";
const PGP: &str = "-----BEGIN PGP SIGNATURE-----\n\nabc\n-----END PGP SIGNATURE-----\n";
const SSH: &str = "-----BEGIN SSH SIGNATURE-----\nU1NI\n-----END SSH SIGNATURE-----\n";
/// [`PGP`] as a header of a commit.
const PGP_HEADER: &str =
    "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n \n";
const SSH_HEADER: &str =
    "gpgsig-sha256 -----BEGIN SSH SIGNATURE-----\n U1NI\n -----END SSH SIGNATURE-----\n \n";

fn arks(dir: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (o.status.code().unwrap(), text(&o.stdout), text(&o.stderr))
}

/// Exit code, messages, and the commit `x` and the tag `t` from the line after the names on.
fn import(options: &[&str], stream: &str) -> (i32, String, String, String) {
    let dir = TempDir::new().unwrap();
    assert_eq!(arks(dir.path(), &["init", "-q"], "").0, 0);
    let args = [&["fast-import", "--quiet"], options].concat();
    let (code, _, err) = arks(dir.path(), &args, stream);
    let after = |name: &str, line: &str| {
        let (_, object, _) = arks(dir.path(), &["cat-file", "-p", name], "");
        let rest = object.split_once(&format!("{line} {WHO}\n"));
        rest.map(|(_, rest)| rest.to_string()).unwrap_or_default()
    };
    let commit = after("refs/heads/x", "committer");
    (code, err, commit, after("refs/tags/t", "tagger"))
}

fn data(text: &str) -> String {
    format!("data {}\n{text}\n", text.len())
}

fn signature(kind: &str, text: &str) -> String {
    format!("gpgsig {kind}\n{}", data(text))
}

/// A commit with these `gpgsig` commands.
fn commit(signatures: &str) -> String {
    format!(
        "commit refs/heads/x\nmark :1\ncommitter {WHO}\n{signatures}{}\n",
        data("m\n")
    )
}

fn tag(message: &str) -> String {
    let message = data(message);
    format!("{}tag t\nfrom :1\ntagger {WHO}\n{message}", commit(""))
}

/// The option on the command line and in the stream does the same.
#[track_caller]
fn both_ways(option: &str, stream: &str, code: i32, err: &str, commit: &str, tag: &str) {
    let expected = (code, err.into(), commit.into(), tag.into());
    assert_eq!(import(&[&format!("--{option}")], stream), expected);
    let stream = format!("option git {option}\n{stream}");
    assert_eq!(import(&[], &stream), expected, "in the stream");
}

#[test]
fn a_commit_keeps_its_signatures() {
    let both = signature("sha256 ssh", SSH) + &signature("sha1 openpgp", PGP);
    let expected = format!("{PGP_HEADER}{SSH_HEADER}\nm\n");
    assert_eq!(
        import(&[], &commit(&both)),
        (0, String::new(), expected, String::new())
    );

    // Line ends stay as they are, and so does a last line without one.
    let lines = signature("sha1 x509", "a\r\nb");
    assert_eq!(import(&[], &commit(&lines)).2, "gpgsig a\r\n b\n\nm\n");

    let twice = signature("sha1 openpgp", PGP) + &signature("sha1 unknown", "x\n");
    let warnings = "warning: 'unknown' signature format in gpgsig\n\
                    warning: multiple SHA-1 signatures found, ignoring additional signature\n";
    let expected = format!("{PGP_HEADER}\nm\n");
    assert_eq!(
        import(&[], &commit(&twice)),
        (0, warnings.into(), expected, String::new())
    );
}

#[test]
fn a_wrong_gpgsig_command_ends_the_import() {
    for (kind, why) in [
        ("md5 openpgp", "unknown git hash algorithm in gpgsig: 'md5'"),
        ("sha1 pgp", "invalid signature format in gpgsig: 'pgp'"),
        (
            "sha1",
            "expected gpgsig format: 'gpgsig <hash-algo> <signature-format>', got 'gpgsig sha1'",
        ),
        (
            "x",
            "expected gpgsig format: 'gpgsig <hash-algo> <signature-format>', got 'gpgsig x'",
        ),
    ] {
        let stream = commit(&signature(kind, PGP));
        let expected = (128, format!("fatal: {why}\n"), String::new(), String::new());
        assert_eq!(import(&[], &stream), expected);
        // Nobody reads the signature that goes.
        assert_eq!(import(&["--signed-commits=strip"], &stream).2, "\nm\n");
    }
}

#[test]
fn signed_commits_says_what_becomes_of_them() {
    let both = commit(&(signature("sha1 openpgp", PGP) + &signature("sha256 ssh", SSH)));
    let kept = format!("{PGP_HEADER}{SSH_HEADER}\nm\n");
    let keeps = "warning: importing a commit signature verbatim\n".repeat(2);
    let strips = "warning: stripping a commit signature\n".repeat(2);
    let refuses = "fatal: encountered signed commit; use --signed-commits=<mode> to handle it\n";
    for (mode, code, err, commit) in [
        ("verbatim", 0, "", kept.as_str()),
        ("ignore", 0, "", &kept),
        ("warn-verbatim", 0, &keeps, &kept),
        ("warn", 0, &keeps, &kept),
        ("strip", 0, "", "\nm\n"),
        ("warn-strip", 0, &strips, "\nm\n"),
        ("abort", 128, refuses, ""),
    ] {
        both_ways(
            &format!("signed-commits={mode}"),
            &both,
            code,
            err,
            commit,
            "",
        );
    }
}

#[test]
fn signed_tags_says_what_becomes_of_them() {
    // The last signature is the one that counts.
    let signed = tag(&format!("text\n{SSH}{PGP}"));
    let kept = format!("\ntext\n{SSH}{PGP}");
    let stripped = format!("\ntext\n{SSH}");
    let refuses = "fatal: encountered signed tag; use --signed-tags=<mode> to handle it\n";
    let keeps = "warning: importing a tag signature verbatim for tag 't'\n";
    let strips = "warning: stripping a tag signature for tag 't'\n";
    for (mode, code, err, commit, tag) in [
        ("verbatim", 0, "", "\nm\n", kept.as_str()),
        ("warn-verbatim", 0, keeps, "\nm\n", &kept),
        ("strip", 0, "", "\nm\n", &stripped),
        ("warn-strip", 0, strips, "\nm\n", &stripped),
        ("abort", 128, refuses, "", ""),
    ] {
        both_ways(
            &format!("signed-tags={mode}"),
            &signed,
            code,
            err,
            commit,
            tag,
        );
    }
    // A signature begins at the start of a line.
    let plain = tag(&format!("text {PGP}"));
    both_ways(
        "signed-tags=abort",
        &plain,
        0,
        "",
        "\nm\n",
        &format!("\ntext {PGP}"),
    );
}

#[test]
fn a_mode_that_is_not_known_or_not_supported_ends_before_the_import() {
    for what in ["commits", "tags"] {
        for mode in ["", "STRIP", "nonsense"] {
            let why = format!("usage: unknown --signed-{what} mode '{mode}'\n");
            both_ways(
                &format!("signed-{what}={mode}"),
                &commit(""),
                129,
                &why,
                "",
                "",
            );
        }
        // git checks the signature with these.
        for mode in [
            "strip-if-invalid",
            "sign-if-invalid=key",
            "abort-if-invalid",
        ] {
            let why = format!("fatal: --signed-{what}={mode} is not supported yet\n");
            both_ways(
                &format!("signed-{what}={mode}"),
                &commit(""),
                128,
                &why,
                "",
                "",
            );
        }
    }
}

#[test]
fn the_command_line_counts_more_than_the_stream() {
    let signed = commit(&signature("sha1 openpgp", PGP));
    let stream = format!("option git signed-commits=abort\n{signed}");
    assert_eq!(import(&["--signed-commits", "strip"], &stream).2, "\nm\n");
}

#[test]
fn a_mark_is_a_number_of_64_bits() {
    // A larger one is the largest, and `:-1` as well.
    for (mark, name) in [
        ("4294967296", "4294967296"),
        ("18446744073709551615", "18446744073709551615"),
        ("18446744073709551616", "18446744073709551615"),
        ("-1", "18446744073709551615"),
    ] {
        let stream = tag("t\n").replace(":1\n", &format!(":{mark}\n"));
        let again = stream.replace(&format!("from :{mark}"), &format!("from :{name}"));
        for stream in [stream, again] {
            let expected = (0, String::new(), "\nm\n".into(), "\nt\n".into());
            assert_eq!(import(&[], &stream), expected);
        }
        let blob = format!("blob\nmark :{mark}\n{}", data("b"));
        let file = format!("{blob}{}M 644 :{name} a\n", commit("").trim_end());
        assert_eq!(import(&[], &file.replace("M 644", "\nM 644")).0, 0);
    }
}

#[test]
fn a_mark_that_is_not_declared_or_no_number_ends_the_import() {
    for (from, why) in [
        (":0", "mark :0 not declared"),
        (":02", "mark :2 not declared"),
        (":1x", "garbage after mark: from :1x"),
        (":x", "no value after ':' in mark: from :x"),
    ] {
        // The mark 0 is taken, but nothing is kept under it.
        let stream = format!("blob\nmark :0\n{}{}", data("b"), tag("t\n"));
        let stream = stream.replace("from :1", &format!("from {from}"));
        let expected = (128, format!("fatal: {why}\n"), String::new(), String::new());
        assert_eq!(import(&[], &stream), expected);
    }
}
