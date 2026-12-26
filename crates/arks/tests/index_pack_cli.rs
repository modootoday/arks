//! `index-pack` against the git at hand: the same output, exit code and files.
//!
//! Primary: <https://git-scm.com/docs/git-index-pack>.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code, standard output and standard error.
type Said = (Option<i32>, Vec<u8>, String);
type Files = BTreeMap<String, Vec<u8>>;

fn run(program: &str, dir: &Path, args: &[&str], input: &[u8]) -> Said {
    let mut command = Command::new(program);
    command.args(args).current_dir(dir);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "a");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let mut child = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that refuses its options does not read it.
    let _ = child.stdin.take().unwrap().write_all(input);
    let out = child.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), out.stdout, err)
}

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let (code, out, err) = run("git", dir, args, input);
    assert_eq!(code, Some(0), "git {args:?}: {err}");
    out
}

struct Packs {
    /// Two commits with a file that has a delta.
    whole: Vec<u8>,
    /// The second commit, with a delta against a file of the first one.
    thin: Vec<u8>,
    /// The first commit.
    base: Vec<u8>,
}

fn packs(format: &str) -> Packs {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let format = format!("--object-format={format}");
    git(root, &["init", "-q", "-b", "main", &format], b"");
    for start in [1, 2] {
        let lines: String = (start..start + 400).map(|n| format!("{n}\n")).collect();
        fs::write(root.join("a"), lines).unwrap();
        git(root, &["add", "a"], b"");
        git(root, &["commit", "-qm", "m"], b"");
    }
    let pack = |more: &[&str], revs: &[u8]| {
        let args = [&["pack-objects", "-q", "--revs", "--stdout"], more].concat();
        git(root, &args, revs)
    };
    Packs {
        whole: pack(&[], b"main\n"),
        thin: pack(&["--thin"], b"main\n^main~1\n"),
        base: pack(&[], b"main~1\n"),
    }
}

/// The files below `dir`, without what git leaves behind when it refuses a pack.
fn files(dir: &Path, at: &str, found: &mut Files) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let path = format!("{at}{name}");
        if entry.file_type().unwrap().is_dir() {
            files(&entry.path(), &format!("{path}/"), found);
        } else if !name.starts_with("tmp_pack_") {
            found.insert(path, fs::read(entry.path()).unwrap());
        }
    }
}

/// `args` in a new repository that has `x.pack`, `t.pack` and what `before` makes.
fn result(
    program: &str,
    format: &str,
    packs: &Packs,
    before: &[&[&str]],
    args: &[&str],
    input: &[u8],
) -> (Said, Files) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let format = format!("--object-format={format}");
    git(root, &["init", "-q", "-b", "main", &format], b"");
    fs::write(root.join("x.pack"), &packs.whole).unwrap();
    fs::write(root.join("t.pack"), &packs.thin).unwrap();
    for args in before {
        git(root, args, &packs.base);
    }
    let said = run(program, root, args, input);
    let mut found = Files::new();
    files(root, "", &mut found);
    (said, found)
}

fn same(format: &str, packs: &Packs, before: &[&[&str]], args: &[&str], input: &[u8]) -> Said {
    let (expected, stored) = result("git", format, packs, before, args, input);
    let (said, found) = result(ARKS, format, packs, before, args, input);
    assert_eq!(said, expected, "{args:?}");
    let names = |files: &Files| files.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&found), names(&stored), "{args:?}");
    assert!(found == stored, "{args:?}: other content");
    said
}

#[test]
fn a_pack_in_a_file() {
    for format in ["sha1", "sha256"] {
        let packs = packs(format);
        for options in [
            &[][..],
            &["-o", "y.idx"],
            &["--keep"],
            &["--keep=why"],
            &["--keep="],
            &["--no-rev-index"],
            &["--rev-index"],
            &["--index-version=1"],
            &["--index-version=2,0x40"],
        ] {
            let args = [&["index-pack"], options, &["x.pack"]].concat();
            let (code, ..) = same(format, &packs, &[], &args, b"");
            assert_eq!(code, Some(0));
        }
    }
}

#[test]
fn a_pack_from_standard_input() {
    for format in ["sha1", "sha256"] {
        let packs = packs(format);
        for options in [
            &[][..],
            &["new.pack"],
            &["--keep"],
            &["--keep=why"],
            &["--keep="],
            &["--no-rev-index"],
            &["-o", "y.idx"],
            &["--fix-thin"],
        ] {
            let args = [&["index-pack", "--stdin"], options].concat();
            let (code, ..) = same(format, &packs, &[], &args, &packs.whole);
            assert_eq!(code, Some(0));
        }
    }
}

/// The file with the given name is there also when the pack is refused, so a second try with the
/// same name is refused too.
#[test]
fn a_refused_pack_leaves_its_file() {
    let packs = packs("sha1");
    let cut = &packs.whole[..300];
    for (input, more) in [
        (&packs.thin[..], None),
        (&packs.thin, Some("--fix-thin")),
        (cut, None),
        (&packs.whole, Some("--max-input-size=100")),
        (b"this is no pack at all", None),
    ] {
        let mut args = vec!["index-pack", "--stdin", "new.pack"];
        args.extend(more);
        let ((code, _, err), left) = result(ARKS, "sha1", &packs, &[], &args, input);
        let ((git_code, _, git_err), git_left) = result("git", "sha1", &packs, &[], &args, input);
        assert_eq!((code, &err), (git_code, &git_err), "{args:?}");
        assert_eq!(code, Some(128), "{args:?}");
        assert!(left.keys().eq(git_left.keys()), "{args:?}");
        assert!(left.contains_key("new.pack"), "{args:?}");
    }
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"], b"");
    let args = ["index-pack", "--stdin", "new.pack"];
    for expected in ["early EOF", "unable to create 'new.pack': File exists"] {
        let (code, _, err) = run(ARKS, dir.path(), &args, cut);
        assert_eq!((code, err), (Some(128), format!("fatal: {expected}\n")));
    }
}

/// `core.looseCompression` and `core.compression` count for the objects that complete a pack.
#[test]
fn settings_choose_how_a_thin_pack_is_completed() {
    let packs = packs("sha1");
    let size = |program: &str, setting: &str| {
        let args = [
            "-c",
            setting,
            "index-pack",
            "--stdin",
            "--fix-thin",
            "new.pack",
        ];
        let have: &[&[&str]] = &[&["index-pack", "--stdin"]];
        let ((code, _, err), found) = result(program, "sha1", &packs, have, &args, &packs.thin);
        assert_eq!((code, err.as_str()), (Some(0), ""), "{program} {setting}");
        found["new.pack"].len()
    };
    for program in [ARKS, "git"] {
        let usual = size(program, "core.x=1");
        for setting in ["core.looseCompression", "core.compression"] {
            let whole = size(program, &format!("{setting}=0"));
            let small = size(program, &format!("{setting}=9"));
            assert!(whole > usual && whole > small + 500, "{program} {setting}");
        }
        assert_eq!(size(program, "pack.compression=0"), usual, "{program}");
    }
}

/// The pack is completed with the objects that it has deltas against. How well they are packed is
/// up to the program, so git reads the result here.
#[test]
fn a_thin_pack_is_completed() {
    for format in ["sha1", "sha256"] {
        let packs = packs(format);
        let have: &[&[&str]] = &[&["index-pack", "--stdin"]];
        let args = ["index-pack", "--stdin", "--fix-thin", "new.pack"];
        let ((code, _, err), found) = result(ARKS, format, &packs, have, &args, &packs.thin);
        assert_eq!((code, err.as_str()), (Some(0), ""));
        let dir = TempDir::new().unwrap();
        for name in ["new.pack", "new.idx", "new.rev"] {
            fs::write(dir.path().join(name), &found[name]).unwrap();
        }
        let object_format = format!("--object-format={format}");
        let args = ["index-pack", "--verify", &object_format, "new.pack"];
        assert_eq!(git(dir.path(), &args, b""), b"");

        let refused = "fatal: pack has 1 unresolved delta\n";
        for (before, args) in [
            (have, &["index-pack", "--stdin"][..]),
            (&[], &["index-pack", "--stdin", "--fix-thin"]),
            (have, &["index-pack", "t.pack"]),
        ] {
            let (code, _, err) = same(format, &packs, before, args, &packs.thin);
            assert_eq!((code, err.as_str()), (Some(128), refused), "{args:?}");
        }
    }
}

#[test]
fn verify_changes_nothing() {
    let packs = packs("sha1");
    let done: &[&[&str]] = &[&["index-pack", "x.pack"]];
    let args = ["index-pack", "--verify", "x.pack"];
    assert_eq!(same("sha1", &packs, done, &args, b"").0, Some(0));
    assert_eq!(same("sha1", &packs, &[], &args, b"").0, Some(128));
}

#[test]
fn a_damaged_pack_is_refused() {
    let mut packs = packs("sha1");
    let whole = packs.whole.clone();
    let mut other_sum = whole.clone();
    *other_sum.last_mut().unwrap() ^= 255;
    let longer = [&whole[..], b"zz"].concat();
    for bytes in [
        whole[..300].to_vec(),
        other_sum,
        b"no pack".to_vec(),
        vec![],
    ] {
        packs.whole = bytes.clone();
        for args in [&["index-pack", "x.pack"][..], &["index-pack", "--stdin"]] {
            assert_eq!(same("sha1", &packs, &[], args, &bytes).0, Some(128));
        }
    }
    // What follows a pack belongs to somebody else, who gets it from standard output.
    packs.whole = longer.clone();
    let (code, out, _) = same("sha1", &packs, &[], &["index-pack", "--stdin"], &longer);
    assert_eq!(code, Some(0));
    assert!(out.ends_with(b"\nzz"));
    let args = ["index-pack", "x.pack"];
    assert_eq!(same("sha1", &packs, &[], &args, b"").0, Some(128));
}

/// What is not done must not look as if it had been done.
#[test]
fn an_option_that_is_not_done_is_refused() {
    let packs = packs("sha1");
    for option in [
        "--strict",
        "--strict=missingEmail=ignore",
        "--fsck-objects",
        "--fsck-objects=missingEmail=ignore",
        "--check-self-contained-and-connected",
        "--promisor",
        "--promisor=why",
    ] {
        for args in [
            &["index-pack", option, "x.pack"][..],
            &["index-pack", "--stdin", option],
        ] {
            let ((code, out, err), found) = result(ARKS, "sha1", &packs, &[], args, &packs.whole);
            assert_eq!(code, Some(129), "{args:?}");
            assert_eq!(out, b"", "{args:?}");
            assert!(
                err.contains(&format!("unsupported option: {option}")),
                "{err}"
            );
            let is_new = |name: &String| name.ends_with(".idx") || name.ends_with(".rev");
            assert!(!found.keys().any(is_new), "{args:?}");
        }
    }
}

/// The files in the repository have their names from the pack. A damaged one stays as it is, and
/// the command does not say that the pack is stored: stock git 2.56.1. Older versions of git do not
/// look, so arks alone is asked here.
#[test]
fn a_damaged_file_in_the_repository_is_named() {
    let packs = packs("sha1");
    let args = ["index-pack", "--stdin"];
    let ((code, out, _), _) = result(ARKS, "sha1", &packs, &[], &args, &packs.whole);
    assert_eq!(code, Some(0));
    let hash = String::from_utf8(out).unwrap()[5..].trim_end().to_string();
    // The files are written in this order; what comes after the damaged one is not.
    let kinds = ["pack", "rev", "idx"];
    for (at, damaged) in kinds.into_iter().enumerate() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"], b"");
        let place = |kind: &str| root.join(format!(".git/objects/pack/pack-{hash}.{kind}"));
        fs::write(place(damaged), "damaged").unwrap();
        let (code, out, err) = run(ARKS, root, &args, &packs.whole);
        assert_eq!((code, out), (Some(128), Vec::new()), "{damaged}: {err}");
        assert!(
            err.contains(&format!("unable to rename temporary '*.{damaged}'")),
            "{err}"
        );
        assert_eq!(fs::read(place(damaged)).unwrap(), b"damaged");
        for (n, kind) in kinds.into_iter().enumerate() {
            assert_eq!(place(kind).exists(), n <= at, "{damaged}: {kind}");
        }
        // Without the damaged file the pack is stored, beside the files that are there already.
        fs::remove_file(place(damaged)).unwrap();
        for _ in 0..2 {
            assert_eq!(run(ARKS, root, &args, &packs.whole).0, Some(0));
        }
        git(root, &["fsck", "--full"], b"");
    }
}

/// An index of another version is another file too.
#[test]
fn an_index_of_another_version_is_not_replaced() {
    let packs = packs("sha1");
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"], b"");
    let first = ["index-pack", "--stdin", "--index-version=1"];
    assert_eq!(run(ARKS, root, &first, &packs.whole).0, Some(0));
    let mut before = Files::new();
    files(root, "", &mut before);
    let (code, out, err) = run(ARKS, root, &["index-pack", "--stdin"], &packs.whole);
    assert_eq!((code, out), (Some(128), Vec::new()));
    assert!(err.contains("unable to rename temporary '*.idx'"), "{err}");
    let mut after = Files::new();
    files(root, "", &mut after);
    assert!(before == after);
    assert_eq!(run(ARKS, root, &first, &packs.whole).0, Some(0));
}

#[test]
fn options_that_do_not_fit_are_refused() {
    let packs = packs("sha1");
    for args in [
        &["index-pack", "plain"][..],
        &["index-pack", "-o", "y", "x.pack"],
        &["index-pack", "no.pack"],
        &["index-pack", "--fix-thin", "x.pack"],
        &["index-pack", "--stdin", "x.pack"],
        &["index-pack", "--stdin", "--object-format=sha1"],
        &["index-pack", "--stdin", "--max-input-size=100"],
        &["index-pack", "--index-version=3", "x.pack"],
    ] {
        assert_eq!(same("sha1", &packs, &[], args, &packs.whole).0, Some(128));
    }
    for args in [&["index-pack"][..], &["index-pack", "--nosuch", "x.pack"]] {
        assert_eq!(result(ARKS, "sha1", &packs, &[], args, b"").0.0, Some(129));
    }
}
