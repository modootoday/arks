//! `apply --whitespace=fix` and old lines that differ from the file in whitespace errors only.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--whitespace`). Every code and every file was
//! measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// `apply` with `options` on the file `f`: the code, the file after it and the last line of
/// what it says.
fn applied(dir: &Path, options: &str, file: &str, hunks: &str) -> (Option<i32>, String, String) {
    fs::write(dir.join("f"), file).unwrap();
    fs::write(dir.join("p"), format!("--- a/f\n+++ b/f\n{hunks}")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(options.split(' '))
        .arg("p")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .output()
        .unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    let last = text.lines().last().unwrap_or_default().to_string();
    let file = fs::read_to_string(dir.join("f")).unwrap();
    (out.status.code(), file, last)
}

fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let init = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir.path())
        .args(["init", "-q"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .status()
        .unwrap();
    assert!(init.success());
    dir
}

/// Each file with a patch and what `--whitespace=fix` makes of it; `None` where git refuses.
fn check(options: &str, table: &[(&str, &str, Option<&str>)]) {
    let dir = repository();
    for (file, hunks, expected) in table {
        let (code, left, text) = applied(dir.path(), options, file, hunks);
        let code_of = if expected.is_some() { 0 } else { 1 };
        assert_eq!(code, Some(code_of), "{file:?} {hunks:?}: {text}");
        assert_eq!(left, expected.unwrap_or(file), "{file:?} {hunks:?}");
    }
}

const FIX: &str = "apply --whitespace=fix";

#[test]
fn a_context_with_other_whitespace_errors_fits() {
    let table = [
        (
            "a\nb\nc\n",
            "@@ -1,3 +1,4 @@\n a\n b \n+x\n c\n",
            Some("a\nb\nx\nc\n"),
        ),
        (
            "a\nb  \nc\n",
            "@@ -1,3 +1,4 @@\n a\n b\n+x\n c\n",
            Some("a\nb\nx\nc\n"),
        ),
        // The same line stays as it is.
        (
            "a\nb \nc\n",
            "@@ -1,3 +1,4 @@\n a\n b \n+x\n c\n",
            Some("a\nb \nx\nc\n"),
        ),
        (
            "a \nb \nc\n",
            "@@ -1,3 +1,4 @@\n a \n b\n+x\n c\n",
            Some("a\nb\nx\nc\n"),
        ),
        (
            "a\nb \nc \n",
            "@@ -1,3 +1,2 @@\n a\n-b\n c\n",
            Some("a\nc\n"),
        ),
        (
            "a\n\tb\nc\n",
            "@@ -1,3 +1,4 @@\n a\n  \tb\n+x\n c\n",
            Some("a\n\tb\nx\nc\n"),
        ),
        (
            "a\n        b\nc\n",
            "@@ -1,3 +1,4 @@\n a\n \tb\n+x\n c\n",
            None,
        ),
        ("a\nb c\nc\n", "@@ -1,3 +1,4 @@\n a\n b  c\n+x\n c\n", None),
        ("a\nb\x0c\nc\n", "@@ -1,3 +1,4 @@\n a\n b\n+x\n c\n", None),
        // The place that is near goes before the one that is the same.
        (
            "9\na\nb \nc\n8\n7\na\nb\nc\n9\n",
            "@@ -4,3 +4,4 @@\n a\n b\n+x\n c\n",
            Some("9\na\nb\nx\nc\n8\n7\na\nb\nc\n9\n"),
        ),
    ];
    check(FIX, &table);
    check("-c apply.whitespace=fix apply", &table);
    let refused = [("a\nb  \nc\n", "@@ -1,3 +1,4 @@\n a\n b\n+x\n c\n", None)];
    for options in [
        "apply",
        "apply --whitespace=nowarn",
        "-c core.whitespace=-trailing-space apply --whitespace=fix",
        "apply --whitespace=fix --ignore-whitespace",
    ] {
        check(options, &refused);
    }
}

#[test]
fn blank_lines_of_a_hunk_fit_after_the_end() {
    check(
        FIX,
        &[
            ("a\n", "@@ -1,2 +1,3 @@\n a\n \n+x\n", Some("a\n\nx\n")),
            ("a\n", "@@ -1,2 +1,3 @@\n a\n   \n+x\n", Some("a\n\nx\n")),
            (
                "a\nb\n",
                "@@ -1,4 +1,4 @@\n a\n-b\n+x\n \n-\n+y\n",
                Some("a\nx\n\ny\n"),
            ),
            (
                "a\nb\n",
                "@@ -1,3 +1,4 @@\n a\n b\n \n+\n",
                Some("a\nb\n\n"),
            ),
            ("a\n", "@@ -1,2 +1,3 @@\n a\n b\n+x\n", None),
            // Only blank lines of the hunk are in the file.
            ("a\n\n", "@@ -2,2 +2,3 @@\n \n \n+x\n", None),
            ("", "@@ -1,1 +1,2 @@\n \n+x\n", None),
            ("a", "@@ -1,2 +1,3 @@\n a\n \n+x\n", None),
        ],
    );
    let hunk = [("a\n", "@@ -1,2 +1,3 @@\n a\n \n+x\n", None)];
    check("apply", &hunk);
    check(
        "-c core.whitespace=-blank-at-eof apply --whitespace=fix",
        &hunk,
    );
}

#[test]
fn a_patch_with_carriage_returns_keeps_them() {
    check(
        FIX,
        &[
            (
                "a\r\nb\r\n",
                "@@ -1,2 +1,3 @@\n a\r\n+x \r\n b\r\n",
                Some("a\r\nx\r\nb\r\n"),
            ),
            (
                "a\nb\n",
                "@@ -1,2 +1,3 @@\n a\n+x\r\n b\n",
                Some("a\nx\nb\n"),
            ),
            (
                "a\nb\r\nc\n",
                "@@ -1,3 +1,4 @@\n a\n b\n+x\n c\n",
                Some("a\nb\nx\nc\n"),
            ),
            ("a\nb\nc\n", "@@ -1,3 +1,4 @@\n a\n b\r\n+x\n c\n", None),
        ],
    );
    let hunk = "@@ -1,2 +1,3 @@\n a\r\n+x\r\n b\r\n";
    let dir = repository();
    let after = applied(dir.path(), "apply --whitespace=error", "a\r\nb\r\n", hunk);
    assert_eq!(after, (Some(0), "a\r\nx\r\nb\r\n".into(), String::new()));
}

#[test]
fn an_error_in_the_context_is_named() {
    let dir = repository();
    let said = |hunks: &str| applied(dir.path(), FIX, "a\nb\nc\n", hunks).2;
    let added = "warning: 1 line adds whitespace errors.";
    let fixed = "warning: 1 line applied after fixing whitespace errors.";
    assert_eq!(said("@@ -1,3 +1,4 @@\n a\n b \n+x\n c\n"), added);
    assert_eq!(said("@@ -1,3 +1,4 @@\n a\n b \n+x \n c\n"), fixed);
    assert_eq!(said("@@ -1,3 +1,4 @@\n a\n b\n+x\r\n c\n"), added);
    assert_eq!(said("@@ -1,3 +1,3 @@\n a\n-b \n+x\n c\n"), "");
}

#[test]
fn a_rejected_hunk_keeps_its_errors() {
    let dir = repository();
    let options = "apply --whitespace=fix --reject";
    let hunk = "@@ -1,2 +1,3 @@\n a\n+x \n Q\n";
    let (code, file, _) = applied(dir.path(), options, "a\nb\n", hunk);
    assert_eq!((code, file.as_str()), (Some(1), "a\nb\n"));
    let rejected = fs::read_to_string(dir.path().join("f.rej")).unwrap();
    assert!(rejected.ends_with(hunk), "{rejected:?}");
}
