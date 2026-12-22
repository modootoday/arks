//! `checkout <path>` and `restore` during a conflict, as stock git does them: same exit code,
//! files and index afterwards. The text is that of arks alone.

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, cwd: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, out, error) = run("git", cwd, args);
    assert_eq!(code, Some(0), "git {args:?}: {error}");
    out
}

const FILES: [&str; 5] = ["both", "gone", "dropped", "dir/both", "dir/edited"];

/// A merge that stopped: `both` and `dir/both` changed on both sides, `gone` was deleted on the
/// other one, `dropped` on ours, and `dir/edited` has an edit that is in no commit.
/// `both` is resolved by hand, but not added.
fn stopped_merge(repo: &Path) {
    let write = |text: &str, names: &[&str]| {
        for name in names {
            std::fs::write(repo.join(name), text).unwrap();
        }
    };
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    std::fs::create_dir(repo.join("dir")).unwrap();
    write("one\n", &FILES);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "one"]);
    git(repo, &["checkout", "-q", "-b", "other"]);
    write("other\n", &["both", "dir/both", "dropped"]);
    git(repo, &["rm", "-q", "gone"]);
    git(repo, &["commit", "-qam", "other"]);
    git(repo, &["checkout", "-q", "main"]);
    write("main\n", &["both", "dir/both", "gone"]);
    git(repo, &["rm", "-q", "dropped"]);
    git(repo, &["commit", "-qam", "main"]);
    assert_eq!(run("git", repo, &["merge", "other"]).0, Some(1));
    write("edited\n", &["dir/edited"]);
    write("by hand\n", &["both"]);
}

type After = (Option<i32>, Vec<Option<String>>, String);

fn after(program: &str, args: &[&str]) -> (After, String) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    stopped_merge(repo);
    let (code, _, error) = run(program, repo, args);
    let files = FILES.map(|name| std::fs::read_to_string(repo.join(name)).ok());
    let index = git(repo, &["ls-files", "-s"]);
    ((code, files.to_vec(), index), error)
}

#[test]
fn paths_are_restored_as_git_does_it() {
    for args in [
        &["checkout", "--", "."][..],
        &["checkout", "dir"],
        &["checkout", "both"],
        &["checkout", "dir/edited"],
        &["checkout", "-f", "--", "."],
        &["checkout", "HEAD", "--", "both"],
        &["checkout", "--ours", "--", "."],
        &["checkout", "--theirs", "--", "."],
        &["checkout", "--theirs", "both"],
        &["checkout", "--ours", "--theirs", "both"],
        &["checkout", "-f", "--ours", "both"],
        &["checkout", "--ours", "HEAD", "--", "both"],
        &["restore", "."],
        &["restore", "both"],
        &["restore", "--ignore-unmerged", "."],
        &["restore", "--theirs", "."],
        &["restore", "--staged", "both"],
        &["restore", "--staged", "--worktree", "."],
        &["restore", "--staged", "."],
        &["restore", "--staged", "dropped"],
        &["restore", "--staged", "dir"],
        &["restore", "--source", "HEAD", "."],
        &["restore", "--source", "HEAD", "--staged", "--worktree", "."],
        &["restore", "--source", "HEAD", "--ignore-unmerged", "."],
        &["restore", "-S", "-W", "--ignore-unmerged", "."],
        &["restore", "--source", "other", "dropped"],
        &["restore", "--source", "other", "."],
        &["restore", "--source", "HEAD~1", "."],
        &["restore", "--source", "HEAD", "--overlay", "."],
        &["checkout", "HEAD", "--", "."],
        &["checkout", "--no-overlay", "HEAD", "--", "."],
        &["checkout", "--no-overlay", "HEAD", "--", "dropped"],
        &["checkout", "-f", "--no-overlay", "HEAD", "--", "."],
        &["checkout", "--no-overlay", "other", "--", "."],
    ] {
        let (arks, error) = after(ARKS, args);
        assert_eq!(arks, after("git", args).0, "{args:?}: {error}");
    }
}

/// Every pair of the options, for a path resolved by hand, one with an edit, and both.
#[test]
fn options_exclude_each_other_as_in_git() {
    let checkout = [
        "--ours",
        "--theirs",
        "--merge",
        "--conflict=diff3",
        "--force",
        "--no-overlay",
        "HEAD",
    ];
    let restore = [
        "--ours",
        "--theirs",
        "--merge",
        "--conflict=diff3",
        "--ignore-unmerged",
        "--staged",
        "--worktree",
        "--source=HEAD",
        "--overlay",
    ];
    let paths = ["--", "both", "dir/edited"];
    for (command, options) in [("checkout", &checkout[..]), ("restore", &restore[..])] {
        for (i, first) in options.iter().enumerate() {
            for second in &options[i + 1..] {
                let args = [&[command, first, second], &paths[..]].concat();
                let (arks, error) = after(ARKS, &args);
                let git = after("git", &args).0;
                let merges = [first, second].iter().any(|o| is_merge(o));
                if merges && git.0 == Some(0) {
                    assert_eq!(arks, untouched(), "{args:?}: {error}");
                } else {
                    assert_eq!(arks, git, "{args:?}: {error}");
                }
            }
        }
    }
}

fn is_merge(option: &str) -> bool {
    option == "--merge" || option.starts_with("--conflict")
}

/// The state of the stopped merge itself, with the exit code 1.
fn untouched() -> After {
    let (_, files, index) = after("git", &["rev-parse", "HEAD"]).0;
    (Some(1), files, index)
}

#[test]
fn merge_leaves_an_unmerged_path_alone() {
    for args in [
        &["checkout", "-m", "--", "both"][..],
        &["checkout", "-m", "--", "both", "dir/edited"],
        &["checkout", "-m", "both", "dir/edited"],
        &["checkout", "-m", "dir"],
        &["checkout", "-m", "--", "."],
        &["checkout", "--conflict=diff3", "--", "both"],
        &["restore", "--merge", "both"],
        &["restore", "--merge", "both", "dir/edited"],
        &["restore", "--conflict=diff3", "both"],
        &["restore", "--merge", "."],
    ] {
        let (arks, error) = after(ARKS, args);
        assert_eq!(arks, untouched(), "{args:?}: {error}");
    }
}

#[test]
fn merge_restores_other_paths_and_is_refused_as_in_git() {
    for args in [
        &["checkout", "-m", "--", "dir/edited"][..],
        &["checkout", "-m", "dir/edited"],
        &["checkout", "--conflict=diff3", "--", "dir/edited"],
        &["restore", "--merge", "dir/edited"],
        &["restore", "--conflict=diff3", "dir/edited"],
        &["checkout", "-f", "-m", "--", "both"],
        &["checkout", "-m", "HEAD", "both"],
        &["checkout", "--ours", "HEAD", "both"],
        &["checkout", "."],
        &["checkout", "-f", "."],
        &["checkout", "-f", "-m", "."],
        &["checkout", "--theirs", "both", "dir/edited"],
        &["restore", "--merge", "--ignore-unmerged", "."],
        &["restore", "--ours", "--conflict=merge", "both"],
        &["restore", "--ours", "--source=HEAD", "both"],
        &["restore", "--theirs", "--source=HEAD", "both"],
        &["restore", "--staged", "--worktree", "--ours", "both"],
        &["restore", "--staged", "--worktree", "--merge", "both"],
    ] {
        let (arks, error) = after(ARKS, args);
        assert_eq!(arks, after("git", args).0, "{args:?}: {error}");
    }
}

#[test]
fn the_path_is_named() {
    let error = after(ARKS, &["restore", "."]).1;
    assert_eq!(
        error,
        "error: path 'both' is unmerged\n\
         error: path 'dir/both' is unmerged\n\
         error: path 'dropped' is unmerged\n\
         error: path 'gone' is unmerged\n"
    );
    let error = after(ARKS, &["restore", "--staged", "--worktree", "."]).1;
    assert_eq!(error, "error: path 'dropped' is unmerged\n");
    let error = after(ARKS, &["checkout", "--theirs", "gone"]).1;
    assert_eq!(error, "error: path 'gone' does not have their version\n");
    let error = after(ARKS, &["restore", "--ignore-unmerged", "both"]).1;
    assert_eq!(error, "warning: path 'both' is unmerged\n");
}
