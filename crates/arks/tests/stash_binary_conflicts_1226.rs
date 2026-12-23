//! `stash apply` and `stash pop` onto a `HEAD` that changed the same file (#1226).
//!
//! A file that is not merged line by line, because it holds a NUL byte or because
//! gitattributes(5) says `binary` or `-merge`, keeps the version of `HEAD` and gets the
//! three unmerged entries. `merge=union`, a changed file mode and a deletion on one side
//! follow the same rules as in `merge`.
//! <https://git-scm.com/docs/gitattributes#_performing_a_three_way_merge>
//!
//! Each case has a fixed expectation, taken from stock git 2.43.0 (host, advisory), and
//! runs with stock git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn command(tool: &str, dir: &Path) -> Command {
    let mut c = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    c.current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    c
}

fn tools() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output();
    if git.is_ok_and(|o| o.status.success()) {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// A version of the file `f`: its content and whether it is executable, or `None` when
/// the file does not exist.
type Version<'a> = Option<(&'a [u8], bool)>;

fn plain(bytes: &[u8]) -> Version<'_> {
    Some((bytes, false))
}

fn put(dir: &Path, version: Version<'_>) {
    let f = dir.join("f");
    let Some((bytes, exec)) = version else {
        let _ = fs::remove_file(f);
        return;
    };
    fs::write(&f, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if exec { 0o755 } else { 0o644 };
        fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
    }
    let _ = exec;
}

struct Case<'a> {
    name: &'a str,
    attributes: &'a str,
    base: Version<'a>,
    stashed: Version<'a>,
    head: Version<'a>,
    exit: i32,
    file: Version<'a>,
    /// Stages of `f` in the index.
    stages: &'a [u8],
    /// Lines of standard output that tell what happened.
    says: &'a [&'a str],
}

const BINARY: &str = "warning: Cannot merge binary files: f (Updated upstream vs. Stashed changes)";
const MERGING: &str = "Auto-merging f";
const CONFLICT: &str = "CONFLICT (content): Merge conflict in f";
const THREE: &[u8] = &[1, 2, 3];

/// A repository with `f` changed in the stash and, differently, in `HEAD`.
fn repository(case: &Case<'_>) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    fs::write(r.join(".gitattributes"), case.attributes).unwrap();
    put(r, case.base);
    arks(r, &["add", "-A"]);
    arks(r, &["commit", "-q", "-m", "one"]);
    put(r, case.stashed);
    if case.base.is_none() {
        arks(r, &["add", "f"]);
    }
    arks(r, &["stash", "-q"]);
    put(r, case.head);
    fs::write(r.join("other"), "x\n").unwrap();
    arks(r, &["add", "-A"]);
    arks(r, &["commit", "-q", "-m", "two"]);
    tmp
}

fn stages(dir: &Path) -> Vec<u8> {
    arks(dir, &["ls-files", "-s", "f"])
        .lines()
        .map(|l| l.split_whitespace().nth(2).unwrap().parse().unwrap())
        .collect()
}

fn check(case: &Case<'_>) {
    for tool in tools() {
        for verb in ["apply", "pop"] {
            let ctx = format!("{}: {tool} stash {verb}", case.name);
            let tmp = repository(case);
            let r = tmp.path();
            let out: Output = command(tool, r).args(["stash", verb]).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let ctx = format!("{ctx}\n{stdout}{}", String::from_utf8_lossy(&out.stderr));
            assert_eq!(out.status.code(), Some(case.exit), "{ctx}");
            let got = fs::read(r.join("f")).ok();
            assert_eq!(
                got.as_deref().map(String::from_utf8_lossy),
                case.file.map(|(b, _)| String::from_utf8_lossy(b)),
                "{ctx}"
            );
            #[cfg(unix)]
            if let Some((_, exec)) = case.file {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(r.join("f")).unwrap().permissions().mode();
                assert_eq!(mode & 0o100 != 0, exec, "file mode, {ctx}");
            }
            assert_eq!(stages(r), case.stages, "{ctx}");
            let says: Vec<&str> = stdout
                .lines()
                .filter(|l| {
                    ["warning:", "Auto-merging", "CONFLICT"]
                        .iter()
                        .any(|s| l.starts_with(s))
                })
                .collect();
            assert_eq!(says, case.says, "{ctx}");
            let kept = verb == "apply" || case.exit != 0;
            let list = arks(r, &["stash", "list"]);
            assert_eq!(list.lines().count(), usize::from(kept), "{ctx}");
        }
    }
}

const NUL_BASE: &[u8] = b"A\0base\n";
const NUL_STASH: &[u8] = b"A\0stash\n";
const NUL_HEAD: &[u8] = b"A\0head\n";

#[test]
fn a_binary_file_keeps_the_version_of_head() {
    for (name, attributes) in [
        ("NUL byte", ""),
        ("NUL byte, merge=union", "f merge=union\n"),
        ("NUL byte, merge=text", "f merge=text\n"),
        ("NUL byte, merge", "f merge\n"),
    ] {
        check(&Case {
            name,
            attributes,
            base: plain(NUL_BASE),
            stashed: plain(NUL_STASH),
            head: plain(NUL_HEAD),
            exit: 1,
            file: plain(NUL_HEAD),
            stages: THREE,
            says: &[BINARY, MERGING, CONFLICT],
        });
    }
    check(&Case {
        name: "NUL byte in the stash only",
        attributes: "",
        base: plain(b"base\n"),
        stashed: plain(NUL_STASH),
        head: plain(b"head\n"),
        exit: 1,
        file: plain(b"head\n"),
        stages: THREE,
        says: &[BINARY, MERGING, CONFLICT],
    });
}

#[test]
fn attributes_say_how_a_text_file_is_merged() {
    // These two edits merge line by line; the attribute says not to try.
    let stashed: &[u8] = b"1\n2\n3\n4\n5\nstash\n";
    let head: &[u8] = b"head\n1\n2\n3\n4\n5\n";
    for (name, attributes) in [("binary", "f binary\n"), ("-merge", "f -merge\n")] {
        check(&Case {
            name,
            attributes,
            base: plain(b"1\n2\n3\n4\n5\n"),
            stashed: plain(stashed),
            head: plain(head),
            exit: 1,
            file: plain(head),
            stages: THREE,
            says: &[BINARY, MERGING, CONFLICT],
        });
    }
    check(&Case {
        name: "merge=union",
        attributes: "f merge=union\n",
        base: plain(b"base\n"),
        stashed: plain(b"stash\n"),
        head: plain(b"head\n"),
        exit: 0,
        file: plain(b"head\nstash\n"),
        stages: &[0],
        says: &[MERGING],
    });
    check(&Case {
        name: "no attribute",
        attributes: "",
        base: plain(b"base\n"),
        stashed: plain(b"stash\n"),
        head: plain(b"head\n"),
        exit: 1,
        file: plain(b"<<<<<<< Updated upstream\nhead\n=======\nstash\n>>>>>>> Stashed changes\n"),
        stages: THREE,
        says: &[MERGING, CONFLICT],
    });
}

#[cfg(unix)]
#[test]
fn the_file_mode_is_merged_too() {
    let base: &[u8] = b"1\n2\n3\n4\n5\n";
    let stashed: &[u8] = b"1\n2\n3\n4\n5\nstash\n";
    let head: &[u8] = b"head\n1\n2\n3\n4\n5\n";
    let merged: &[u8] = b"head\n1\n2\n3\n4\n5\nstash\n";
    let clean = |name, from, in_stash, in_head, result| {
        check(&Case {
            name,
            attributes: "",
            base: Some((base, from)),
            stashed: Some((stashed, in_stash)),
            head: Some((head, in_head)),
            exit: 0,
            file: Some((merged, result)),
            stages: &[0],
            says: &[MERGING],
        });
    };
    clean("chmod +x in the stash", false, true, false, true);
    clean("chmod -x in the stash", true, false, true, false);
    clean("chmod +x in HEAD", false, false, true, true);
    check(&Case {
        name: "chmod +x alone in the stash",
        attributes: "",
        base: plain(base),
        stashed: Some((base, true)),
        head: plain(head),
        exit: 0,
        file: Some((head, true)),
        stages: &[0],
        says: &[],
    });
    check(&Case {
        name: "chmod +x and a binary conflict",
        attributes: "",
        base: plain(NUL_BASE),
        stashed: Some((NUL_STASH, true)),
        head: plain(NUL_HEAD),
        exit: 1,
        file: Some((NUL_HEAD, true)),
        stages: THREE,
        says: &[BINARY, MERGING, CONFLICT],
    });
}

#[test]
fn a_file_deleted_on_one_side_is_a_conflict() {
    for (name, base, stashed) in [
        ("text", &b"base\n"[..], &b"stash\n"[..]),
        ("binary", NUL_BASE, NUL_STASH),
    ] {
        check(&Case {
            name: &format!("deleted in HEAD, {name}"),
            attributes: "",
            base: plain(base),
            stashed: plain(stashed),
            head: None,
            exit: 1,
            file: plain(stashed),
            stages: &[1, 3],
            says: &[
                "CONFLICT (modify/delete): f deleted in Updated upstream and modified in Stashed changes.  Version Stashed changes of f left in tree.",
            ],
        });
    }
    check(&Case {
        name: "deleted in the stash",
        attributes: "",
        base: plain(b"base\n"),
        stashed: None,
        head: plain(b"head\n"),
        exit: 1,
        file: plain(b"head\n"),
        stages: &[1, 2],
        says: &[
            "CONFLICT (modify/delete): f deleted in Stashed changes and modified in Updated upstream.  Version Updated upstream of f left in tree.",
        ],
    });
    check(&Case {
        name: "deleted on both sides",
        attributes: "",
        base: plain(b"base\n"),
        stashed: None,
        head: None,
        exit: 0,
        file: None,
        stages: &[],
        says: &[],
    });
}

#[test]
fn a_file_added_on_both_sides() {
    check(&Case {
        name: "added, binary",
        attributes: "",
        base: None,
        stashed: plain(NUL_STASH),
        head: plain(NUL_HEAD),
        exit: 1,
        file: plain(NUL_HEAD),
        stages: &[2, 3],
        says: &[BINARY, MERGING, "CONFLICT (add/add): Merge conflict in f"],
    });
}

/// A stashed file that `HEAD` deleted is written back only where nothing is in the way;
/// otherwise nothing changes.
#[test]
fn a_deleted_file_is_not_written_over_something_else() {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    fs::create_dir(r.join("d")).unwrap();
    fs::write(r.join("d/f"), "base\n").unwrap();
    arks(r, &["add", "d/f"]);
    arks(r, &["commit", "-q", "-m", "one"]);
    fs::write(r.join("d/f"), "stash\n").unwrap();
    arks(r, &["stash", "-q"]);
    arks(r, &["rm", "-q", "d/f"]);
    fs::write(r.join("d"), "a file\n").unwrap();
    arks(r, &["add", "d"]);
    arks(r, &["commit", "-q", "-m", "two"]);
    let out = command("arks", r).args(["stash", "pop"]).output().unwrap();
    assert_eq!(out.status.code(), Some(128));
    assert_eq!(fs::read(r.join("d")).unwrap(), b"a file\n");
    assert_eq!(arks(r, &["status", "--porcelain"]), "");
    assert_eq!(arks(r, &["stash", "list"]).lines().count(), 1);
}
