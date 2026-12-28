//! What `worktree remove` keeps without `--force`, and what it and `worktree move` keep also with
//! it.
//!
//! Git behaviour: <https://git-scm.com/docs/git-worktree> (`remove`, `move`): "only clean working
//! trees (no untracked files and no modification in tracked files) can be removed", and one with
//! submodules cannot be moved. The rest is what git 2.43.0 and 2.56.1 do.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Exit code and messages.
fn run(cwd: &Path, args: &[&str]) -> (Option<i32>, String) {
    let settings = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(["-c", "protocol.file.allow=always"])
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", settings)
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .expect("spawn arks");
    let message = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
    (out.status.code(), message)
}

fn ok(cwd: &Path, args: &[&str]) {
    let (code, message) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {message}");
}

const REMOVE: &[&str] = &["worktree", "remove", "../w"];
const FORCE: &[&str] = &["worktree", "remove", "--force", "../w"];
const MOVE: &[&str] = &["worktree", "move", "../w", "../new"];

/// `main` with a commit of `file`, and its work tree `w`.
struct Repo {
    dir: TempDir,
    main: PathBuf,
    linked: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let (main, linked) = (dir.path().join("main"), dir.path().join("w"));
        fs::create_dir(&main).unwrap();
        ok(&main, &["init", "-q", "-b", "main"]);
        fs::write(main.join("file"), "one\n").unwrap();
        ok(&main, &["add", "file"]);
        ok(&main, &["commit", "-q", "-m", "one"]);
        ok(&main, &["worktree", "add", "-q", "-b", "w", "../w"]);
        Self { dir, main, linked }
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.linked.join(name), text).unwrap();
    }

    fn record(&self) -> PathBuf {
        self.main.join(".git/worktrees/w")
    }

    /// `args` ends with 128 and a message with `why`, and the work tree and its record stay.
    fn refuses(&self, args: &[&str], why: &str) {
        fs::write(self.linked.join("ignored"), "mine").unwrap();
        let exclude = self.main.join(".git/info/exclude");
        fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        fs::write(exclude, "/ignored\n").unwrap();
        let (code, message) = run(&self.main, args);
        assert_eq!(code, Some(128), "{args:?}: {message}");
        assert!(message.contains(why), "{args:?}: {message}");
        let kept = fs::read_to_string(self.linked.join("ignored"));
        assert_eq!(kept.unwrap(), "mine", "{args:?}");
        assert!(self.record().is_dir(), "{args:?}");
        assert!(!self.dir.path().join("new").exists(), "{args:?}");
    }

    fn removes(&self, args: &[&str]) {
        ok(&self.main, args);
        assert!(!self.linked.exists(), "{args:?}");
        assert!(!self.record().exists(), "{args:?}");
    }
}

const CHANGED: &str = "'../w' contains modified or untracked files, use --force to delete it";

type State = (&'static str, fn(&Repo));
/// The reason of the refusal, and what is done with the `.git` file.
type Elsewhere = (&'static str, fn(&Repo, &Path));

#[test]
fn a_change_that_is_staged_or_not_is_kept() {
    let states: [State; 9] = [
        ("staged edit", |repo| {
            repo.write("file", "two\n");
            ok(&repo.linked, &["add", "file"]);
        }),
        ("staged new file", |repo| {
            repo.write("new", "new\n");
            ok(&repo.linked, &["add", "new"]);
        }),
        ("staged deletion", |repo| {
            ok(&repo.linked, &["rm", "-q", "file"])
        }),
        ("staged rename", |repo| {
            ok(&repo.linked, &["mv", "file", "other"])
        }),
        ("staged edit, file as before", |repo| {
            repo.write("file", "two\n");
            ok(&repo.linked, &["add", "file"]);
            repo.write("file", "one\n");
        }),
        ("edit", |repo| repo.write("file", "two\n")),
        ("untracked file", |repo| repo.write("new", "new\n")),
        ("branch without a commit", |repo| {
            ok(&repo.linked, &["checkout", "-q", "--orphan", "new"])
        }),
        ("no index", |repo| {
            fs::remove_file(repo.record().join("index")).unwrap()
        }),
    ];
    for (name, prepare) in states {
        println!("{name}");
        let repo = Repo::new();
        prepare(&repo);
        repo.refuses(REMOVE, CHANGED);
        repo.removes(FORCE);
    }
}

#[cfg(unix)]
#[test]
fn another_execute_bit_is_a_change() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(repo.linked.join("file"), mode).unwrap();
    repo.refuses(REMOVE, CHANGED);
}

#[test]
fn a_conflict_is_a_change() {
    let repo = Repo::new();
    for (dir, text) in [(&repo.main, "main\n"), (&repo.linked, "linked\n")] {
        fs::write(dir.join("file"), text).unwrap();
        ok(dir, &["commit", "-q", "-a", "-m", "two"]);
    }
    assert_eq!(run(&repo.linked, &["merge", "main"]).0, Some(1));
    repo.refuses(REMOVE, CHANGED);
    // Settled as it was: the merge is not over, but no file differs.
    repo.write("file", "linked\n");
    ok(&repo.linked, &["add", "file"]);
    repo.removes(REMOVE);
}

#[test]
fn a_damaged_index_keeps_the_work_tree() {
    let repo = Repo::new();
    fs::write(repo.record().join("index"), "junk").unwrap();
    repo.refuses(REMOVE, "fatal: ");
    repo.refuses(MOVE, "fatal: ");
    repo.removes(FORCE);
}

#[test]
fn a_clean_work_tree_goes() {
    let states: [State; 6] = [
        ("no change", |_| {}),
        ("ignored file", |repo| {
            fs::create_dir_all(repo.main.join(".git/info")).unwrap();
            fs::write(repo.main.join(".git/info/exclude"), "/ignored\n").unwrap();
            repo.write("ignored", "");
        }),
        ("own commit on a detached HEAD", |repo| {
            ok(&repo.linked, &["checkout", "-q", "--detach"]);
            ok(&repo.linked, &["commit", "-q", "--allow-empty", "-m", "c"]);
        }),
        ("branch without a commit and without a file", |repo| {
            ok(&repo.linked, &["checkout", "-q", "--orphan", "new"]);
            ok(&repo.linked, &["rm", "-q", "-r", "-f", "."]);
        }),
        ("file that is marked as not changing", |repo| {
            let mark = ["update-index", "--assume-unchanged", "file"];
            ok(&repo.linked, &mark);
            repo.write("file", "two\n");
        }),
        ("untracked files that are not to be shown", |repo| {
            repo.write("new", "new\n");
            let hide = ["config", "status.showUntrackedFiles", "no"];
            ok(&repo.main, &hide);
        }),
    ];
    for (name, prepare) in states {
        println!("{name}");
        let repo = Repo::new();
        prepare(&repo);
        repo.removes(REMOVE);
    }
}

/// The directory is not the work tree of the record any more. What is in it is kept, also with
/// `--force`.
#[test]
fn a_directory_whose_git_file_leads_elsewhere_is_kept() {
    let states: [Elsewhere; 4] = [
        ("does not exist", |_, _| {}),
        ("is not a .git file, error code ", |_, file| {
            fs::write(file, "junk\n").unwrap()
        }),
        ("is not a .git file, error code ", |_, file| {
            fs::create_dir(file).unwrap()
        }),
        ("does not point back to '.git/worktrees/w'", |repo, file| {
            fs::write(file, "gitdir: ../main/.git\n").unwrap();
            assert!(repo.main.join(".git").is_dir());
        }),
    ];
    for (why, prepare) in states {
        let repo = Repo::new();
        let file = repo.linked.join(".git");
        fs::remove_file(&file).unwrap();
        prepare(&repo, &file);
        for (args, what) in [(REMOVE, "remove"), (FORCE, "remove"), (MOVE, "move")] {
            repo.refuses(args, why);
            let refused = format!("fatal: validation failed, cannot {what} working tree: ");
            repo.refuses(args, &refused);
        }
    }
}

/// Below a repository that ignores it, the answer must not come from that one.
#[test]
fn an_ignored_directory_without_its_git_file_is_kept() {
    let repo = Repo::new();
    let inner = repo.main.join("inner");
    ok(&repo.main, &["worktree", "add", "-q", "--detach", "inner"]);
    fs::write(repo.main.join(".git/info/exclude"), "/inner\n").unwrap();
    fs::write(inner.join("mine"), "mine").unwrap();
    fs::remove_file(inner.join(".git")).unwrap();
    for args in [&["remove", "inner"][..], &["remove", "-f", "-f", "inner"]] {
        let (code, message) = run(&repo.main, &[&["worktree"], args].concat());
        assert_eq!(code, Some(128), "{message}");
        assert_eq!(fs::read_to_string(inner.join("mine")).unwrap(), "mine");
    }
}

#[test]
fn a_locked_work_tree_needs_force_twice() {
    let repo = Repo::new();
    let lock = ["worktree", "lock", "--reason", "far away", "../w"];
    ok(&repo.main, &lock);
    for (args, what) in [(REMOVE, "remove"), (FORCE, "remove"), (MOVE, "move")] {
        let why = format!("cannot {what} a locked working tree, lock reason: far away");
        repo.refuses(args, &why);
    }
    // The lock comes first, and two do not help without the `.git` file.
    let git_file = repo.linked.join(".git");
    let named = fs::read(&git_file).unwrap();
    fs::remove_file(&git_file).unwrap();
    repo.refuses(FORCE, "locked");
    let twice = ["worktree", "remove", "-f", "-f", "../w"];
    repo.refuses(&twice, "does not exist");
    fs::write(&git_file, named).unwrap();
    repo.write("file", "two\n");
    repo.removes(&twice);
}

#[test]
fn a_work_tree_with_a_submodule_goes_only_by_force() {
    let refused = "working trees containing submodules cannot be moved or removed";
    let with_submodule = || {
        let repo = Repo::new();
        let source = repo.dir.path().join("source");
        fs::create_dir(&source).unwrap();
        ok(&source, &["init", "-q", "-b", "main"]);
        fs::write(source.join("part"), "part\n").unwrap();
        ok(&source, &["add", "part"]);
        ok(&source, &["commit", "-q", "-m", "part"]);
        ok(&repo.linked, &["submodule", "add", "../source", "sub"]);
        ok(&repo.linked, &["commit", "-q", "-m", "sub"]);
        repo
    };
    let repo = with_submodule();
    repo.refuses(REMOVE, refused);
    repo.refuses(MOVE, refused);
    repo.removes(FORCE);

    // One that was never initialised here does not count.
    let repo = with_submodule();
    ok(&repo.main, &["worktree", "add", "-q", "../other", "w~0"]);
    ok(&repo.main, &["worktree", "move", "../other", "../new"]);
    ok(&repo.main, &["worktree", "remove", "../new"]);
}

#[test]
fn list_shows_a_work_tree_without_a_commit() {
    let repo = Repo::new();
    ok(&repo.linked, &["checkout", "-q", "--orphan", "new"]);
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(["worktree", "list", "--porcelain"])
        .current_dir(&repo.main)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let last = format!("HEAD {}\nbranch refs/heads/new\n\n", "0".repeat(40));
    assert!(text.ends_with(&last), "{text}");
}
