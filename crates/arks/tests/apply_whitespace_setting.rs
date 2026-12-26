//! `apply` and the settings `apply.whitespace` and `core.whitespace`, with the attribute
//! `whitespace`.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--whitespace`),
//! <https://git-scm.com/docs/git-config> and <https://git-scm.com/docs/gitattributes>. Every
//! code and every file was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stderr).unwrap())
}

/// A repository with the file `a`, the lines 1 and 2, and the patch `p`, which adds `added`.
fn repository(added: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(arks(dir.path(), &["init", "-q"]).0, Some(0));
    fs::write(dir.path().join("a"), "1\n2\n").unwrap();
    let lines: String = added
        .split_inclusive('\n')
        .map(|l| format!("+{l}"))
        .collect();
    let count = 2 + added.lines().count();
    let patch = format!("--- a/a\n+++ b/a\n@@ -1,2 +1,{count} @@\n 1\n 2\n{lines}");
    fs::write(dir.path().join("p"), patch).unwrap();
    dir
}

/// The code of `apply` and what then stands behind the first two lines of the file.
fn applied(dir: &Path, options: &[&str]) -> (Option<i32>, String, String) {
    let (code, text) = arks(dir, options);
    let file = fs::read_to_string(dir.join("a")).unwrap();
    let rest = file
        .strip_prefix("1\n2\n")
        .expect("the old lines")
        .to_string();
    (code, rest, text)
}

#[test]
fn the_setting_counts_and_the_option_goes_before_it() {
    for (options, code, left) in [
        ("apply p", 0, "x  \n"),
        ("-c apply.whitespace=fix apply p", 0, "x\n"),
        ("-c apply.whitespace=strip apply p", 0, "x\n"),
        ("-c apply.whitespace=warn apply p", 0, "x  \n"),
        ("-c apply.whitespace=nowarn apply p", 0, "x  \n"),
        ("-c apply.whitespace=error apply p", 128, ""),
        ("-c apply.whitespace=error-all apply p", 128, ""),
        ("-c apply.whitespace=error apply --check p", 128, ""),
        ("-c apply.whitespace=error apply --stat --apply p", 128, ""),
        (
            "-c apply.whitespace=error apply --whitespace=warn p",
            0,
            "x  \n",
        ),
        (
            "-c apply.whitespace=fix apply --whitespace=nowarn p",
            0,
            "x  \n",
        ),
        (
            "-c apply.whitespace=warn apply --whitespace=fix p",
            0,
            "x\n",
        ),
        ("-c apply.whitespace=FIX apply p", 128, ""),
        ("-c apply.whitespace= apply p", 128, ""),
        ("-c apply.whitespace apply p", 128, ""),
        (
            "-c apply.whitespace=bogus -c apply.whitespace=fix apply p",
            0,
            "x\n",
        ),
        ("apply --whitespace=bogus p", 129, ""),
        (
            "-c core.whitespace=-blank-at-eol apply --whitespace=error p",
            0,
            "x  \n",
        ),
        (
            "-c core.whitespace=-trailing-space apply --whitespace=fix p",
            0,
            "x  \n",
        ),
        (
            "-c core.whitespace=tab-in-indent,indent-with-non-tab apply p",
            128,
            "",
        ),
    ] {
        let dir = repository("x  \n");
        let args: Vec<&str> = options.split(' ').collect();
        let (is, rest, text) = applied(dir.path(), &args);
        assert_eq!((is, rest.as_str()), (Some(code), left), "{options}: {text}");
    }
}

#[test]
fn the_attribute_exempts_a_file() {
    for (attribute, code, left) in [
        ("a -whitespace", 0, "x  \n"),
        ("a whitespace=-trailing-space", 0, "x  \n"),
        ("a whitespace", 128, ""),
        ("b -whitespace", 128, ""),
    ] {
        let dir = repository("x  \n");
        fs::write(dir.path().join(".gitattributes"), attribute).unwrap();
        for action in ["fix", "error"] {
            let option = format!("apply.whitespace={action}");
            let (is, rest, text) = applied(dir.path(), &["-c", &option, "apply", "p"]);
            let expected = if action == "fix" && code == 128 {
                (Some(0), "x\n")
            } else {
                (Some(code), left)
            };
            assert_eq!(
                (is, rest.as_str()),
                expected,
                "{attribute} {action}: {text}"
            );
            fs::write(dir.path().join("a"), "1\n2\n").unwrap();
        }
    }
}

#[test]
fn blank_lines_at_the_end_are_one_error() {
    for (added, options, code, left) in [
        ("x\n\n\n", "--whitespace=fix", 0, "x\n"),
        ("\n  \n", "--whitespace=fix", 0, ""),
        ("\nx\n", "--whitespace=error", 0, "\nx\n"),
        ("x\n\n", "--whitespace=error", 128, ""),
        ("x\n\n", "--whitespace=warn", 0, "x\n\n"),
        ("x\r\n", "--whitespace=fix", 0, "x\n"),
        ("  \tx\n", "--whitespace=fix", 0, "\tx\n"),
    ] {
        let dir = repository(added);
        let (is, rest, text) = applied(dir.path(), &["apply", options, "p"]);
        let row = format!("{added:?} {options}: {text}");
        assert_eq!((is, rest.as_str()), (Some(code), left), "{row}");
    }
    let dir = repository("x\n\n\n");
    let (_, _, text) = applied(dir.path(), &["apply", "p"]);
    assert_eq!(text, "warning: 1 line adds whitespace errors.\n");
}

#[test]
fn a_form_feed_is_no_blank() {
    for (added, left, text) in [
        ("b\x0c\n", "b\x0c\n", ""),
        ("b\x0b\n", "b\x0b\n", ""),
        ("x\n\x0c\n", "x\n\x0c\n", ""),
        ("x\n\x0b\n", "x\n\x0b\n", ""),
        ("b\u{a0}\n", "b\u{a0}\n", ""),
        (
            "x\n\x0c\n\n",
            "x\n\x0c\n",
            "warning: 1 line adds whitespace errors.\n",
        ),
        (
            "b\x0c \n",
            "b\x0c\n",
            "warning: 1 line applied after fixing whitespace errors.\n",
        ),
    ] {
        let dir = repository(added);
        let (code, rest, said) = applied(dir.path(), &["apply", "--whitespace=fix", "p"]);
        assert_eq!((code, rest.as_str()), (Some(0), left), "{added:?}: {said}");
        assert!(said.ends_with(text), "{added:?}: {said}");
        assert_eq!(said.is_empty(), text.is_empty(), "{added:?}: {said}");
    }
}

/// `apply` with `options` of a patch with `hunks` on the file `a`: the code and the file.
fn patched(options: &str, attribute: &str, old: &str, hunks: &str) -> (Option<i32>, String) {
    let dir = repository("");
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    write(".gitattributes", attribute);
    write("a", old);
    write("p", &format!("--- a/a\n+++ b/a\n{hunks}"));
    let options: Vec<&str> = options.split(' ').chain(["p"]).collect();
    let code = arks(dir.path(), &options).0;
    (code, fs::read_to_string(dir.path().join("a")).unwrap())
}

/// The old lines of the patch say whether a carriage return at the end is an error.
#[test]
fn a_file_with_carriage_returns_keeps_them() {
    let crlf = "a\r\nb\r\n";
    for (old, hunks, fixed, refusal) in [
        (
            crlf,
            "@@ -1,2 +1,3 @@\n a\r\n+x\r\n b\r\n",
            "a\r\nx\r\nb\r\n",
            0,
        ),
        (
            crlf,
            "@@ -1,2 +1,3 @@\n a\r\n+x \t\r\n b\r\n",
            "a\r\nx\r\nb\r\n",
            128,
        ),
        (crlf, "@@ -1,2 +1,2 @@\n-a\r\n+x\r\n b\r\n", "x\r\nb\r\n", 0),
        // A line before the first old one is an error, and keeps the carriage return.
        (
            crlf,
            "@@ -1,2 +1,3 @@\n+x\r\n a\r\n b\r\n",
            "x\r\na\r\nb\r\n",
            128,
        ),
        (
            crlf,
            "@@ -1,2 +1,3 @@\n a\r\n+x \n b\r\n",
            "a\r\nx\nb\r\n",
            128,
        ),
        (crlf, "@@ -1,2 +1,3 @@\n a\r\n b\r\n+\r\n", crlf, 128),
        (
            "a\nb\r\n",
            "@@ -1,2 +1,3 @@\n a\n+x\r\n b\r\n",
            "a\nx\r\nb\r\n",
            128,
        ),
        (
            "a\nb\n",
            "@@ -1,2 +1,3 @@\n a\n+x\r\n b\n",
            "a\nx\nb\n",
            128,
        ),
        (
            "a\nb\n",
            "@@ -1,2 +1,2 @@\n-a\n-b\n+a\r\n+b\r\n",
            "a\nb\n",
            128,
        ),
    ] {
        let run = |options: &str| patched(options, "", old, hunks);
        for options in ["apply --whitespace=fix", "-c apply.whitespace=fix apply"] {
            assert_eq!(
                run(options),
                (Some(0), fixed.into()),
                "{options}: {hunks:?}"
            );
        }
        let as_it_is = run("apply --whitespace=nowarn");
        assert_eq!(run("apply --whitespace=warn"), as_it_is, "{hunks:?}");
        let (code, file) = run("apply --whitespace=error");
        assert_eq!(code, Some(refusal), "{hunks:?}");
        assert_eq!(file, if refusal == 0 { &as_it_is.1 } else { old });
    }
}

/// No setting makes it an error there. Each file of a patch is judged for itself.
#[test]
fn the_carriage_return_does_not_depend_on_the_settings() {
    let (old, new) = ("a\r\nb\r\n", "a\r\nx\r\nb\r\n");
    let hunk = "@@ -1,2 +1,3 @@\n a\r\n+x\r\n b\r\n";
    let off = "-c core.whitespace=-cr-at-eol apply --whitespace=fix";
    for (options, attribute) in [(off, ""), ("apply --whitespace=fix", "a whitespace\n")] {
        let result = patched(options, attribute, old, hunk);
        assert_eq!(result, (Some(0), new.into()), "{options} {attribute}");
    }
    let dir = repository("");
    let write = |name: &str, text: &str| fs::write(dir.path().join(name), text).unwrap();
    write("a", old);
    let others = "--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+n\r\n";
    write("p", &format!("--- a/a\n+++ b/a\n{hunk}{others}"));
    let args = ["apply", "--whitespace=fix", "p"];
    assert_eq!(arks(dir.path(), &args).0, Some(0));
    let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!((read("a"), read("n")), (new.into(), "n\n".into()));
}
