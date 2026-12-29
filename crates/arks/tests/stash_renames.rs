//! `stash apply` and `stash pop` where a file has another name in the entry or in `HEAD`.
//!
//! git-stash(1): "Applying the state can fail with conflicts; in this case, it is not removed
//! from the stash list." <https://git-scm.com/docs/git-stash>
//!
//! The expectations are measured with git 2.43.0 and 2.56.1, which agree here; each row runs
//! with git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn run(tool: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = match tool {
        "arks" => Command::new(env!("CARGO_BIN_EXE_arks")),
        // arks-oracle: stock git is invoked strictly as a test oracle.
        _ => Command::new("git"),
    };
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn arks(dir: &Path, args: &[&str]) -> String {
    let (code, out, err) = run("arks", dir, args);
    assert_eq!(code, Some(0), "arks {args:?}: {out}{err}");
    out
}

fn tools() -> Vec<&'static str> {
    if Command::new("git").arg("--version").output().is_ok() {
        vec!["arks", "git"]
    } else {
        vec!["arks"]
    }
}

/// Nine lines; `edits` are the first and the last one.
fn text(edits: [&str; 2]) -> String {
    format!("{}\n2\n3\n4\n5\n6\n7\n8\n{}\n", edits[0], edits[1])
}

/// What a side does with the file `f`: its new name, or none, and its first and last line.
type Change = (Option<&'static str>, [&'static str; 2]);

const PLAIN: [&str; 2] = ["1", "9"];

fn change(dir: &Path, (name, edits): Change) {
    match name {
        Some("f") => {}
        Some(new) => {
            arks(dir, &["mv", "f", new]);
        }
        None => {
            arks(dir, &["rm", "-q", "f"]);
        }
    }
    if let Some(name) = name.filter(|_| edits != PLAIN) {
        fs::write(dir.join(name), text(edits)).unwrap();
    }
}

fn repository(stashed: Change, head: Change) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    arks(dir, &["init", "-q", "-b", "main"]);
    arks(dir, &["config", "core.autocrlf", "false"]);
    fs::write(dir.join("f"), text(PLAIN)).unwrap();
    fs::write(dir.join("other"), "other\n").unwrap();
    arks(dir, &["add", "f", "other"]);
    arks(dir, &["commit", "-q", "-m", "base"]);
    change(dir, stashed);
    arks(dir, &["stash", "push", "-q"]);
    change(dir, head);
    arks(dir, &["commit", "-q", "-a", "--allow-empty", "-m", "head"]);
    tmp
}

struct Row {
    stashed: Change,
    head: Change,
    exit: i32,
    /// `status --porcelain --no-renames`.
    status: &'static str,
    files: &'static [(&'static str, [&'static str; 2])],
}

const BOTH: [&str; 2] = ["one", "nine"];
const LAST: [&str; 2] = ["1", "nine"];
const FIRST: [&str; 2] = ["one", "9"];

const ROWS: &[Row] = &[
    Row {
        stashed: (Some("f"), LAST),
        head: (Some("g"), PLAIN),
        exit: 0,
        status: " M g\n",
        files: &[("g", LAST)],
    },
    Row {
        stashed: (Some("f"), LAST),
        head: (Some("g"), FIRST),
        exit: 0,
        status: " M g\n",
        files: &[("g", BOTH)],
    },
    Row {
        stashed: (Some("f"), LAST),
        head: (Some("g"), ["1", "neun"]),
        exit: 1,
        status: "UU g\n",
        files: &[(
            "g",
            [
                "1",
                "<<<<<<< Updated upstream:g\nneun\n=======\nnine\n>>>>>>> Stashed changes:f",
            ],
        )],
    },
    Row {
        stashed: (Some("g"), PLAIN),
        head: (Some("f"), FIRST),
        exit: 0,
        status: " D f\nA  g\n",
        files: &[("g", FIRST)],
    },
    Row {
        stashed: (Some("g"), LAST),
        head: (Some("f"), FIRST),
        exit: 0,
        status: " D f\nA  g\n",
        files: &[("g", BOTH)],
    },
    Row {
        stashed: (Some("g"), PLAIN),
        head: (Some("h"), PLAIN),
        exit: 1,
        status: "DD f\nUA g\nAU h\n",
        files: &[("g", PLAIN), ("h", PLAIN)],
    },
    Row {
        stashed: (Some("g"), LAST),
        head: (Some("h"), PLAIN),
        exit: 1,
        status: "DD f\nUA g\nAU h\n",
        files: &[("g", LAST), ("h", LAST)],
    },
    Row {
        stashed: (Some("g"), LAST),
        head: (Some("g"), FIRST),
        exit: 0,
        status: " M g\n",
        files: &[("g", BOTH)],
    },
    Row {
        stashed: (Some("g"), PLAIN),
        head: (None, PLAIN),
        exit: 1,
        status: "DU g\n",
        files: &[("g", PLAIN)],
    },
    Row {
        stashed: (None, PLAIN),
        head: (Some("g"), PLAIN),
        exit: 1,
        status: "UD g\n",
        files: &[("g", PLAIN)],
    },
];

#[test]
fn a_file_with_another_name_is_found() {
    for row in ROWS {
        for verb in ["apply", "pop"] {
            let mut stages = Vec::new();
            for tool in tools() {
                let tmp = repository(row.stashed, row.head);
                let dir = tmp.path();
                let (code, out, err) = run(tool, dir, &["stash", verb]);
                let case = format!(
                    "{tool} stash {verb}, stashed {:?}, HEAD {:?}\n{out}{err}",
                    row.stashed, row.head
                );
                assert_eq!(code, Some(row.exit), "{case}");
                let status = arks(dir, &["status", "--porcelain", "--no-renames"]);
                assert_eq!(status, row.status, "{case}");
                for name in ["f", "g", "h"] {
                    let expected = row.files.iter().find(|(file, _)| *file == name);
                    let found = fs::read_to_string(dir.join(name)).ok();
                    assert_eq!(found, expected.map(|(_, e)| text(*e)), "{name}, {case}");
                }
                let kept = verb == "apply" || row.exit != 0;
                let list = arks(dir, &["stash", "list"]);
                assert_eq!(list.lines().count(), usize::from(kept), "{case}");
                stages.push(arks(dir, &["ls-files", "-s"]));
            }
            assert!(stages.iter().all(|s| *s == stages[0]), "{stages:?}");
        }
    }
}

/// `--index` and `-u` in an entry with a file that `HEAD` renamed.
#[test]
fn staged_and_untracked_files_come_back() {
    for tool in tools() {
        let tmp = repository((Some("f"), PLAIN), (Some("f"), PLAIN));
        let dir = tmp.path();
        fs::write(dir.join("f"), text(LAST)).unwrap();
        fs::write(dir.join("other"), "staged\n").unwrap();
        fs::write(dir.join("new"), "new\n").unwrap();
        arks(dir, &["add", "other"]);
        arks(dir, &["stash", "push", "-q", "-u"]);
        change(dir, (Some("g"), FIRST));
        arks(dir, &["commit", "-q", "-a", "-m", "renamed"]);
        let (code, out, err) = run(tool, dir, &["stash", "pop", "--index"]);
        assert_eq!(code, Some(0), "{tool}: {out}{err}");
        let status = arks(dir, &["status", "--porcelain", "--no-renames"]);
        assert_eq!(status, " M g\nM  other\n?? new\n", "{tool}: {out}{err}");
        assert_eq!(fs::read_to_string(dir.join("g")).unwrap(), text(BOTH));
        assert_eq!(arks(dir, &["stash", "list"]), "");
    }
}

/// Each file that is written has the line ends that `core.autocrlf` or the attributes ask for: a
/// clean merge, a new name, a conflict.
#[test]
fn files_come_back_with_their_line_ends() {
    for attributes in [false, true] {
        for (stashed, head, exit) in [
            ((Some("f"), LAST), (Some("f"), FIRST), 0),
            ((Some("f"), LAST), (Some("g"), FIRST), 0),
            ((Some("g"), LAST), (Some("h"), PLAIN), 1),
        ] {
            let mut found = Vec::new();
            for tool in tools() {
                let tmp = repository((Some("f"), PLAIN), (Some("f"), PLAIN));
                let dir = tmp.path();
                if attributes {
                    fs::write(dir.join(".git/info/attributes"), "* text eol=crlf\n").unwrap();
                } else {
                    arks(dir, &["config", "core.autocrlf", "true"]);
                }
                change(dir, stashed);
                arks(dir, &["stash", "push", "-q"]);
                change(dir, head);
                arks(dir, &["commit", "-q", "-a", "-m", "head"]);
                let (code, out, err) = run(tool, dir, &["stash", "pop"]);
                assert_eq!(code, Some(exit), "{tool}: {out}{err}");
                let files = ["f", "g", "h"].map(|name| fs::read_to_string(dir.join(name)).ok());
                let written = files.iter().flatten().find(|text| text.contains("nine"));
                let written = written.unwrap();
                assert_eq!(
                    written.lines().count(),
                    written.matches("\r\n").count(),
                    "{tool}, {head:?}: {written:?}"
                );
                found.push((files, arks(dir, &["status", "--porcelain", "--no-renames"])));
            }
            assert!(found.iter().all(|one| *one == found[0]), "{found:?}");
        }
    }
}

/// After a `pop` that wrote files with CR LF, `diff-files`, `status` and `diff` show the change of
/// the entry and nothing else.
#[test]
fn files_with_their_line_ends_count_as_unchanged() {
    // The change of the entry, `diff-files --name-status`, `status`, and the lines of `diff`.
    let rows: [(Change, &str, &str, &str); 2] = [
        ((Some("f"), LAST), "M\tf\n", " M f\n", "-9\n+nine\n"),
        ((Some("g"), LAST), "D\tf\n", " D f\nA  g\n", ""),
    ];
    for (stashed, raw, status, lines) in rows {
        for tool in tools() {
            let tmp = repository((Some("f"), PLAIN), (Some("f"), PLAIN));
            let dir = tmp.path();
            arks(dir, &["config", "core.autocrlf", "true"]);
            change(dir, stashed);
            arks(dir, &["stash", "push", "-q"]);
            change(dir, (Some("f"), FIRST));
            arks(dir, &["commit", "-q", "-a", "-m", "head"]);
            let (code, out, err) = run(tool, dir, &["stash", "pop", "-q"]);
            let case = format!("{tool}, stashed {stashed:?}: {out}{err}");
            assert_eq!(code, Some(0), "{case}");
            let written = fs::read_to_string(dir.join(stashed.0.unwrap())).unwrap();
            assert_eq!(written, text(BOTH).replace('\n', "\r\n"), "{case}");
            for reader in tools() {
                let read = |args: &[&str]| run(reader, dir, args).1;
                let case = format!("{reader} after {case}");
                assert_eq!(read(&["diff-files", "--name-status"]), raw, "{case}");
                let found = read(&["status", "--porcelain", "--no-renames"]);
                assert_eq!(found, status, "{case}");
                let diff = read(&["diff", "--diff-filter=M", "-U0"]);
                // Without the names of the files and the hunk header.
                let changed: String = diff.split_inclusive('\n').skip(5).collect();
                assert_eq!(changed, lines, "{case}: {diff}");
                assert!(!diff.contains('\r'), "{case}: {diff:?}");
            }
        }
    }
}

/// With a file that is only marked with `add -N` nothing comes back, and the entry stays: when
/// it touches other files, when it has the marked one, and when that is not there any more.
#[test]
fn a_marked_file_stops_the_entry() {
    let (plain, with_index) = (&["stash", "pop"][..], &["stash", "pop", "--index"][..]);
    for (stashed, is_there, ways) in [
        ("other", true, &[plain, with_index][..]),
        ("n", true, &[plain]),
        ("n", false, &[plain]),
    ] {
        for args in ways {
            for tool in tools() {
                let tmp = repository((Some("f"), PLAIN), (Some("f"), PLAIN));
                let dir = tmp.path();
                fs::write(dir.join(stashed), "stashed\n").unwrap();
                if stashed == "n" {
                    arks(dir, &["add", "n"]);
                }
                arks(dir, &["stash", "push", "-q"]);
                fs::write(dir.join("n"), "mine\n").unwrap();
                arks(dir, &["add", "-N", "n"]);
                if !is_there {
                    fs::remove_file(dir.join("n")).unwrap();
                }
                let state =
                    || arks(dir, &["status", "--porcelain"]) + &arks(dir, &["stash", "list"]);
                let before = state();
                let (code, out, err) = run(tool, dir, args);
                // git 2.43.0 ends with 1, git 2.56.1 with 128.
                assert!(matches!(code, Some(1 | 128)), "{tool}: {out}{err}");
                assert_eq!(state(), before, "{tool}: {out}{err}");
                assert!(before.contains("stash@{0}"), "{before}");
                let mine = fs::read_to_string(dir.join("n")).ok();
                assert_eq!(mine.is_some(), is_there);
                assert!(mine.is_none_or(|text| text == "mine\n"));
            }
        }
    }
}
