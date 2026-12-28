//! What the configuration names is taken: the refs that a fetch marks for the merge, the branch
//! of a remote for a new work tree, and the newest commit for a submodule that `deinit` has kept.
//!
//! Sources: <https://git-scm.com/docs/git-pull> (DEFAULT BEHAVIOUR),
//! <https://git-scm.com/docs/git-worktree> (`add`, `--guess-remote`),
//! <https://git-scm.com/docs/git-submodule> (`update --remote`), and runs of git 2.43.0 and 2.56.1.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

struct Place {
    tmp: TempDir,
}

impl Place {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        Self { tmp }
    }

    /// `r` with the branches main, topic and zed, one on top of the other, and the empty `c`,
    /// whose remote `o` is `r` with these refspecs.
    fn with_remote(refspecs: &[&str]) -> Self {
        let place = Self::new();
        place.ok(".", &["init", "-q", "-b", "main", "r"]);
        for branch in ["main", "topic", "zed"] {
            place.ok("r", &["checkout", "-q", "-B", branch]);
            place.commit("r", branch);
        }
        place.ok("r", &["checkout", "-q", "main"]);
        place.ok(".", &["init", "-q", "-b", "main", "c"]);
        place.ok("c", &["config", "remote.o.url", "../r"]);
        for refspec in refspecs {
            place.ok("c", &["config", "--add", "remote.o.fetch", refspec]);
        }
        place
    }

    /// `c`, a clone of `src`, which has the branch topic beside main.
    fn cloned() -> Self {
        let place = Self::new();
        place.ok(".", &["init", "-q", "-b", "main", "src"]);
        place.commit("src", "one");
        place.ok("src", &["checkout", "-q", "-b", "topic"]);
        place.commit("src", "topic");
        place.ok("src", &["checkout", "-q", "main"]);
        place.ok(".", &["clone", "-q", "src", "c"]);
        place
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    fn run(&self, dir: &str, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(["-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(self.at(dir))
            .env("ARKS_PERSONALITY", "git")
            .env("HOME", self.tmp.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
            )
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        let (code, out, said) = self.run(dir, args);
        assert_eq!(code, Some(0), "{args:?}: {said}");
        out
    }

    fn commit(&self, dir: &str, subject: &str) {
        self.ok(dir, &["commit", "-q", "--allow-empty", "-m", subject]);
    }

    fn last_subject(&self, dir: &str) -> String {
        self.ok(dir, &["log", "-1", "--format=%s"]).trim().into()
    }

    /// The refs in `FETCH_HEAD`: `+` before one for the merge, `-` before another.
    fn fetched(&self) -> Vec<String> {
        let text = fs::read_to_string(self.at("c/.git/FETCH_HEAD")).unwrap();
        let entry = |line: &str| {
            let mut fields = line.split('\t').skip(1);
            let sign = match fields.next() {
                Some("") => '+',
                _ => '-',
            };
            let name = fields.next().unwrap().split('\'').nth(1).unwrap_or("HEAD");
            format!("{sign}{name}")
        };
        text.lines().map(entry).collect()
    }
}

/// Without `branch.<name>.merge` the first refspec counts, unless it is a pattern.
#[test]
fn the_first_refspec_is_for_the_merge() {
    let topic = "+refs/heads/topic:refs/remotes/o/topic";
    let main = "+refs/heads/main:refs/remotes/o/main";
    let all = "+refs/heads/*:refs/remotes/o/*";
    for (refspecs, wanted) in [
        (vec![topic, main], vec!["+topic", "-main"]),
        (vec!["topic", "main"], vec!["+topic", "-main"]),
        (vec!["HEAD", "main"], vec!["+HEAD", "-main"]),
        (vec![topic, all], vec!["+topic", "-main", "-zed"]),
        (vec![all, topic], vec!["-main", "-topic", "-zed"]),
    ] {
        let place = Place::with_remote(&refspecs);
        place.ok("c", &["fetch", "-q", "o"]);
        assert_eq!(place.fetched(), wanted, "{refspecs:?}");
    }
    let place = Place::with_remote(&[topic, main]);
    place.ok("c", &["pull", "-q", "o"]);
    assert_eq!(place.last_subject("c"), "topic");
}

/// Each value of `branch.<name>.merge` counts, also one that no refspec fetches.
#[test]
fn every_configured_branch_is_for_the_merge() {
    let all = "+refs/heads/*:refs/remotes/o/*";
    for (refspec, values, wanted) in [
        (
            all,
            vec!["refs/heads/main", "refs/heads/zed"],
            vec!["+main", "+zed", "-topic"],
        ),
        (all, vec!["zed"], vec!["+zed", "-main", "-topic"]),
        ("topic", vec!["refs/heads/zed"], vec!["+zed", "-topic"]),
    ] {
        let place = Place::with_remote(&[refspec]);
        place.ok("c", &["config", "branch.main.remote", "o"]);
        for value in &values {
            place.ok("c", &["config", "--add", "branch.main.merge", value]);
        }
        place.ok("c", &["fetch", "-q"]);
        assert_eq!(place.fetched(), wanted, "{refspec} {values:?}");
        // They are none of another remote's.
        place.ok("c", &["config", "branch.main.remote", "other"]);
        place.ok("c", &["fetch", "-q", "o"]);
        assert!(place.fetched().iter().all(|name| name.starts_with('-')));
    }
}

#[test]
fn a_work_tree_starts_at_the_branch_of_the_remote() {
    for args in [
        vec!["worktree", "add", "-q", "--guess-remote", "../topic"],
        vec![
            "-c",
            "worktree.guessRemote=true",
            "worktree",
            "add",
            "-q",
            "../topic",
        ],
        // A name that only a remote has needs no setting.
        vec!["worktree", "add", "-q", "../topic", "topic"],
    ] {
        let place = Place::cloned();
        place.ok("c", &args);
        assert_eq!(place.last_subject("topic"), "topic", "{args:?}");
        let upstream = ["for-each-ref", "--format=%(upstream)", "refs/heads/topic"];
        let upstream = place.ok("topic", &upstream);
        assert_eq!(upstream, "refs/remotes/origin/topic\n", "{args:?}");
    }
    for (args, upstream) in [
        (vec!["--guess-remote", "--no-track", "../topic"], "topic"),
        (vec!["--no-guess-remote", "../topic"], "one"),
        (vec!["../topic"], "one"),
    ] {
        let place = Place::cloned();
        let all: Vec<&str> = ["worktree", "add", "-q"].into_iter().chain(args).collect();
        place.ok("c", &all);
        assert_eq!(place.last_subject("topic"), upstream, "{all:?}");
        let set = place.run("c", &["config", "branch.topic.merge"]);
        assert_eq!(set.0, Some(1), "{all:?}: {set:?}");
    }
}

/// `checkout.defaultRemote` decides between two remotes with the branch.
#[test]
fn a_work_tree_of_two_remotes() {
    let place = Place::cloned();
    place.ok("c", &["remote", "add", "z", "../src"]);
    place.ok("c", &["fetch", "-q", "z"]);
    let (code, _, said) = place.run("c", &["worktree", "add", "../topic", "topic"]);
    assert_eq!(code, Some(128), "{said}");
    assert!(!place.at("topic").exists());
    place.ok("c", &["config", "checkout.defaultRemote", "z"]);
    place.ok("c", &["worktree", "add", "-q", "../topic", "topic"]);
    let upstream = ["for-each-ref", "--format=%(upstream)", "refs/heads/topic"];
    assert_eq!(place.ok("topic", &upstream), "refs/remotes/z/topic\n");
}

/// The repository of the submodule stays in `.git/modules`; `--remote` asks for new commits all
/// the same.
#[test]
fn a_submodule_that_comes_back_is_fetched() {
    for (option, wanted) in [("--remote", "newer"), ("--no-fetch", "old")] {
        let place = Place::new();
        place.ok(".", &["init", "-q", "-b", "main", "src"]);
        place.commit("src", "old");
        place.ok(".", &["init", "-q", "-b", "main", "top"]);
        let source = place.at("src").display().to_string().replace('\\', "/");
        place.ok("top", &["submodule", "--quiet", "add", &source, "m"]);
        place.ok("top", &["commit", "-q", "-m", "one"]);
        place.commit("src", "newer");
        place.ok("top", &["submodule", "--quiet", "deinit", "-f", "m"]);
        let update = [
            "submodule",
            "--quiet",
            "update",
            "--init",
            "--remote",
            option,
        ];
        place.ok("top", &update);
        assert_eq!(place.last_subject("top/m"), wanted, "{option}");
    }
}
