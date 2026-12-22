//! `apply --3way` and `checkout -m` merge a file by the rules of gitattributes(5)
//! "Performing a three-way merge", as `merge` does: a binary file keeps our version and
//! `merge=union` keeps both sides.
//!
//! Each case has a fixed expectation, taken from stock git 2.43.0 (host, advisory), and
//! runs with stock git too when it is installed.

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

fn arks(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = command("arks", dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "arks {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// `main` and `side` both change `f`; `p.patch` is the commit of `side`.
fn repository(attributes: &str, versions: [&[u8]; 3]) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let r = tmp.path();
    arks(r, &["init", "-q", "-b", "main"]);
    fs::write(r.join(".git/info/exclude"), "p.patch\n").unwrap();
    fs::write(r.join(".gitattributes"), attributes).unwrap();
    fs::write(r.join("f"), versions[0]).unwrap();
    arks(r, &["add", "-A"]);
    arks(r, &["commit", "-q", "-m", "one"]);
    arks(r, &["checkout", "-q", "-b", "side"]);
    fs::write(r.join("f"), versions[2]).unwrap();
    arks(r, &["commit", "-q", "-a", "-m", "side"]);
    let patch = arks(r, &["format-patch", "-1", "--stdout", "--binary"]);
    fs::write(r.join("p.patch"), patch).unwrap();
    arks(r, &["checkout", "-q", "main"]);
    fs::write(r.join("f"), versions[1]).unwrap();
    arks(r, &["commit", "-q", "-a", "-m", "two"]);
    tmp
}

fn stages(dir: &Path) -> usize {
    let out = arks(dir, &["ls-files", "-u", "f"]);
    String::from_utf8(out).unwrap().lines().count()
}

/// Run `args`; check the exit status, `f`, the number of unmerged entries and, when the
/// file is binary, git's warning with the two names.
fn check(r: &Path, tool: &str, args: &[&str], want: (i32, &[u8], usize), names: Option<&str>) {
    let out = command(tool, r).args(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let ctx = format!("{tool} {args:?}\n{stderr}");
    assert_eq!(out.status.code(), Some(want.0), "{ctx}");
    let got = fs::read(r.join("f")).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&got),
        String::from_utf8_lossy(want.1),
        "{ctx}"
    );
    assert_eq!(stages(r), want.2, "{ctx}");
    let warning = names.map(|n| format!("warning: Cannot merge binary files: f ({n})"));
    let got = stderr
        .lines()
        .find(|l| l.starts_with("warning: Cannot merge"));
    assert_eq!(got, warning.as_deref(), "{ctx}");
}

const NUL: [&[u8]; 3] = [b"A\0base\n", b"A\0ours\n", b"A\0side\n"];
const TEXT: [&[u8]; 3] = [b"base\n", b"ours\n", b"side\n"];
const UNION: &[u8] = b"ours\nside\n";

#[test]
fn apply_three_way() {
    let apply = ["apply", "--3way", "p.patch"];
    for tool in tools() {
        let tmp = repository("f -merge\n", TEXT);
        let want = (1, TEXT[1], 3);
        check(tmp.path(), tool, &apply, want, Some("ours vs. theirs"));
        let tmp = repository("f merge=union\n", TEXT);
        check(tmp.path(), tool, &apply, (0, UNION, 0), None);
    }
}

#[test]
fn checkout_merge_of_an_unmerged_path() {
    let checkout = ["checkout", "-m", "--", "f"];
    for tool in tools() {
        for (attributes, versions) in [("", NUL), ("f binary\n", TEXT), ("f -merge\n", TEXT)] {
            let tmp = repository(attributes, versions);
            let r = tmp.path();
            let merge = command("arks", r).args(["merge", "side"]).output().unwrap();
            assert_eq!(merge.status.code(), Some(1));
            fs::write(r.join("f"), "edited\n").unwrap();
            let want = (0, versions[1], 3);
            check(r, tool, &checkout, want, Some("ours vs. theirs"));
        }
    }
}
