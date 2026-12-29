//! `merge` with names that are no commits, on a branch without a commit, and the order in
//! which it refuses. The answers are those of git 2.43.0 and 2.56.1; every case runs with
//! arks and, where it is installed, with stock git.
//!
//! Git behaviour: git-merge(1) <https://git-scm.com/docs/git-merge>, git-read-tree(1)
//! <https://git-scm.com/docs/git-read-tree>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(tool: &str, dir: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(tool)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .expect("run");
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace("\r\n", "\n");
    (
        out.status.code().unwrap(),
        text(out.stdout),
        text(out.stderr),
    )
}

fn tools() -> Vec<&'static str> {
    // arks-oracle: stock git is invoked strictly as a test oracle.
    if Command::new("git").arg("--version").output().is_ok() {
        vec![env!("CARGO_BIN_EXE_arks"), "git"]
    } else {
        eprintln!("SKIP oracle half: no stock git");
        vec![env!("CARGO_BIN_EXE_arks")]
    }
}

struct Repo {
    tool: &'static str,
    dir: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Repo {
    /// `old` has the files `f` and `d/x`; `side` and `alt` change it; `main` changes `f`
    /// otherwise and `ahead` follows it. `blob` is a tag of a file.
    fn new(tool: &'static str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("r");
        fs::create_dir_all(dir.join("d")).unwrap();
        let r = Self {
            tool,
            dir,
            _tmp: tmp,
        };
        r.ok(&["init", "-q", "-b", "main"]);
        r.ok(&["config", "core.autocrlf", "false"]);
        r.write("d/x", "1\n");
        r.commit("f", "1\n");
        r.ok(&["branch", "old"]);
        for (branch, file, text) in [("side", "f", "3\n"), ("alt", "k", "9\n")] {
            r.ok(&["checkout", "-q", "-b", branch, "old"]);
            r.commit(file, text);
        }
        r.ok(&["checkout", "-q", "main"]);
        r.commit("f", "4\n");
        r.ok(&["checkout", "-q", "-b", "ahead"]);
        r.commit("g", "6\n");
        r.ok(&["checkout", "-q", "main"]);
        r.ok(&["tag", "blob", "main:f"]);
        r
    }

    /// The same, on the branch `new` that has no commit.
    fn unborn(tool: &'static str) -> Self {
        let r = Self::new(tool);
        r.ok(&["checkout", "-q", "--orphan", "new"]);
        r.ok(&["rm", "-rqf", "."]);
        r
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = run(self.tool, &self.dir, args);
        assert_eq!(code, 0, "{} {args:?}: {out}{err}", self.tool);
        out.trim().to_string()
    }

    fn commit(&self, file: &str, text: &str) {
        self.write(file, text);
        self.ok(&["add", "."]);
        self.ok(&["commit", "-qm", text]);
    }

    /// `command` ends with `code` and says `error`.
    fn answers(&self, command: &str, code: i32, error: &str) {
        self.answers_in("", command, code, error);
    }

    /// The same, started in the directory `at`.
    fn answers_in(&self, at: &str, command: &str, code: i32, error: &str) {
        let args: Vec<&str> = command.split(' ').collect();
        let (status, out, err) = run(self.tool, &self.dir.join(at), &args);
        let what = format!("{} {command}: {out}", self.tool);
        assert_eq!((status, err.trim_end()), (code, error), "{what}");
    }
}

#[test]
fn a_name_that_is_no_commit_ends_with_1() {
    let nothing = "merge: nothing - not something we can merge";
    let blob = "error: blob: expected commit type, but the object dereferences to blob type\nmerge: blob - not something we can merge";
    for tool in tools() {
        for r in [Repo::new(tool), Repo::unborn(tool)] {
            for (command, error) in [
                ("merge nothing", nothing),
                ("merge -- nothing", nothing),
                ("merge side nothing", nothing),
                ("merge nothing side", nothing),
                ("merge nothing other", nothing),
                ("merge -s ours nothing", nothing),
                ("merge --ff-only nothing", nothing),
                ("merge --autostash nothing", nothing),
                ("merge blob", blob),
                ("merge side blob", blob),
            ] {
                r.answers(command, 1, error);
            }
        }
    }
}

#[test]
fn a_name_after_two_dashes_is_merged() {
    for tool in tools() {
        let r = Repo::new(tool);
        r.answers("merge -q -- ahead", 0, "");
        assert_eq!(r.ok(&["rev-parse", "HEAD"]), r.ok(&["rev-parse", "ahead"]));
    }
}

/// Unmerged files come first, then the merge, then the pick that is not concluded, and the
/// names last.
#[test]
fn the_order_of_the_refusals() {
    let unmerged = "error: Merging is not possible because you have unmerged files.\nhint: Fix them up in the work tree, and then use 'git add/rm <file>'\nhint: as appropriate to mark resolution and make a commit.\nfatal: Exiting because of an unresolved conflict.";
    let open = |what: &str, file: &str| {
        format!(
            "fatal: You have not concluded your {what} ({file} exists).\nPlease, commit your changes before you merge."
        )
    };
    for tool in tools() {
        for (operation, what, file) in [
            ("merge", "merge", "MERGE_HEAD"),
            ("cherry-pick", "cherry-pick", "CHERRY_PICK_HEAD"),
        ] {
            let r = Repo::new(tool);
            let (code, ..) = run(tool, &r.dir, &[operation, "side"]);
            assert_eq!(code, 1);
            let commands = [
                "merge nothing",
                "merge main",
                "merge alt nothing",
                "merge --squash alt",
            ];
            for command in commands {
                r.answers(command, 128, unmerged);
            }
            r.write("f", "both\n");
            r.ok(&["add", "f"]);
            for command in commands {
                r.answers(command, 128, &open(what, file));
            }
        }
        let r = Repo::new(tool);
        run(tool, &r.dir, &["merge", "side"]);
        r.write("f", "both\n");
        r.ok(&["add", "f"]);
        let head = r.ok(&["rev-parse", "side"]);
        r.write(".git/CHERRY_PICK_HEAD", &format!("{head}\n"));
        r.answers("merge nothing", 128, &open("merge", "MERGE_HEAD"));
    }
}

#[test]
fn a_branch_without_a_commit_starts_at_the_name() {
    for tool in tools() {
        for (command, tip) in [
            ("merge old", "old"),
            ("merge -- old", "old"),
            ("merge --ff-only old", "old"),
            ("merge --no-commit -s ours -m text old", "old"),
            ("merge --autostash old", "old"),
            ("merge old side", "side"),
            ("merge old old", "old"),
        ] {
            let r = Repo::unborn(tool);
            r.write("z", "mine\n");
            r.ok(&["add", "z"]);
            r.answers(command, 0, "");
            assert_eq!(r.ok(&["rev-parse", "new"]), r.ok(&["rev-parse", tip]));
            assert_eq!(r.ok(&["status", "--porcelain"]), "A  z", "{tool} {command}");
            assert_eq!(r.read("d/x"), "1\n");
            for log in ["HEAD", "refs/heads/new"] {
                let log = r.read(&format!(".git/logs/{log}"));
                assert!(log.ends_with("\tinitial pull\n"), "{tool}: {log}");
            }
        }
        let many = "fatal: Can merge only exactly one commit into empty head";
        let squash = "fatal: Squash commit into empty head not supported yet";
        let no_ff = "fatal: Non-fast-forward commit does not make sense into an empty head";
        let r = Repo::unborn(tool);
        for (command, error) in [
            ("merge side alt", many),
            ("merge --verify-signatures side alt", many),
            ("merge --squash nothing", squash),
            ("merge --no-ff --verify-signatures side", no_ff),
        ] {
            r.answers(command, 128, error);
        }
        assert_eq!(r.ok(&["status", "--porcelain"]), "");
    }
}

/// What is in the work tree or the index before, and what `merge old` says to it.
#[test]
fn files_in_the_way_of_the_first_commit() {
    let untracked = |place: &str| {
        format!("error: Untracked working tree file '{place}' would be overwritten by merge.")
    };
    let staged = "error: Entry 'f' would be overwritten by merge. Cannot merge.".to_string();
    let lost = "error: Updating 'f' would lose untracked files in it".to_string();
    // The file, its text, is it staged, the pattern that ignores it, the refusal.
    let cases = [
        ("f", "mine\n", false, "", untracked("f")),
        ("f", "1\n", false, "", untracked("f")),
        ("d", "mine\n", false, "", untracked("d")),
        ("d", "mine\n", true, "", untracked("d")),
        ("f/z", "mine\n", false, "", lost),
        ("f", "mine\n", true, "", staged),
        ("f", "1\n", true, "", String::new()),
        ("f/z", "mine\n", true, "", String::new()),
        ("f", "mine\n", false, "f", String::new()),
        ("d", "mine\n", false, "d", String::new()),
        ("f/z", "mine\n", false, "z", String::new()),
        ("f/z", "mine\n", false, "f/", String::new()),
    ];
    for tool in tools() {
        for (file, text, add, ignored, refusal) in &cases {
            let r = Repo::unborn(tool);
            // With `true`, as on Windows and macOS, git goes on over a staged `d`.
            r.ok(&["config", "core.ignorecase", "false"]);
            r.write(".git/info/exclude", ignored);
            r.write(file, text);
            if *add {
                r.ok(&["add", file]);
            }
            let before = r.ok(&["status", "--porcelain"]);
            if refusal.is_empty() {
                r.answers("merge old", 0, "");
                assert_eq!(r.ok(&["status", "--porcelain"]), "", "{tool} {file}");
                assert_eq!(r.ok(&["ls-files"]), "d/x\nf");
                assert_eq!((r.read("f"), r.read("d/x")), ("1\n".into(), "1\n".into()));
            } else {
                let error = format!("{refusal}\nfatal: read-tree failed");
                r.answers("merge old", 128, &error);
                assert_eq!(r.ok(&["status", "--porcelain"]), before);
                assert_eq!(r.read(file), *text);
            }
        }
    }
}

/// `f` is a directory with staged files, and `old` has a file there.
#[test]
fn a_staged_directory_gives_way_when_nothing_in_it_is_edited() {
    let edited = "error: Entry 'f/z' not uptodate. Cannot merge.\nfatal: read-tree failed";
    let other = "error: Untracked working tree file 'd' would be overwritten by merge.\nfatal: read-tree failed";
    // The edit, a file beside it that is ignored, another file in the way.
    let cases = [
        ("", "", "", ""),
        ("", "f/i", "", ""),
        ("more\n", "", "", edited),
        ("more\n", "f/i", "", edited),
        ("", "", "d", other),
        ("", "f/i", "d", other),
    ];
    for tool in tools() {
        for start in ["", "f"] {
            // git cannot remove the directory that it was started in on Windows.
            if cfg!(windows) && tool == "git" && start == "f" {
                continue;
            }
            for (edit, ignored, in_the_way, refusal) in cases {
                let r = Repo::unborn(tool);
                r.write(".git/info/exclude", "i\n");
                r.write("f/y", "y\n");
                r.write("f/z", "z\n");
                r.ok(&["add", "f"]);
                r.write("f/z", &format!("z\n{edit}"));
                for file in [ignored, in_the_way] {
                    if !file.is_empty() {
                        r.write(file, "mine\n");
                    }
                }
                let state = || {
                    let status = r.ok(&["status", "--porcelain", "--ignored"]);
                    let texts = ["f/y", "f/z", "f/i", "d"].map(|file| r.read(file));
                    (status, r.ok(&["ls-files", "-s"]), texts)
                };
                let before = state();
                if refusal.is_empty() {
                    r.answers_in(start, "merge old", 0, "");
                    assert_eq!(r.ok(&["status", "--porcelain"]), "", "{tool} {start}");
                    assert_eq!(r.ok(&["ls-files"]), "d/x\nf");
                    assert_eq!(r.read("f"), "1\n");
                } else {
                    r.answers_in(start, "merge old", 128, refusal);
                    assert_eq!(state(), before, "{tool} {start} {refusal}");
                }
            }
        }
    }
}

#[test]
fn a_staged_directory_without_its_file_gives_way() {
    for tool in tools() {
        let r = Repo::unborn(tool);
        r.write("f/z", "z\n");
        r.ok(&["add", "f"]);
        fs::remove_file(r.dir.join("f/z")).unwrap();
        r.answers("merge old", 0, "");
        assert_eq!(r.read("f"), "1\n");
    }
}
