//! The files of a submodule are not files of the repository around it: `add`, `commit -a`,
//! `clean`, `stash -u`, `checkout-index`, `restore` and `read-tree -u` leave the same trees, index and files behind as stock git.

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "protocol.file.allow")
        .env("GIT_CONFIG_VALUE_0", "always")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", cwd, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn commit(dir: &Path, file: &str, text: &str) {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", text]);
}

/// A repository with the submodules `sub` and `d/deep`.
fn repo(root: &Path) -> PathBuf {
    let source = root.join("source");
    let dir = root.join("repo");
    for new in [&source, &dir] {
        std::fs::create_dir(new).unwrap();
        git(new, &["init", "-q", "-b", "main"]);
    }
    commit(&source, "file", "one");
    commit(&source, "file", "two");
    commit(&dir, "own", "one");
    for path in ["sub", "d/deep"] {
        git(&dir, &["submodule", "add", "-q", "../source", path]);
    }
    git(&dir, &["commit", "-qm", "submodules"]);
    dir
}

/// The state of `sub` before the command under test.
const STATES: [&str; 7] = [
    "clean",
    "other commit",
    "edited",
    "new file",
    "not checked out",
    "gone",
    "without .git",
];

fn prepare(dir: &Path, state: &str) {
    let sub = dir.join("sub");
    match state {
        "other commit" => drop(git(&sub, &["checkout", "-q", "HEAD~1"])),
        "edited" => std::fs::write(sub.join("file"), "edited").unwrap(),
        "new file" => std::fs::write(sub.join("new"), "new").unwrap(),
        "not checked out" => drop(git(dir, &["submodule", "--quiet", "deinit", "-f", "sub"])),
        "gone" => std::fs::remove_dir_all(&sub).unwrap(),
        "edited, a broken .git" => {
            std::fs::write(sub.join("file"), "edited").unwrap();
            std::fs::write(sub.join(".git"), "gitdir: /nowhere").unwrap();
        }
        "edited, without a commit" => {
            std::fs::write(sub.join("file"), "edited").unwrap();
            git(&sub, &["symbolic-ref", "HEAD", "refs/heads/none"]);
        }
        "a broken .git" => std::fs::write(sub.join(".git"), "gitdir: /nowhere").unwrap(),
        "without .git" => std::fs::remove_file(sub.join(".git")).unwrap(),
        "a file" | "an ignored file" => {
            std::fs::remove_dir_all(&sub).unwrap();
            std::fs::write(&sub, "a file").unwrap();
            if state == "an ignored file" {
                std::fs::write(dir.join(".git/info/exclude"), "sub\n").unwrap();
            }
        }
        _ => {}
    }
    std::fs::write(dir.join("own"), "edited").unwrap();
}

/// The exit codes, the tree of `HEAD`, the index, git's status and the files in `sub`.
fn after(program: &str, state: &str, commands: &[&[&str]]) -> Vec<String> {
    let tmp = TempDir::new().unwrap();
    let dir = repo(tmp.path());
    prepare(&dir, state);
    let mut seen: Vec<String> = commands
        .iter()
        .map(|args| format!("{:?}", run(program, &dir, args).0))
        .collect();
    seen.push(git(&dir, &["ls-tree", "-r", "HEAD"]));
    seen.push(git(&dir, &["ls-files", "-s"]));
    // git cannot tell the status beside a broken submodule.
    seen.push(run("git", &dir, &["status", "--porcelain"]).1);
    for path in ["sub", "d/deep"] {
        let mut names: Vec<String> = std::fs::read_dir(dir.join(path))
            .map(|all| {
                all.map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        seen.push(names.join(" "));
    }
    for path in ["sub", "sub/file"] {
        let text = std::fs::read_to_string(dir.join(path)).unwrap_or_default();
        seen.push(format!("{path}: {text}"));
    }
    seen
}

fn like_git(commands: &[&[&str]]) {
    like_git_in(&STATES, commands);
}

fn like_git_in(states: &[&str], commands: &[&[&str]]) {
    for state in states {
        assert_eq!(
            after(ARKS, state, commands),
            after("git", state, commands),
            "sub is {state}, {commands:?}"
        );
    }
}

#[test]
fn commit_a_keeps_the_submodules() {
    like_git(&[&["commit", "-qam", "next"]]);
}

#[test]
fn add_records_the_commit_and_not_the_files() {
    let commit = ["commit", "-qm", "next"];
    for args in [
        &["add", "."][..],
        &["add", "-A"],
        &["add", "-u"],
        &["add", "own"],
    ] {
        like_git(&[args, &commit]);
    }
}

#[test]
fn clean_and_stash_leave_the_submodules_in_place() {
    like_git(&[&["clean", "-fd"]]);
    like_git(&[&["clean", "-ffdx"]]);
    like_git(&[&["stash", "push", "-q", "-u"]]);
    like_git(&[&["stash", "push", "-q", "-a"]]);
}

#[test]
fn checkout_index_leaves_the_submodules_in_place() {
    for args in [
        &["checkout-index", "-a", "-f"][..],
        &["checkout-index", "-a"],
        &["checkout-index", "-u", "-f", "sub"],
        &["checkout-index", "-n", "-a", "-f"],
        &["checkout-index", "-a", "--prefix=out/"],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
}

#[test]
fn restore_and_read_tree_leave_the_submodules_in_place() {
    for args in [
        &["restore", "."][..],
        &["restore", "sub"],
        &["restore", "--staged", "--worktree", "."],
        &["checkout", "--", "."],
        &["checkout", "HEAD", "--", "sub"],
        &["read-tree", "-u", "--reset", "HEAD"],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
    let staged = &["restore", "--staged", "."][..];
    like_git(&[&["add", "."], staged]);
    let removed = &["rm", "-q", "--cached", "sub"][..];
    like_git(&[removed, &["read-tree", "-m", "-u", "HEAD"]]);
}

#[test]
fn what_stands_in_the_place_of_a_submodule_is_kept() {
    let old = &["checkout", "-q", "-f", "HEAD~1"][..];
    for args in [
        &["reset", "-q", "--hard", "HEAD~1"][..],
        &["reset", "-q", "--hard"],
        &["checkout", "-q", "-f"],
        old,
        &["read-tree", "-u", "--reset", "HEAD~1"],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
    for save in [&["stash", "-q"][..], &["stash", "-q", "-u"]] {
        like_git_in(&["a file"], &[save, &["stash", "pop", "-q"]]);
    }
    for args in [&["rm", "-q", "sub"][..], &["rm", "-q", "-f", "sub"]] {
        like_git(&[args]);
        like_git_in(&["a file", "a broken .git"], &[args]);
    }
}

#[test]
fn restore_from_a_commit_without_the_submodule_keeps_what_stands_there() {
    for args in [
        &["restore", "--source", "HEAD~1", "sub"][..],
        &["restore", "--source", "HEAD~1", "-S", "-W", "."],
    ] {
        like_git(&[args]);
        like_git_in(&["a file"], &[args]);
    }
}

#[test]
fn update_stops_where_the_submodule_has_no_commit() {
    let states = ["edited, a broken .git", "edited, without a commit"];
    let update = &["submodule", "update"][..];
    like_git_in(&states, &[update]);
    like_git_in(&states, &[&["submodule", "update", "--force"]]);
    like_git(&[update]);
}

/// The commits `dir` and `dirs` have a directory at `sub`, with a file and with a submodule in
/// it; `none` has nothing there and nothing at `d`. The exit code, the index and every name and
/// text after `args`.
#[cfg(unix)]
fn kept(program: &str, state: &str, args: &[&str]) -> Vec<String> {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new().unwrap();
    let (dir, other) = (tmp.path().join("repo"), tmp.path().join("other"));
    for new in [&dir, &other] {
        std::fs::create_dir(new).unwrap();
    }
    git(&dir, &["init", "-q", "-b", "none"]);
    commit(&dir, "own", "one");
    let oid = git(&dir, &["hash-object", "-w", "own"]);
    let (file, link) = (
        format!("100644,{}", oid.trim()),
        format!("160000,{}", "1".repeat(40)),
    );
    for (branch, entries) in [
        ("dir", vec![format!("{file},sub/x")]),
        ("dirs", vec![format!("{link},sub/x")]),
        (
            "main",
            vec![format!("{link},sub"), format!("{link},d/deep")],
        ),
    ] {
        git(&dir, &["checkout", "-q", "-b", branch, "none"]);
        for entry in &entries {
            git(&dir, &["update-index", "--add", "--cacheinfo", entry]);
        }
        git(&dir, &["commit", "-qm", branch]);
        git(&dir, &["checkout", "-q", "-f", branch]);
    }
    for path in ["sub", "d"] {
        let _ = std::fs::remove_dir_all(dir.join(path));
    }
    std::fs::write(other.join("x"), "other").unwrap();
    std::fs::create_dir(other.join("deep")).unwrap();
    symlink("../other", dir.join("d")).unwrap();
    match state {
        "file" => std::fs::write(dir.join("sub"), "a file").unwrap(),
        _ => symlink("../other", dir.join("sub")).unwrap(),
    }
    let mut seen = vec![format!("{:?}", run(program, &dir, args).0)];
    seen.push(git(&dir, &["ls-files", "-s"]));
    for path in [
        "repo",
        "repo/sub",
        "repo/sub/x",
        "repo/d",
        "other",
        "other/x",
        "other/deep",
    ] {
        let place = tmp.path().join(path);
        let kind = std::fs::symlink_metadata(&place).map(|m| m.file_type());
        let text = std::fs::read_to_string(&place).unwrap_or_default();
        seen.push(format!("{path}: {kind:?} {text}"));
    }
    seen
}

#[cfg(unix)]
fn kept_like_git(args: &[&str]) {
    for state in ["file", "other"] {
        assert_eq!(
            kept(ARKS, state, args),
            kept("git", state, args),
            "{state}, {args:?}"
        );
    }
}

#[test]
#[cfg(unix)]
fn kept_as_git_does_where_the_commit_has_a_directory() {
    for args in [
        &["reset", "-q", "--hard", "dir"][..],
        &["reset", "-q", "--hard", "dirs"],
        &["checkout", "-q", "-f", "dir"],
        &["checkout", "-q", "-f", "dirs"],
        &["checkout", "-q", "dir"],
        &["checkout", "-q", "dirs"],
        &["read-tree", "-u", "--reset", "dir"],
        &["read-tree", "-u", "--reset", "dirs"],
        &["restore", "--source", "dir", "sub"],
        &["restore", "--source", "dirs", "-S", "-W", "sub"],
    ] {
        kept_like_git(args);
    }
}

/// `switch --discard-changes` gives up edits, not a file that git does not know; `-f` gives up
/// that too, and so do both for an ignored file.
#[test]
fn switch_and_an_untracked_file_in_the_place_of_a_submodule() {
    let old = &["checkout", "-q", "-f", "HEAD~1"][..];
    for give_up in ["--discard-changes", "-f"] {
        for switch in [
            &["switch", "-q", give_up, "main"][..],
            &["switch", "-q", give_up, "-c", "new", "main"],
        ] {
            like_git_in(&["a file", "an ignored file"], &[old, switch]);
            like_git_in(&["clean", "a file"], &[switch]);
        }
    }
    let keep = &[
        "switch",
        "-q",
        "--discard-changes",
        "--no-overwrite-ignore",
        "main",
    ][..];
    like_git_in(&["an ignored file"], &[old, keep]);
}

/// A file in the place of a submodule is saved with other changes, and is no reason to save.
#[test]
fn stash_of_nothing_but_a_file_in_the_place_of_a_submodule() {
    let staged = &["add", "own"][..];
    let unedited = &["checkout", "-q", "HEAD", "--", "own"][..];
    for stash in [&["stash", "-q"][..], &["stash", "-q", "-u"]] {
        like_git_in(&["a file"], &[unedited, stash]);
        like_git_in(&["a file"], &[staged, stash]);
    }
}

#[test]
#[cfg(unix)]
fn kept_as_git_does_below_another_directory() {
    for args in [
        &["reset", "-q", "--hard", "none"][..],
        &["checkout", "-q", "-f", "none"],
        &["read-tree", "-u", "--reset", "none"],
        &["restore", "--source", "none", "d/deep"],
        &["restore", "--source", "none", "-S", "-W", "d/deep"],
        &["stash", "-q"],
    ] {
        kept_like_git(args);
    }
}
