//! `config` reads options up to the first word that is none: a value, a pattern and the name of a
//! section may begin with `-` (#1901). What is written here is what git 2.43.0 and 2.56.1 do.
//!
//! Cite: <https://git-scm.com/docs/git-config>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// What the global file has before, and the file `other`.
const BEFORE: &str = "[a]\n\tb = -x\n";

/// Runs `config` in a new repository: the exit code, what it prints, the global file and `other`.
fn config(args: &[&str]) -> (i32, String, String, String) {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let global = root.join("global");
    fs::write(&global, BEFORE).unwrap();
    fs::write(root.join("other"), BEFORE).unwrap();
    let run = |args: &[&str], global: &Path| {
        Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("ARKS_PERSONALITY", "git")
            .env("LC_ALL", "C")
            .output()
            .unwrap()
    };
    assert!(run(&["init", "-q"], &root.join("none")).status.success());
    let out = run(&[&["config"], args].concat(), &global);
    (
        out.status.code().unwrap(),
        String::from_utf8(out.stdout).unwrap(),
        fs::read_to_string(&global).unwrap(),
        fs::read_to_string(root.join("other")).unwrap(),
    )
}

#[test]
fn a_value_may_begin_with_a_dash() {
    let one = |value: &str| format!("[a]\n\tb = {value}\n");
    let two = |value: &str| format!("{BEFORE}\tb = {value}\n");
    let rows: &[(&[&str], String)] = &[
        (&["a.b", "-1"], one("-1")),
        (&["a.b", "--no-ff"], one("--no-ff")),
        (&["a.b", "-z"], one("-z")),
        (&["a.b", "-h"], one("-h")),
        (&["a.b", "--help"], one("--help")),
        (&["a.b", "--"], one("--")),
        (&["a.b", "--local"], one("--local")),
        (&["a.b", "--get"], one("--get")),
        (&["--", "a.b", "-1"], one("-1")),
        (&["--int", "a.b", "-1"], one("-1")),
        (&["--type", "int", "a.b", "-1"], one("-1")),
        (&["-tint", "a.b", "-1"], one("-1")),
        (&["--add", "a.b", "--no-ff"], two("--no-ff")),
        (&["--replace-all", "a.b", "-1", "-x"], one("-1")),
        // The last word is the pattern of the value that goes.
        (&["a.b", "-1", "-x"], one("-1")),
        (&["a.b", "1", "--local"], two("1")),
        (&["a.b", "--", "-1"], two("--")),
        (&["--unset", "a.b", "-x"], String::new()),
        (&["--unset-all", "a.b", "-x"], String::new()),
        (&["--rename-section", "a", "-b"], "[-b]\n\tb = -x\n".into()),
    ];
    for (args, after) in rows {
        let (code, out, own, other) = config(&[&["--global"], *args].concat());
        let found = (code, out.as_str(), own.as_str(), other.as_str());
        assert_eq!(found, (0, "", after.as_str(), BEFORE), "{args:?}");
    }
}

#[test]
fn a_pattern_may_begin_with_a_dash() {
    for args in [
        &["--get", "a.b", "-x"][..],
        &["--get-all", "a.b", "-x"],
        &["--fixed-value", "--get", "a.b", "-x"],
    ] {
        let (code, out, own, _) = config(args);
        assert_eq!(
            (code, out.as_str(), own.as_str()),
            (0, "-x\n", BEFORE),
            "{args:?}"
        );
    }
    let (code, out, ..) = config(&["--get", "a.b", "--all"]);
    assert_eq!((code, out.as_str()), (1, ""));
}

/// Behind the name, `--global`, `--local` and `--file` are a value or a pattern, or a word too
/// many: they do not say which file is meant.
#[test]
fn an_option_behind_the_name_names_no_file() {
    let added = "\tb = 1\n";
    // The repository's own file gets the value: the global one stays.
    let (code, _, global, _) = config(&["a.b", "1", "--global"]);
    assert_eq!((code, global.as_str()), (0, BEFORE));
    for (args, expected, after) in [
        (&["a.b", "1", "--local"][..], 0, format!("{BEFORE}{added}")),
        (&["--unset", "a.b", "--local"], 5, BEFORE.into()),
        (&["--get", "a.b", "--local"], 1, BEFORE.into()),
        (&["--get", "a.b", "--show-origin"], 1, BEFORE.into()),
        (&["a.b", "1", "--file", "other"], 129, BEFORE.into()),
        (&["--unset", "a.b", "--file", "other"], 129, BEFORE.into()),
        (&["--get", "a.b", "--file", "other"], 129, BEFORE.into()),
        (&["--add", "a.b", "1", "--local"], 129, BEFORE.into()),
        (&["--get", "a.c", "--default", "x"], 129, BEFORE.into()),
        (&["--remove-section", "a", "-b"], 129, BEFORE.into()),
    ] {
        let (code, out, global, other) = config(&[&["--global"], args].concat());
        let found = (code, global.as_str(), other.as_str());
        assert_eq!(found, (expected, after.as_str(), BEFORE), "{args:?}");
        assert!(!out.contains("-x\n"), "{args:?}: {out}");
    }
    let (code, _, global, other) = config(&["--file", "other", "a.b", "-1"]);
    let found = (code, global.as_str(), other.as_str());
    assert_eq!(found, (0, BEFORE, "[a]\n\tb = -1\n"));
}

/// The value of an option can stand in the same word; the name comes right behind it then.
#[test]
fn an_option_with_its_value_in_one_word() {
    for (args, value) in [
        (&["-fother", "a.b", "-h"][..], "-h"),
        (&["--file=other", "a.b", "-h"], "-h"),
        (&["-f", "other", "a.b", "-h"], "-h"),
        // The file is called `of`: the word ends in the letter of the option.
        (&["-fof", "a.b", "-h"], ""),
    ] {
        let (code, out, own, other) = config(args);
        assert_eq!(
            (code, out.as_str(), own.as_str()),
            (0, "", BEFORE),
            "{args:?}"
        );
        let after = match value {
            "" => BEFORE.to_string(),
            value => format!("[a]\n\tb = {value}\n"),
        };
        assert_eq!(other, after, "{args:?}");
    }
}

#[test]
fn options_before_the_name_count() {
    let (code, out, own, _) = config(&["--default", "-1", "--get", "a.c"]);
    assert_eq!((code, out.as_str(), own.as_str()), (0, "-1\n", BEFORE));
    let (code, _, own, _) = config(&["-1"]);
    assert_eq!((code, own.as_str()), (129, BEFORE));
}

/// The name of the setting is the first word here: `-h` behind it asks for no help.
#[test]
fn a_dash_behind_a_name_without_an_option() {
    for value in ["-h", "--help", "-1", "--no-ff"] {
        let temp = TempDir::new().unwrap();
        let run = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_arks"))
                .args(args)
                .current_dir(temp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", temp.path().join("none"))
                .env("ARKS_PERSONALITY", "git")
                .env("LC_ALL", "C")
                .output()
                .unwrap();
            (out.status.code(), String::from_utf8(out.stdout).unwrap())
        };
        assert_eq!(run(&["init", "-q"]).0, Some(0));
        assert_eq!(
            run(&["config", "a.b", value]),
            (Some(0), String::new()),
            "{value}"
        );
        let own = fs::read_to_string(temp.path().join(".git/config")).unwrap();
        assert!(own.ends_with(&format!("[a]\n\tb = {value}\n")), "{own}");
    }
}
