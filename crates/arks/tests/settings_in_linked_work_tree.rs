//! In a linked work tree the settings of the repository are in the shared `config`, and not in
//! the directory of the work tree. Every row runs with stock Git too, on a copy of its own.
//! Cite: <https://git-scm.com/docs/git-worktree#_configuration_file>,
//! <https://git-scm.com/docs/git-remote>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
/// The directory of the linked work tree `l`.
const OWN: &str = "r/.git/worktrees/l";

/// `text` with the name of the directory `root` written as `ROOT`. Only the name: programs can
/// write the path before it in another form, and it is the same for every copy.
fn in_root(text: &str, root: &Path) -> String {
    text.replace(&*root.file_name().unwrap().to_string_lossy(), "ROOT")
}

/// Exit code and standard output, with the name of `root` written as `ROOT`.
fn run(
    program: &str,
    root: &Path,
    dir: &str,
    git_dir: Option<&str>,
    args: &[&str],
) -> (i32, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    if let Some(git_dir) = git_dir {
        command.env("GIT_DIR", root.join(git_dir));
    }
    let out = command
        .args(args)
        .current_dir(root.join(dir))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("global"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = in_root(&String::from_utf8_lossy(&out.stdout), root);
    (out.status.code().unwrap_or(-1), text)
}

fn git(root: &Path, dir: &str, args: &[&str]) -> String {
    let (code, text) = run("git", root, dir, None, args);
    assert_eq!(code, 0, "git {args:?}");
    text
}

/// The repository `r` with the remote `origin` and the linked work tree `l`, and `new.git`,
/// which has a branch more than `origin`.
fn setup() -> TempDir {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    fs::write(root.join("global"), "[maintenance]\n\tauto = false\n").unwrap();
    git(root, ".", &["init", "-q", "-b", "main", "src"]);
    fs::write(root.join("src/a"), "a\n").unwrap();
    git(root, "src", &["add", "."]);
    git(root, "src", &["commit", "-q", "-m", "one"]);
    git(root, ".", &["clone", "-q", "--bare", "src", "o.git"]);
    git(root, ".", &["clone", "-q", "--bare", "src", "new.git"]);
    git(root, "new.git", &["branch", "more"]);
    git(root, ".", &["clone", "-q", "o.git", "r"]);
    git(root, "r", &["worktree", "add", "-q", "-b", "l", "../l"]);
    temp
}

/// The files that hold settings, with their lines in order, and the refs of the repositories.
/// `HEAD` of a remote is left out: git 2.56.1 makes it with the first fetch, 2.43.0 does not.
fn state(root: &Path) -> Vec<(PathBuf, Vec<String>)> {
    let mut all = Vec::new();
    for name in ["r/.git/config", "r/.git/config.worktree"] {
        all.push(PathBuf::from(name));
    }
    for name in ["config", "config.worktree"] {
        all.push(Path::new(OWN).join(name));
    }
    let mut state: Vec<(PathBuf, Vec<String>)> = all
        .into_iter()
        .map(|name| {
            let text = fs::read_to_string(root.join(&name)).unwrap_or_else(|_| "none".into());
            let mut lines: Vec<String> = in_root(&text, root).lines().map(str::to_string).collect();
            lines.sort();
            (name, lines)
        })
        .collect();
    for name in ["r", "o.git", "new.git"] {
        let refs = git(root, name, &["for-each-ref"]);
        state.push((
            name.into(),
            refs.lines()
                .filter(|line| !(line.contains("\trefs/remotes/") && line.ends_with("/HEAD")))
                .map(str::to_string)
                .collect(),
        ));
    }
    state
}

/// `rows` in `l`, by hand and with `GIT_DIR`, after `before`.
fn as_git(before: impl Fn(&Path), rows: &[&[&[&str]]]) {
    for row in rows {
        for git_dir in [None, Some(OWN)] {
            let (temp, stock) = (setup(), setup());
            let [ours, theirs] =
                [(ARKS, temp.path()), ("git", stock.path())].map(|(program, root)| {
                    before(root);
                    let answers: Vec<_> = row
                        .iter()
                        .map(|args| run(program, root, "l", git_dir, args))
                        .collect();
                    (answers, state(root))
                });
            assert_eq!(ours, theirs, "{row:?}, GIT_DIR {git_dir:?}");
        }
    }
}

const NEW: &str = "../new.git";

/// Each with a command that shows whether the setting counts.
const REMOTES: &[&[&[&str]]] = &[
    &[
        &["remote", "add", "up", NEW],
        &["remote", "-v"],
        &["fetch", "-q", "up"],
    ],
    &[&["remote", "add", "-f", "-t", "more", "up", NEW]],
    &[&["remote", "add", "--mirror=push", "up", NEW]],
    &[
        &["remote", "set-url", "origin", NEW],
        &["remote", "get-url", "origin"],
        &["fetch", "-q", "origin"],
    ],
    &[
        &["remote", "set-url", "--push", "origin", NEW],
        &["push", "-q", "origin", "HEAD:refs/heads/pushed"],
    ],
    &[
        &["remote", "set-url", "--add", "origin", NEW],
        &["remote", "get-url", "--all", "origin"],
    ],
    &[
        &["remote", "rename", "origin", "old"],
        &["remote"],
        &["fetch", "-q", "old"],
    ],
    &[&["remote", "remove", "origin"], &["remote"]],
    &[&["remote", "set-branches", "origin", "more"]],
    &[&["remote", "set-branches", "--add", "origin", "more"]],
];

#[test]
fn remotes_are_written_to_the_shared_file() {
    as_git(|_| {}, REMOTES);
}

#[test]
fn a_file_that_an_earlier_version_left_does_not_count() {
    let left = "[remote \"up\"]\n\turl = ../none\n[remote \"origin\"]\n\turl = ../none\n";
    as_git(
        |root| fs::write(root.join(OWN).join("config"), left).unwrap(),
        REMOTES,
    );
    let temp = setup();
    let file = temp.path().join(OWN).join("config");
    fs::write(&file, left).unwrap();
    for args in REMOTES.iter().flat_map(|row| row.iter()) {
        run(ARKS, temp.path(), "l", None, args);
    }
    assert_eq!(fs::read_to_string(file).unwrap(), left);
}

fn set(root: &Path, settings: &[(&str, &str)]) {
    for (key, value) in settings {
        git(root, "r", &["config", key, value]);
    }
}

#[test]
fn cherry_finds_the_upstream() {
    as_git(
        |root| {
            set(
                root,
                &[
                    ("branch.l.remote", "origin"),
                    ("branch.l.merge", "refs/heads/main"),
                ],
            );
            git(root, "l", &["commit", "-q", "--allow-empty", "-m", "two"]);
        },
        &[&[&["cherry"]]],
    );
}

/// The remote `wt` stands only in the `config.worktree` of `l`, and `l` follows its `main`.
fn remote_of_one_work_tree(root: &Path) {
    set(root, &[("extensions.worktreeConfig", "true")]);
    stray_file(root);
}

/// The same file without the extension: git does not read it.
fn stray_file(root: &Path) {
    let text = "[remote \"wt\"]\n\turl = ../new.git\n\tfetch = +refs/heads/*:refs/remotes/wt/*\n\
                [branch \"l\"]\n\tremote = wt\n\tmerge = refs/heads/main\n";
    fs::write(root.join(OWN).join("config.worktree"), text).unwrap();
}

const OF_ONE_WORK_TREE: &[&[&[&str]]] = &[
    &[&["remote"], &["remote", "-v"], &["remote", "get-url", "wt"]],
    &[&["remote", "add", "wt", "../o.git"]],
    &[&["remote", "rename", "origin", "wt"]],
    &[
        &["remote", "set-url", "wt", "../o.git"],
        &["remote", "get-url", "--all", "wt"],
    ],
    &[&["remote", "set-url", "--add", "wt", "../o.git"]],
    &[&["remote", "set-url", "--push", "wt", "../o.git"]],
    &[
        &["fetch", "-q", "wt"],
        &["rev-parse", "--verify", "l@{upstream}"],
    ],
    &[&["fetch", "-q"]],
    &[
        &["fetch", "-q", "wt"],
        &["checkout", "-q", "more"],
        &["rev-parse", "--verify", "more@{upstream}"],
    ],
    &[
        &["fetch", "-q", "wt"],
        &["branch", "-q", "x", "wt/more"],
        &["rev-parse", "--verify", "x@{upstream}"],
    ],
    &[&["fetch", "-q", "wt"], &["rebase", "-q"]],
    &[&["push", "-q", "wt", "HEAD:refs/heads/pushed"]],
    &[&["ls-remote", "wt"], &["ls-remote", "--get-url"]],
];

#[test]
fn a_remote_of_one_work_tree_is_known_there() {
    as_git(remote_of_one_work_tree, OF_ONE_WORK_TREE);
}

#[test]
fn a_remote_of_one_work_tree_does_not_count_without_the_extension() {
    as_git(stray_file, OF_ONE_WORK_TREE);
}

/// Whether the execute bit counts in `l`, when its `config.worktree` says the opposite of the
/// shared file: with the extension the own value counts, and without it the shared one. A file
/// with only this change is written over or not, as with git.
#[cfg(unix)]
#[test]
fn whether_the_execute_bit_counts_is_a_setting_of_the_work_tree() {
    use std::os::unix::fs::PermissionsExt;
    let commands: &[&[&str]] = &[
        &["read-tree", "-m", "-u", "HEAD", "other"],
        &["checkout", "-q", "other"],
        &["merge", "-q", "other"],
        &["cherry-pick", "other"],
        &["reset", "-q", "--keep", "other"],
        &["reset", "-q", "--merge", "other"],
        &["stash", "-q"],
        &["commit", "-qam", "all"],
        &["status", "--porcelain"],
        &["diff", "--name-only"],
    ];
    let before = |root: &Path, own: bool, extension: bool| {
        let file = root.join("l/a");
        git(root, "l", &["checkout", "-q", "-b", "other"]);
        fs::write(&file, "other\n").unwrap();
        git(root, "l", &["commit", "-q", "-a", "-m", "other"]);
        git(root, "l", &["checkout", "-q", "l"]);
        if extension {
            set(root, &[("extensions.worktreeConfig", "true")]);
        }
        set(
            root,
            &[("core.fileMode", if own { "false" } else { "true" })],
        );
        let text = format!("[core]\n\tfileMode = {own}\n");
        fs::write(root.join(OWN).join("config.worktree"), text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        // Where the bit does not count, the index learns the new time of the file: `reset` stops at
        // an old one, which would depend on the second in which this runs.
        run("git", root, "l", None, &["update-index", "-q", "--refresh"]);
    };
    for (own, extension) in [(true, true), (false, true), (true, false), (false, false)] {
        for command in commands {
            let (temp, stock) = (setup(), setup());
            let [ours, theirs] =
                [(ARKS, temp.path()), ("git", stock.path())].map(|(program, root)| {
                    before(root, own, extension);
                    let answer = run(program, root, "l", None, command);
                    let files = ["-c", "core.fileMode=true", "diff", "--raw", "HEAD"];
                    (
                        answer,
                        git(root, "l", &files),
                        git(root, "l", &["ls-files", "-s"]),
                        git(root, "l", &["log", "-1", "--format=%s %T"]),
                    )
                });
            assert_eq!(ours, theirs, "{command:?}, {own}, extension {extension}");
        }
    }
}

/// `commands` in `l`, when its `config.worktree` gives `key` the opposite of the shared value:
/// with the extension the own value counts, and without it the shared one. `before` makes the
/// commit that is checked out, `other` the one of the branch `other`, and `edit` changes a file
/// so that only `key` decides whether the change counts.
fn own_value(
    key: &str,
    commands: &[&[&str]],
    [before, other, edit]: [&dyn Fn(&Path); 3],
    seen: impl Fn(&Path) -> Vec<String>,
) {
    let prepare = |root: &Path, own: bool, extension: bool| {
        let commit = |text: &str| {
            git(root, "l", &["add", "."]);
            git(root, "l", &["commit", "-q", "--allow-empty", "-m", text]);
        };
        let work = root.join("l");
        before(&work);
        commit("before");
        git(root, "l", &["checkout", "-q", "-b", "other"]);
        other(&work);
        commit("other");
        git(root, "l", &["checkout", "-q", "l"]);
        if extension {
            set(root, &[("extensions.worktreeConfig", "true")]);
        }
        set(root, &[(key, if own { "false" } else { "true" })]);
        let (section, name) = key.split_once('.').unwrap();
        let text = format!("[{section}]\n\t{name} = {own}\n");
        fs::write(root.join(OWN).join("config.worktree"), text).unwrap();
        edit(&work);
        run("git", root, "l", None, &["update-index", "-q", "--refresh"]);
    };
    for (own, extension) in [(true, true), (false, true), (true, false), (false, false)] {
        for command in commands {
            let (temp, stock) = (setup(), setup());
            let [ours, theirs] =
                [(ARKS, temp.path()), ("git", stock.path())].map(|(program, root)| {
                    prepare(root, own, extension);
                    let answer = run(program, root, "l", None, command);
                    (
                        answer,
                        seen(&root.join("l")),
                        git(root, "l", &["ls-files", "-s"]),
                        git(root, "l", &["log", "-1", "--format=%s %T"]),
                    )
                });
            assert_eq!(
                ours, theirs,
                "{key}, {command:?}, {own}, extension {extension}"
            );
        }
    }
}

/// Whether other line ends are a change of the file, and the line ends of the files that a
/// command writes.
#[test]
fn line_ends_are_a_setting_of_the_work_tree() {
    let bytes = |work: &Path, name: &str| match fs::read(work.join(name)) {
        Ok(bytes) => format!("{name} {:?}", String::from_utf8_lossy(&bytes)),
        Err(_) => format!("{name} none"),
    };
    own_value(
        "core.autocrlf",
        &[
            &["checkout", "-q", "other"],
            &["checkout", "-q", "-f", "other"],
            &["merge", "-q", "other"],
            &["cherry-pick", "other"],
            &["diff", "--name-only"],
            &["commit", "-qam", "all"],
        ],
        [
            &|_| {},
            &|work| {
                fs::write(work.join("a"), "other\n").unwrap();
                fs::write(work.join("new"), "new\n").unwrap();
            },
            &|work| fs::write(work.join("a"), "a\r\n").unwrap(),
        ],
        |work| vec![bytes(work, "a"), bytes(work, "new")],
    );
}

/// Whether a plain file stands for the link that the index has.
#[cfg(unix)]
#[test]
fn whether_there_are_links_is_a_setting_of_the_work_tree() {
    use std::os::unix::fs::symlink;
    let link = |work: &Path, target: &str| {
        let _ = fs::remove_file(work.join("k"));
        symlink(target, work.join("k")).unwrap();
    };
    own_value(
        "core.symlinks",
        &[
            &["checkout", "-q", "other"],
            &["merge", "-q", "other"],
            &["cherry-pick", "other"],
            &["diff", "--name-only"],
            &["commit", "-qam", "all"],
            &["add", "."],
        ],
        [&|work| link(work, "a"), &|work| link(work, "b"), &|work| {
            fs::remove_file(work.join("k")).unwrap();
            fs::write(work.join("k"), "a").unwrap();
        }],
        |work| {
            let place = work.join("k");
            vec![match fs::read_link(&place) {
                Ok(target) => format!("link to {}", target.display()),
                Err(_) => format!("file {:?}", fs::read_to_string(place).ok()),
            }]
        },
    );
}
