//! `stash apply --index` and `stash pop --index` onto a `HEAD` that changed a stashed file.
//!
//! git-stash(1) `--index`: "Tries to reinstate not only the working tree's changes, but
//! also the index's ones. However, this can fail, when you have conflicts".
//! <https://git-scm.com/docs/git-stash#Documentation/git-stash.txt---index>
//!
//! The index keeps the change of `HEAD` and gets the staged change of the stash, or
//! nothing changes. Each case has a fixed expectation, taken from stock git 2.43.0 (host,
//! advisory), and runs with stock git too when it is installed.

use std::fs;
use std::path::Path;
use std::process::Command;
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

/// The staged changes are refused. git 2.43.0 ends with 1, git 2.56.1
/// with 128, with the same message; arks always ends with 1.
fn assert_refused(tool: &str, status: Option<i32>, ctx: &str) {
    let allowed: &[i32] = if tool == "arks" { &[1] } else { &[1, 128] };
    assert!(
        status.is_some_and(|s| allowed.contains(&s)),
        "{ctx}: status {status:?}"
    );
}

/// Write `f`, or remove it.
fn put(dir: &Path, version: Option<&str>) {
    match version {
        Some(text) => fs::write(dir.join("f"), text).unwrap(),
        None => {
            let _ = fs::remove_file(dir.join("f"));
        }
    }
}

struct Versions<'a> {
    base: Option<&'a str>,
    staged: Option<&'a str>,
    /// The work tree when the stash was made.
    edited: Option<&'a str>,
    head: Option<&'a str>,
}

fn repository(v: &Versions<'_>) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    fs::write(r.join("keep"), "k\n").unwrap();
    put(r, v.base);
    arks(r, &["add", "-A"]);
    arks(r, &["commit", "-q", "-m", "one"]);
    put(r, v.staged);
    arks(r, &["add", "-A"]);
    put(r, v.edited);
    arks(r, &["stash", "-q"]);
    put(r, v.head);
    fs::write(r.join("keep"), "k2\n").unwrap();
    arks(r, &["add", "-A"]);
    arks(r, &["commit", "-q", "-m", "two"]);
    tmp
}

const BASE: &str = "1\n2\n3\n4\n5\n";
const HEAD: &str = "head\n1\n2\n3\n4\n5\n";
const STAGED: &str = "1\n2\n3\n4\n5\nstaged\n";

#[test]
fn the_index_keeps_the_change_of_head() {
    let both = "head\n1\n2\n3\n4\n5\nstaged\n";
    for (edited, file) in [
        (STAGED, both.to_string()),
        ("1\n2\n3\n4\n5\nstaged\nmore\n", format!("{both}more\n")),
    ] {
        for tool in tools() {
            for verb in ["apply", "pop"] {
                let tmp = repository(&Versions {
                    base: Some(BASE),
                    staged: Some(STAGED),
                    edited: Some(edited),
                    head: Some(HEAD),
                });
                let r = tmp.path();
                let out = command(tool, r)
                    .args(["stash", verb, "--index"])
                    .output()
                    .unwrap();
                let ctx = format!("{tool} {verb}: {}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(out.status.code(), Some(0), "{ctx}");
                assert_eq!(arks(r, &["show", ":f"]), both, "index, {ctx}");
                assert_eq!(fs::read_to_string(r.join("f")).unwrap(), file, "{ctx}");
                arks(r, &["commit", "-q", "-m", "three"]);
                assert_eq!(arks(r, &["show", "HEAD:f"]), both, "commit, {ctx}");
                let left = arks(r, &["stash", "list"]).lines().count();
                assert_eq!(left, usize::from(verb == "apply"), "{ctx}");
            }
        }
    }
}

/// The staged change does not fit: nothing changes and the entry stays.
#[test]
fn a_staged_change_that_does_not_fit_is_refused() {
    for (name, staged, head) in [
        (
            "same line",
            Some("S\n2\n3\n4\n5\n"),
            Some("H\n2\n3\n4\n5\n"),
        ),
        // The context of the staged change is gone.
        (
            "next line",
            Some("1\n2\nS\n4\n5\n"),
            Some("1\nH\n3\n4\n5\n"),
        ),
        (
            "HEAD has it already",
            Some(STAGED),
            Some("head\n1\n2\n3\n4\n5\nstaged\n"),
        ),
        ("deleted in HEAD", Some(STAGED), None),
        ("deleted in the stash", None, Some(HEAD)),
    ] {
        for tool in tools() {
            for verb in ["apply", "pop"] {
                let tmp = repository(&Versions {
                    base: Some(BASE),
                    staged,
                    edited: staged,
                    head,
                });
                let r = tmp.path();
                let out = command(tool, r)
                    .args(["stash", verb, "--index"])
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&out.stderr);
                let ctx = format!("{name}: {tool} {verb}: {stderr}");
                assert_refused(tool, out.status.code(), &ctx);
                assert!(
                    stderr.ends_with("error: conflicts in index. Try without --index.\n"),
                    "{ctx}"
                );
                assert_eq!(arks(r, &["status", "--porcelain"]), "", "{ctx}");
                assert_eq!(
                    fs::read_to_string(r.join("f")).ok().as_deref(),
                    head,
                    "{ctx}"
                );
                assert_eq!(arks(r, &["stash", "list"]).lines().count(), 1, "{ctx}");
            }
        }
    }
}

/// The index gets a patch, so `merge` attributes do not count there, and a file that
/// `diff` takes for binary has to be the one the stash started from.
#[test]
fn attributes_of_the_file() {
    for (attribute, code, index) in [
        ("f -merge", 1, "unmerged"),
        ("f merge=union", 0, "head\n1\n2\n3\n4\n5\nstaged\n"),
        ("f binary", 1, HEAD),
    ] {
        for tool in tools() {
            let tmp = repository(&Versions {
                base: Some(BASE),
                staged: Some(STAGED),
                edited: Some(STAGED),
                head: Some(HEAD),
            });
            let r = tmp.path();
            fs::write(r.join(".git/info/attributes"), format!("{attribute}\n")).unwrap();
            let out = command(tool, r)
                .args(["stash", "apply", "--index"])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            let ctx = format!("{tool} {attribute}: {stderr}");
            // Only the refused patch leaves the index at `HEAD` with a status that is not 0.
            if code == 1 && index != "unmerged" {
                assert_refused(tool, out.status.code(), &ctx);
            } else {
                assert_eq!(out.status.code(), Some(code), "{ctx}");
            }
            if index == "unmerged" {
                assert_eq!(
                    arks(r, &["ls-files", "-u", "f"]).lines().count(),
                    3,
                    "{ctx}"
                );
            } else {
                assert_eq!(arks(r, &["show", ":f"]), index, "{ctx}");
            }
        }
    }
}

/// A file added on both sides, with different content.
#[test]
fn a_file_added_on_both_sides_is_refused() {
    for tool in tools() {
        let tmp = repository(&Versions {
            base: None,
            staged: Some("stash\n"),
            edited: Some("stash\n"),
            head: Some("head\n"),
        });
        let r = tmp.path();
        let out = command(tool, r)
            .args(["stash", "apply", "--index"])
            .output()
            .unwrap();
        assert_refused(tool, out.status.code(), tool);
        assert_eq!(arks(r, &["status", "--porcelain"]), "", "{tool}");
        assert_eq!(fs::read_to_string(r.join("f")).unwrap(), "head\n", "{tool}");
    }
}

/// The staged change fits, the later edit of the work tree does not: the versions are
/// recorded as unmerged and the staged change is not restored.
#[test]
fn a_conflict_in_the_work_tree_only() {
    for tool in tools() {
        let tmp = repository(&Versions {
            base: Some(BASE),
            staged: Some(STAGED),
            edited: Some("edited\n2\n3\n4\n5\nstaged\n"),
            head: Some("H\n2\n3\n4\n5\n"),
        });
        let r = tmp.path();
        let out = command(tool, r)
            .args(["stash", "pop", "--index"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{tool}: {stderr}");
        assert!(
            stderr.contains("Index was not unstashed.\n"),
            "{tool}: {stderr}"
        );
        assert_eq!(
            arks(r, &["ls-files", "-u", "f"]).lines().count(),
            3,
            "{tool}"
        );
        assert_eq!(arks(r, &["stash", "list"]).lines().count(), 1, "{tool}");
    }
}

#[cfg(unix)]
#[test]
fn a_staged_file_mode_does_not_bring_the_old_content() {
    use std::os::unix::fs::PermissionsExt;
    for tool in tools() {
        let tmp = TempDir::new().unwrap();
        let r = tmp.path();
        arks(r, &["init", "-q", "-b", "main"]);
        put(r, Some(BASE));
        arks(r, &["add", "f"]);
        arks(r, &["commit", "-q", "-m", "one"]);
        fs::set_permissions(r.join("f"), fs::Permissions::from_mode(0o755)).unwrap();
        arks(r, &["add", "f"]);
        arks(r, &["stash", "-q"]);
        put(r, Some(HEAD));
        arks(r, &["commit", "-q", "-a", "-m", "two"]);
        let out = command(tool, r)
            .args(["stash", "pop", "--index"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{tool}");
        assert_eq!(arks(r, &["show", ":f"]), HEAD, "{tool}");
        let staged = arks(r, &["ls-files", "-s", "f"]);
        assert!(staged.starts_with("100755 "), "{tool}: {staged}");
    }
}

/// A stash with staged changes and an index with other ones: refused. The entry stays, and
/// what was staged is gone from the index.
#[test]
fn other_staged_changes_are_refused() {
    for change in ["changed", "new", "deleted"] {
        for tool in tools() {
            for verb in ["apply", "pop"] {
                let tmp = repository(&Versions {
                    base: Some(BASE),
                    staged: Some(STAGED),
                    edited: Some(STAGED),
                    head: Some(BASE),
                });
                let r = tmp.path();
                let path = match change {
                    "changed" => {
                        fs::write(r.join("keep"), "mine\n").unwrap();
                        arks(r, &["add", "keep"]);
                        "keep"
                    }
                    "new" => {
                        fs::write(r.join("new"), "mine\n").unwrap();
                        arks(r, &["add", "new"]);
                        "new"
                    }
                    _ => {
                        arks(r, &["rm", "-q", "keep"]);
                        "keep"
                    }
                };
                let out = command(tool, r)
                    .args(["stash", verb, "--index"])
                    .output()
                    .unwrap();
                let ctx = format!("{tool} {verb}, {change}");
                assert_refused(tool, out.status.code(), &ctx);
                assert_eq!(
                    String::from_utf8_lossy(&out.stderr),
                    format!(
                        "error: Your local changes to the following files would be overwritten by merge:\n  {path}\nIndex was not unstashed.\n"
                    ),
                    "{ctx}"
                );
                assert_eq!(fs::read_to_string(r.join("f")).unwrap(), BASE, "{ctx}");
                assert_eq!(arks(r, &["show", ":f"]), BASE, "{ctx}");
                assert_eq!(arks(r, &["diff", "--cached"]), "", "{ctx}");
                assert_eq!(arks(r, &["stash", "list"]).lines().count(), 1, "{ctx}");
            }
        }
    }
}
