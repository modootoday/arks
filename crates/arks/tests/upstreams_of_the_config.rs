//! What the configuration names is taken: the refs that a fetch marks for the merge.
//!
//! Sources: <https://git-scm.com/docs/git-pull> (DEFAULT BEHAVIOUR),
//! and runs of git 2.43.0 and 2.56.1.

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
