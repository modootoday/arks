//! `pack-refs` and `gc` write `packed-refs` again and must not lose a ref.
//!
//! Primary: git-pack-refs(1), <https://git-scm.com/docs/git-pack-refs>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let home = dir.join("no-home");
    Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("config"))
        .env("XDG_CONFIG_HOME", &home)
        .env("GIT_AUTHOR_NAME", "T")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "T")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .expect("spawn")
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = run("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    out.stdout
}

fn git_available() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

const PACKED: &str = ".git/packed-refs";

/// A repository with packed refs, one of them with a name that is not
/// UTF-8, and a branch that is still loose.
fn repository() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(root, &["branch", "work"]);
    git(root, &["tag", "-a", "-m", "t", "v1"]);
    git(root, &["pack-refs", "--all"]);
    let commit = git(root, &["rev-parse", "HEAD"]);
    let line = [commit.trim_ascii(), b" refs/tags/caf\xe9\n"].concat();
    let mut text = fs::read(root.join(PACKED)).unwrap();
    // The file is sorted by name; this one comes before `refs/tags/v1`.
    let tag = b" refs/tags/v1";
    let at = text.windows(tag.len()).position(|w| w == tag).unwrap() - 40;
    text.splice(at..at, line);
    fs::write(root.join(PACKED), text).unwrap();
    git(root, &["branch", "loose"]);
    tmp
}

fn refs(root: &Path) -> Vec<u8> {
    git(root, &["for-each-ref", "--format=%(objectname) %(refname)"])
}

#[test]
fn a_name_that_is_not_utf8_costs_no_ref() {
    if !git_available() {
        return;
    }
    for args in [&["pack-refs", "--all"][..], &["pack-refs"]] {
        let tmp = repository();
        let before = refs(tmp.path());
        assert!(before.windows(4).any(|w| w == b"caf\xe9"));
        let out = run(ARKS, tmp.path(), args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(refs(tmp.path()), before, "{args:?}");
        // Stock Git has nothing to add to the file or to change in it.
        let written = fs::read(tmp.path().join(PACKED)).unwrap();
        git(tmp.path(), args);
        let again = fs::read(tmp.path().join(PACKED)).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&written),
            String::from_utf8_lossy(&again),
            "{args:?}"
        );
    }
}

/// `gc` packs the refs first. What it does after that may stop at such a
/// name, but every ref and its commit is still there.
#[test]
fn gc_loses_no_ref() {
    if !git_available() {
        return;
    }
    let tmp = repository();
    let before = refs(tmp.path());
    run(ARKS, tmp.path(), &["gc", "--prune=now"]);
    assert_eq!(refs(tmp.path()), before);
    git(tmp.path(), &["fsck", "--strict"]);
}

/// The other commands of arks read `packed-refs` as UTF-8, so a ref that
/// works for them has to go on working.
#[test]
fn the_current_branch_works_after_pack_refs() {
    if !git_available() {
        return;
    }
    let tmp = repository();
    // One branch is loose and newer than its packed value.
    git(tmp.path(), &["commit", "-q", "--allow-empty", "-m", "d"]);
    let out = run(ARKS, tmp.path(), &["pack-refs", "--all"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(ARKS, tmp.path(), &["rev-parse", "HEAD"]);
    assert_eq!(out.stdout, git(tmp.path(), &["rev-parse", "HEAD"]));
}

/// File names that are not UTF-8 exist on Linux only.
#[cfg(target_os = "linux")]
#[test]
fn a_loose_name_that_does_not_fit_stays_loose() {
    use std::os::unix::ffi::OsStrExt;
    if !git_available() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(root, &["branch", "work"]);
    let heads = root.join(".git/refs/heads");
    let names: [&[u8]; 2] = [b"\xb0\xa1", b"a\nb"];
    for name in names {
        fs::copy(
            heads.join("work"),
            heads.join(std::ffi::OsStr::from_bytes(name)),
        )
        .unwrap();
    }
    let out = run(ARKS, root, &["pack-refs", "--all"]);
    assert!(out.status.success(), "{out:?}");
    for name in names {
        assert!(heads.join(std::ffi::OsStr::from_bytes(name)).exists());
    }
    assert!(!heads.join("work").exists());
    let packed = fs::read(root.join(PACKED)).unwrap();
    assert!(std::str::from_utf8(&packed).is_ok_and(|t| t.contains("refs/heads/work\n")));
    let out = run(ARKS, root, &["rev-parse", "HEAD"]);
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_locked_ref_stays_loose() {
    if !git_available() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "c"]);
    git(root, &["branch", "held"]);
    git(root, &["branch", "free"]);
    let heads = root.join(".git/refs/heads");
    fs::write(heads.join("held.lock"), "").unwrap();
    let out = run(ARKS, root, &["pack-refs", "--all"]);
    assert!(out.status.success(), "{out:?}");
    assert!(heads.join("held").exists());
    assert!(heads.join("held.lock").exists());
    assert!(!heads.join("free").exists());
    assert!(!heads.join("free.lock").exists());
}

fn assert_nothing_changes(root: &Path, pack_refs: &str, gc: &str) {
    for (args, reason) in [(&["pack-refs", "--all"][..], pack_refs), (&["gc"], gc)] {
        let out = run(ARKS, root, args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?}");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(root.join(".git/refs/heads/loose").exists(), "{args:?}");
        assert!(!root.join(".git/packed-refs.lock").exists(), "{args:?}");
    }
}

#[test]
fn a_file_that_git_refuses_stays_as_it_is() {
    if !git_available() {
        return;
    }
    for name in ["unknown line", "empty line", "no last break", "CR LF"] {
        let tmp = repository();
        let path = tmp.path().join(PACKED);
        let mut text = fs::read(&path).unwrap();
        match name {
            "unknown line" => text.extend_from_slice(b"not a ref\n"),
            "empty line" => text.push(b'\n'),
            "no last break" => assert_eq!(text.pop(), Some(b'\n')),
            _ => {
                let lines: Vec<&[u8]> = text.split(|&b| b == b'\n').collect();
                text = lines.join(&b"\r\n"[..]);
            }
        }
        fs::write(&path, &text).unwrap();
        let out = run("git", tmp.path(), &["pack-refs", "--all"]);
        assert!(!out.status.success(), "git accepts {name}");
        // `gc` has git's words for it.
        let gc = match name {
            "no last break" => "unterminated line",
            _ => "unexpected line",
        };
        assert_nothing_changes(tmp.path(), "unexpected line", gc);
        assert_eq!(fs::read(&path).unwrap(), text, "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_stays_as_it_is() {
    use std::os::unix::fs::PermissionsExt;
    if !git_available() {
        return;
    }
    let tmp = repository();
    let path = tmp.path().join(PACKED);
    let text = fs::read(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&path).is_ok() {
        return; // root reads every file
    }
    assert_nothing_changes(tmp.path(), "packed-refs", "packed-refs");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&path).unwrap(), text);
}
