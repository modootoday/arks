//! git knows the tree without entries although its object is not stored: `git commit
//! --allow-empty` on an empty index does not write it. Every command reads such a commit.
//!
//! Sources: <https://git-scm.com/docs/git-cat-file>, <https://git-scm.com/docs/git-fsck>,
//! <https://git-scm.com/docs/git-repack>, and runs of git 2.43.0 and 2.56.1.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use tempfile::TempDir;

type Output = (Option<i32>, String, String);

/// `r` with the branch main, which has the file `a`, and on top of it the branch gone,
/// whose tree is empty and not stored.
struct Place {
    tmp: TempDir,
    format: &'static str,
    tree: String,
    blob: String,
    gone: String,
}

impl Place {
    fn new(format: &'static str) -> Self {
        let mut place = Self {
            tmp: TempDir::new().unwrap(),
            format,
            tree: String::new(),
            blob: String::new(),
            gone: String::new(),
        };
        place.init("r", &["-b", "main"]);
        place.tree = place.fed("r", &["hash-object", "-t", "tree", "--stdin"], "");
        place.blob = place.fed("r", &["hash-object", "--stdin"], "");
        std::fs::write(place.at("r/a"), "a\n").unwrap();
        place.ok("r", &["add", "a"]);
        place.ok("r", &["commit", "-q", "-m", "one"]);
        let one = place.ok("r", &["rev-parse", "HEAD"]);
        let who = "t <t@example.com> 1700000000 +0000";
        let commit = format!(
            "tree {}\nparent {one}\nauthor {who}\ncommitter {who}\n\ngone\n",
            place.tree
        );
        let write = ["hash-object", "-w", "-t", "commit", "--stdin"];
        place.gone = place.fed("r", &write, &commit);
        place.ok("r", &["update-ref", "refs/heads/gone", &place.gone]);
        assert!(!place.has_the_tree("r"), "the tree must not be stored");
        place
    }

    /// The same in a repository of each hash.
    fn both(check: impl Fn(&Self)) {
        for format in ["sha1", "sha256"] {
            check(&Self::new(format));
        }
    }

    fn init(&self, dir: &str, more: &[&str]) {
        let format = format!("--object-format={}", self.format);
        let args = [&["init", "-q", &format], more, &[dir]].concat();
        self.ok(".", &args);
    }

    fn at(&self, path: &str) -> PathBuf {
        self.tmp.path().join(path)
    }

    fn run(&self, dir: &str, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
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
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that reads nothing may have ended already.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    }

    fn fed(&self, dir: &str, args: &[&str], input: &str) -> String {
        let (code, out, err) = self.run(dir, args, input);
        assert_eq!(code, Some(0), "{} {args:?}: {out}\n{err}", self.format);
        out
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        self.fed(dir, args, "")
    }

    fn has_the_tree(&self, dir: &str) -> bool {
        let list = ["cat-file", "--batch-all-objects", "--batch-check"];
        self.ok(dir, &list).contains(&self.tree)
    }

    fn files(&self, dir: &str) -> Vec<String> {
        let names = std::fs::read_dir(self.at(dir)).unwrap();
        let names = names.map(|e| e.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| !name.starts_with('.')).collect();
        names.sort();
        names
    }
}

#[test]
fn cat_file_knows_the_empty_tree_and_not_the_empty_blob() {
    Place::both(|p| {
        let tree = p.tree.as_str();
        p.ok("r", &["cat-file", "-e", tree]);
        assert_eq!(p.ok("r", &["cat-file", "-t", "gone^{tree}"]), "tree");
        assert_eq!(p.ok("r", &["cat-file", "-s", tree]), "0");
        assert_eq!(p.ok("r", &["cat-file", "-p", tree]), "");
        let names = format!("{tree}\n{}\n", p.blob);
        assert_eq!(
            p.fed("r", &["cat-file", "--batch-check"], &names),
            format!("{tree} tree 0\n{} missing", p.blob)
        );
        let (code, ..) = p.run("r", &["cat-file", "-e", &p.blob], "");
        assert_eq!(code, Some(1));
        assert!(!p.has_the_tree("r"), "a list of what is stored has no more");
    });
}

#[test]
fn a_name_of_the_other_hash_is_not_known() {
    let (sha1, sha256) = (Place::new("sha1"), Place::new("sha256"));
    for (place, other) in [(&sha1, &sha256), (&sha256, &sha1)] {
        let (code, ..) = place.run("r", &["cat-file", "-t", &other.tree], "");
        assert_ne!(code, Some(0));
    }
}

#[test]
fn the_history_shows_what_the_commit_took_away() {
    Place::both(|p| {
        let log = ["log", "--name-status", "--format=%s", "gone"];
        assert_eq!(p.ok("r", &log), "gone\n\nD\ta\none\n\nA\ta");
        for command in [
            &["show", "--format=%s", "gone"][..],
            &["diff", "main", "gone"],
            &["format-patch", "-1", "--stdout", "gone"],
        ] {
            let out = p.ok("r", command);
            assert!(
                out.contains("deleted file mode 100644"),
                "{command:?}: {out}"
            );
        }
        assert_eq!(p.ok("r", &["ls-tree", "gone"]), "");
        let entries = p.ok("r", &["diff-tree", "-r", "--name-status", &p.tree, "main"]);
        assert_eq!(entries, "A\ta");
    });
}

#[test]
fn the_work_tree_goes_there_and_back() {
    Place::both(|p| {
        for (command, files) in [
            (&["checkout", "-q", "gone"][..], &[][..]),
            (&["checkout", "-q", "main"], &["a"]),
            (&["reset", "-q", "--hard", "gone"], &[]),
            (&["status", "--short"], &[]),
        ] {
            assert_eq!(p.ok("r", command), "", "{command:?}");
            assert_eq!(p.files("r"), files, "{command:?}");
        }
    });
}

#[test]
fn a_merge_takes_the_deletion() {
    Place::both(|p| {
        p.ok("r", &["checkout", "-q", "-b", "side"]);
        std::fs::write(p.at("r/b"), "b\n").unwrap();
        p.ok("r", &["add", "b"]);
        p.ok("r", &["commit", "-q", "-m", "side"]);
        p.ok("r", &["merge", "-q", "-m", "both", "gone"]);
        assert_eq!(p.files("r"), ["b"]);
    });
}

#[test]
fn fsck_names_it_and_a_new_pack_holds_it() {
    for command in [&["repack", "-a", "-d", "-q"][..], &["gc", "-q"]] {
        Place::both(|p| {
            let (code, out, _) = p.run("r", &["fsck"], "");
            assert_eq!((code, out), (Some(2), format!("missing tree {}", p.tree)));
            p.ok("r", command);
            assert!(p.has_the_tree("r"), "{command:?}");
            p.ok("r", &["fsck"]);
        });
    }
}

#[test]
fn other_repositories_get_it() {
    Place::both(|p| {
        p.init("pushed", &["--bare"]);
        p.ok("r", &["push", "-q", "../pushed", "gone"]);
        p.init("fetched", &["--bare"]);
        p.ok("fetched", &["fetch", "-q", "../r", "gone:gone"]);
        p.ok("r", &["bundle", "create", "-q", "../b", "gone"]);
        p.ok(".", &["clone", "-q", "--bare", "b", "unbundled"]);
        for dir in ["pushed", "fetched", "unbundled"] {
            assert_eq!(p.ok(dir, &["rev-parse", "gone"]), p.gone, "{dir}");
            assert!(p.has_the_tree(dir), "{dir}");
            p.ok(dir, &["fsck"]);
        }
    });
}

#[test]
fn rev_list_and_archive_go_through() {
    Place::both(|p| {
        let list = p.ok("r", &["rev-list", "--objects", "gone"]);
        assert_eq!(
            list.lines().filter(|line| line.contains(&p.tree)).count(),
            1
        );
        p.ok("r", &["archive", "-o", "../x.tar", "gone"]);
        assert!(p.at("x.tar").metadata().unwrap().len() > 0);
    });
}

#[test]
fn a_tree_and_a_commit_may_name_it() {
    Place::both(|p| {
        p.ok("r", &["commit-tree", "-m", "x", &p.tree]);
        let input = format!(
            "commit refs/heads/new\ncommitter t <t@example.com> 1700000000 +0000\ndata 2\nx\n\
             M 040000 {} d\nM 100644 inline y\ndata 2\ny\n\n",
            p.tree
        );
        p.fed("r", &["fast-import", "--quiet"], &input);
        assert_eq!(p.ok("r", &["ls-tree", "-r", "--name-only", "new"]), "y");
        let (code, ..) = p.run("r", &["commit-tree", "-m", "x", &p.blob], "");
        assert_eq!(code, Some(128));
    });
}
