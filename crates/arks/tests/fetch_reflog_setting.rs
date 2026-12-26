//! `core.logAllRefUpdates` and the kind of the repository say for which refs `fetch` writes an
//! entry in a reflog.
//!
//! Git behaviour: git-config(1), and git 2.43.0 and 2.56.1 with the same steps.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn run(dir: &Path, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env_remove("GIT_REFLOG_ACTION")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.com")
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.com");
    c.output().expect("spawn arks")
}

fn ok(dir: &Path, args: &[&str]) {
    let out = run(dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

/// A repository without reflogs, where a fetch gets two branches, a tag and `refs/x/y`.
struct Fixture {
    _tmp: TempDir,
    repo: PathBuf,
    git_dir: PathBuf,
}

const BRANCHES: [&str; 2] = ["refs/remotes/up/main", "refs/remotes/up/new"];
const OTHERS: [&str; 2] = ["refs/tags/t", "refs/x/y"];

impl Fixture {
    fn new(bare: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let up = tmp.path().join("up");
        let repo = tmp.path().join("repo");
        std::fs::create_dir(&up).unwrap();
        ok(&up, &["init", "-q", "-b", "main"]);
        ok(&up, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(&up, &["branch", "new"]);
        ok(&up, &["tag", "t"]);
        let init = ["init", "-q", "-b", "main", "repo", "--bare"];
        ok(tmp.path(), &init[..if bare { 6 } else { 5 }]);
        let git_dir = if bare {
            repo.clone()
        } else {
            repo.join(".git")
        };
        // The state without the setting, whatever `init` has written.
        run(&repo, &["config", "--unset-all", "core.logAllRefUpdates"]);
        ok(&repo, &["remote", "add", "up", "../up"]);
        Self {
            _tmp: tmp,
            repo,
            git_dir,
        }
    }

    fn fetch(&self) -> Output {
        let new = "new:refs/remotes/up/new";
        run(&self.repo, &["fetch", "-q", "up", "main:refs/x/y", new])
    }

    /// The refs that have an entry after a fetch.
    fn logged(&self) -> Vec<&'static str> {
        let out = self.fetch();
        assert!(out.status.success(), "{out:?}");
        let has_entry = |name: &&str| {
            let log = std::fs::read_to_string(self.git_dir.join("logs").join(name));
            log.is_ok_and(|text| text.lines().count() == 1)
        };
        let names = BRANCHES.into_iter().chain(OTHERS);
        names.filter(has_entry).collect()
    }

    fn set(&self, value: &str) {
        ok(&self.repo, &["config", "core.logAllRefUpdates", value]);
    }

    fn make_log(&self, name: &str) {
        let log = self.git_dir.join("logs").join(name);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(log, "").unwrap();
    }
}

#[test]
fn a_repository_with_a_work_tree_logs_branches() {
    assert_eq!(Fixture::new(false).logged(), BRANCHES);
}

#[test]
fn a_bare_repository_logs_nothing_by_itself() {
    assert!(Fixture::new(true).logged().is_empty());
}

#[test]
fn the_setting_goes_first() {
    for bare in [false, true] {
        for (value, logged) in [
            ("false", &[][..]),
            ("true", &BRANCHES[..]),
            ("Always", &[BRANCHES, OTHERS].concat()[..]),
        ] {
            let f = Fixture::new(bare);
            f.set(value);
            assert_eq!(f.logged(), logged, "{value}, bare: {bare}");
        }
    }
}

#[test]
fn a_log_that_exists_gets_its_entry() {
    let f = Fixture::new(false);
    f.set("false");
    f.make_log(BRANCHES[0]);
    f.make_log(OTHERS[0]);
    assert_eq!(f.logged(), [BRANCHES[0], OTHERS[0]]);
}

#[test]
fn another_value_is_an_error() {
    let f = Fixture::new(false);
    f.set("some");
    let out = f.fetch();
    let text = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(128), "{text}");
    let why = "fatal: bad boolean config value 'some' for 'core.logallrefupdates'";
    assert!(text.contains(why), "{text}");
    assert!(!f.git_dir.join("refs/remotes/up").exists());
}
