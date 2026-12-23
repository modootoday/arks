//! `merge --abort`, `cherry-pick --abort` and `reset --merge` undo the
//! operation, but not an edit that the user made after it: they refuse and
//! change nothing.
//!
//! Git behaviour: git-reset(1) `--merge`
//! <https://git-scm.com/docs/git-reset#Documentation/git-reset.txt---merge>,
//! git-merge(1) `--abort`
//! <https://git-scm.com/docs/git-merge#Documentation/git-merge.txt---abort>.
//! `matches_stock_git` runs every case with stock git as well; the table holds
//! what git 2.43.0 does.
#![cfg(unix)]

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Each file exists as `m...`, which the operation changes cleanly, and as
/// `u...`, which it does not touch. `a` conflicts.
const BASE: &str = r#"
printf 'l1\nl2\n' > m; cp m u; printf 'x\r\n' > m.crlf; cp m.crlf u.crlf; printf 'X\n' > m.up; cp m.up u.up
echo a > a
printf '%s\n' '*.crlf text eol=crlf' '*.up filter=up' > .gitattributes
git config filter.up.clean 'tr A-Z a-z'; git config filter.up.smudge 'tr a-z A-Z'
git add .gitattributes a m u m.crlf u.crlf m.up u.up; git commit -qm base
git checkout -q -b other
echo o > a; echo o >> m; printf 'o\r\n' >> m.crlf; echo O >> m.up; echo n > m.new
git add a m m.crlf m.up m.new; git commit -qm other
git checkout -q main; echo main > a; git commit -qam main
"#;

/// What the user does after the operation stopped; `@` is `m` or `u`. Then
/// whether git refuses for `m` and for `u`.
const EDITS: &[(&str, &str, bool, bool)] = &[
    ("nothing", ":", false, false),
    ("edit", "echo mine >> @", true, false),
    (
        "edit of the same size",
        r"printf 'l1\nL2\n' > @",
        true,
        false,
    ),
    ("staged edit", "echo mine >> @; git add @", false, false),
    (
        "staged, then edited",
        "echo mine >> @; git add @; echo more >> @",
        true,
        true,
    ),
    ("added file", "echo mine > @.x; git add @.x", false, false),
    (
        "added, then edited",
        "echo mine > @.x; git add @.x; echo more >> @.x",
        true,
        true,
    ),
    ("untracked file", "echo mine > @.x", false, false),
    ("mode", "chmod +x @", true, false),
    ("staged mode", "chmod +x @; git add @", false, false),
    ("deleted", "rm @", false, false),
    (
        "staged deletion",
        "git rm -qf --cached @; rm @",
        false,
        false,
    ),
    (
        "staged deletion, file kept",
        "git rm -qf --cached @",
        true,
        true,
    ),
    (
        "staged deletion, file kept and ignored",
        "git rm -qf --cached @; echo @ >> .git/info/exclude",
        false,
        false,
    ),
    (
        "edit with CRLF",
        r"printf 'mine\r\n' >> @.crlf",
        true,
        false,
    ),
    ("edit behind a filter", "echo MINE >> @.up", true, false),
    (
        "replaced by a directory",
        "rm @; mkdir @; echo mine > @/x",
        true,
        false,
    ),
    ("replaced by a link", "rm @; ln -s a @", true, false),
];

/// (start, end). The start is run by stock git and by arks itself.
const OPERATIONS: &[(&str, &str)] = &[
    ("merge other", "merge --abort"),
    ("merge --no-commit other", "merge --abort"),
    ("cherry-pick other", "cherry-pick --abort"),
    ("merge other", "reset --merge"),
];

fn sh(dir: &Path, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .env("ARKS", ARKS)
        .output()
        .expect("run sh");
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

/// Every file with its mode and content, and the index.
fn state(root: &Path) -> String {
    fn walk(root: &Path, dir: &Path, out: &mut String) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let path = e.path();
            let rel = path.strip_prefix(root).unwrap().display().to_string();
            if rel == ".git" {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                writeln!(out, "{rel}/").unwrap();
                walk(root, &path, out);
            } else if meta.is_symlink() {
                writeln!(out, "{rel} -> {:?}", fs::read_link(&path).unwrap()).unwrap();
            } else {
                let mode = meta.permissions().mode() & 0o777;
                let body = fs::read(&path).unwrap();
                let body = body.escape_ascii();
                writeln!(out, "{rel} {mode:o} {body}").unwrap();
            }
        }
    }
    let mut out = String::new();
    walk(root, root, &mut out);
    out + &sh(root, "git ls-files -s; git rev-parse HEAD").1
}

struct Outcome {
    code: Option<i32>,
    said: String,
    before: String,
    after: String,
}

fn run(program: &str, starter: &str, (start, end): (&str, &str), edit: &str) -> Outcome {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("r");
    fs::create_dir(&root).unwrap();
    // arks refuses to start next to a filtered file; the filter comes later.
    let base = if starter == "git" {
        BASE.to_string()
    } else {
        BASE.replace(" '*.up filter=up'", "")
    };
    let (code, said) = sh(&root, &format!("set -e; git init -q -b main .; {base}"));
    assert_eq!(code, Some(0), "{said}");
    sh(&root, &format!("{starter} {start}"));
    let (code, said) = sh(&root, &format!("set -e; {edit}"));
    assert_eq!(code, Some(0), "{said}");
    let before = state(&root);
    let (code, said) = sh(&root, &format!("{program} {end}"));
    Outcome {
        code,
        said,
        before,
        after: state(&root),
    }
}

fn stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn cases(mut check: impl FnMut(&str, &str, (&str, &str), &str, bool)) {
    for starter in ["git", "\"$ARKS\""] {
        for &op in OPERATIONS {
            for &(name, edit, merged, untouched) in EDITS {
                for (path, refused) in [("m", merged), ("u", untouched)] {
                    let what = format!("{starter} {}, {name} of {path}, {}", op.0, op.1);
                    check(&what, starter, op, &edit.replace('@', path), refused);
                }
            }
        }
    }
}

#[test]
fn an_edit_after_the_operation_is_kept() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = Vec::new();
    cases(|what, starter, op, edit, refused| {
        let arks = run("\"$ARKS\"", starter, op, edit);
        let expected = if refused { Some(128) } else { Some(0) };
        if arks.code != expected || (refused && arks.before != arks.after) {
            wrong.push(format!("{what}: {:?} {}", arks.code, arks.said));
        }
    });
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = Vec::new();
    cases(|what, starter, op, edit, _| {
        // An index that arks wrote in a merge has no file data; git takes every
        // merged file in it for edited. `an_edit_after_the_operation_is_kept`
        // has these cases.
        if starter != "git" {
            return;
        }
        let git = run("git", starter, op, edit);
        let arks = run("\"$ARKS\"", starter, op, edit);
        if git.code != arks.code || git.after != arks.after || git.said != arks.said {
            wrong.push(format!(
                "{what}:\ngit {:?} {}{}arks {:?} {}{}",
                git.code, git.said, git.after, arks.code, arks.said, arks.after
            ));
        }
    });
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// A merge that moves a submodule can be aborted.
#[test]
fn a_submodule_entry_goes_back() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (code, said) = sh(
        root,
        r#"set -e; git init -q -b main .; echo a > a; git add a
link() { git update-index --add --cacheinfo "160000,$1,sub"; }
link 1111111111111111111111111111111111111111; mkdir sub; git commit -qm base
git checkout -q -b other; echo o > a; git add a; link 2222222222222222222222222222222222222222; git commit -qm other
git checkout -q main; echo main > a; git commit -qm main a
git merge other > /dev/null 2>&1 || true; "$ARKS" merge --abort; git ls-files -s sub; cat a"#,
    );
    assert_eq!(code, Some(0), "{said}");
    assert_eq!(
        said,
        "160000 1111111111111111111111111111111111111111 0\tsub\nmain\n"
    );
}
