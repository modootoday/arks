//! `e` in the commands with `-p`: an edited hunk is taken when it fits, and else nothing changes.
//! Compared with git.
//!
//! Cite: <https://git-scm.com/docs/git-add#_editing_patches>.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const AGAIN: &str = "Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ";
const OLD: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n15\n16\n17\n18\n19\n20\n";
const COMMANDS: [&[&str]; 6] = [
    &["add", "-p"],
    &["stash", "push", "-p"],
    &["reset", "-p"],
    &["checkout", "-p"],
    &["restore", "-p"],
    &["checkout", "-p", "HEAD"],
];

struct Ended {
    code: Option<i32>,
    out: String,
    err: String,
}

struct Repo(tempfile::TempDir);

impl Repo {
    /// Lines 5, 7 and 15 have another text now: two hunks, and the first can be split.
    fn new(command: &[&str]) -> Self {
        let it = Self(tempfile::tempdir().unwrap());
        it.git(&["init", "-q", "-b", "main"]);
        it.git(&["config", "core.autocrlf", "false"]);
        it.write("f", OLD);
        it.git(&["add", "f"]);
        it.git(&["commit", "-qm", "base"]);
        it.write("f", &new());
        if command[0] == "reset" {
            it.git(&["add", "f"]);
        }
        it
    }

    fn dir(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.dir().join(name), text).unwrap();
    }

    fn file(&self) -> String {
        fs::read_to_string(self.dir().join("f")).unwrap()
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        for role in ["AUTHOR", "COMMITTER"] {
            command.env(format!("GIT_{role}_NAME"), "A");
            command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        }
        command
            .current_dir(self.dir())
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.dir().join("no-config"));
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.command("git").args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run `command` with the answers; the editor leaves `hunk` in the file.
    fn ask(&self, command: &[&str], answers: &str, hunk: &str) -> Ended {
        self.write(".git/edited", hunk);
        self.ask_with(command, answers, "cp .git/edited")
    }

    fn ask_with(&self, command: &[&str], answers: &str, editor: &str) -> Ended {
        self.run(env!("CARGO_BIN_EXE_arks"), command, answers, editor)
    }

    fn run(&self, program: &str, command: &[&str], answers: &str, editor: &str) -> Ended {
        let mut child = self
            .command(program)
            .args(command)
            .env("GIT_EDITOR", editor)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(answers.as_bytes());
        let out = child.wait_with_output().unwrap();
        Ended {
            code: out.status.code(),
            out: String::from_utf8(out.stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
        }
    }

    /// Neither the file, nor the index, nor the stash changed.
    fn assert_untouched(&self, command: &[&str]) {
        let index = if command[0] == "reset" {
            new()
        } else {
            OLD.to_owned()
        };
        assert_eq!(self.file(), new(), "{command:?}");
        assert_eq!(self.git(&["show", ":f"]), index, "{command:?}");
        assert_eq!(self.git(&["stash", "list"]), "", "{command:?}");
    }
}

fn new() -> String {
    OLD.replace("4\n5\n6\n7\n", "4\nfive\n6\nseven\n")
        .replace("\n15\n", "\nfifteen\n")
}

/// The first hunk with the lines between `4` and `8`, and the line that holds its ranges.
fn hunk(header: &str, middle: &str) -> String {
    format!("{header} 2\n 3\n 4\n{middle} 8\n 9\n 10\n")
}

const HEADER: &str = "@@ -2,9 +2,9 @@\n";

#[test]
fn a_hunk_that_does_not_fit_changes_nothing() {
    let cases = [
        // Another context line, one that is gone, and one too many.
        (
            hunk(HEADER, "-5\n+five\n x\n-7\n+seven\n"),
            "patch failed: f:2",
        ),
        (hunk(HEADER, "-5\n+five\n-7\n+seven\n"), "patch failed: f:2"),
        (
            hunk("", "-5\n+five\n 6\n 6\n-7\n+seven\n"),
            "patch failed: f:2",
        ),
        // Text that is no hunk.
        (
            hunk(HEADER, "-5\n+five\nfoo\n-7\n+seven\n"),
            "corrupt patch at",
        ),
        (hunk(HEADER, " 5\n 6\n 7\n"), "corrupt patch at"),
        (
            hunk("@@ junk\n", "-5\n+five\n 6\n-7\n+seven\n"),
            "could not parse hunk header '@@ junk'",
        ),
    ];
    for command in COMMANDS {
        for (text, why) in &cases {
            let it = Repo::new(command);
            let ended = it.ask(command, "e\nn\nn\nn\n", text);
            assert_eq!(ended.out.matches(AGAIN).count(), 1, "{command:?} {text}");
            assert!(ended.err.contains(why), "{command:?} {text}: {}", ended.err);
            it.assert_untouched(command);
        }
    }
}

#[test]
fn a_hunk_saved_without_its_last_line_end_changes_nothing() {
    let first = hunk(HEADER, "-5\n+five\n 6\n-7\n+seven\n");
    let second = "@@ -12,7 +12,7 @@\n 12\n 13\n 14\n-15\n+fifteen\n 16\n 17\n 18\n";
    let mark = "\\ No newline at end of file\n";
    let marked = hunk(HEADER, &format!("-5\n+five\n{mark} 6\n-7\n+seven\n"));
    // The hunk with another one behind it, and the last one.
    for (answers, text, why) in [
        ("e\nn\nn\nn\n", &*first, "patch failed: f:2"),
        ("e\nn\nn\nn\n", &*marked, "patch failed: f:2"),
        ("n\ne\nn\nn\n", second, "corrupt patch at"),
    ] {
        let text = text.trim_end();
        for command in COMMANDS {
            for program in ["git", env!("CARGO_BIN_EXE_arks")] {
                let it = Repo::new(command);
                it.write(".git/edited", text);
                let ended = it.run(program, command, answers, "cp .git/edited");
                assert_eq!(ended.out.matches(AGAIN).count(), 1, "{program} {command:?}");
                let err = &ended.err;
                assert!(err.contains(why), "{program} {command:?} {text}: {err}");
                it.assert_untouched(command);
            }
        }
    }
    // A line in the middle without its line end does not fit the file either.
    for command in [
        &["reset", "-p"][..],
        &["checkout", "-p"],
        &["restore", "-p"],
    ] {
        for program in ["git", env!("CARGO_BIN_EXE_arks")] {
            let it = Repo::new(command);
            it.write(".git/edited", &marked);
            let ended = it.run(program, command, "e\nn\nn\nn\n", "cp .git/edited");
            assert!(ended.err.contains("patch failed: f:2"), "{}", ended.err);
            it.assert_untouched(command);
        }
    }
}

#[test]
fn another_answer_asks_again_and_yes_edits_again() {
    let bad = hunk(HEADER, "-5\n+five\n x\n-7\n+seven\n");
    for command in COMMANDS {
        for (answers, asked) in [("e\ny\nn\nn\nn\n", 2), ("e\nq\n\nN\nn\nn\n", 3), ("e\n", 1)] {
            let it = Repo::new(command);
            let ended = it.ask(command, answers, &bad);
            assert_eq!(ended.out.matches(AGAIN).count(), asked, "{command:?}");
            it.assert_untouched(command);
        }
    }
}

#[test]
fn hunks_chosen_before_are_not_lost_and_not_mixed() {
    // The second hunk does not fit; the first was chosen before it.
    let bad = "@@ -12,8 +12,8 @@\n 12\n x\n 14\n-15\n+fifteen\n 16\n 17\n 18\n";
    let first = OLD.replace("4\n5\n6\n7\n", "4\nfive\n6\nseven\n");
    let second = OLD.replace("\n15\n", "\nfifteen\n");
    let it = Repo::new(&["add"]);
    let ended = it.ask(&["add", "-p"], "y\ne\nn\nn\n", bad);
    assert!(ended.err.contains("patch failed: f:12"), "{}", ended.err);
    assert_eq!(it.git(&["show", ":f"]), first);
    for command in [&["checkout", "-p"][..], &["restore", "-p"]] {
        let it = Repo::new(command);
        it.ask(command, "y\ne\nn\nn\n", bad);
        assert_eq!(it.file(), second, "{command:?}");
    }
    let it = Repo::new(&["stash"]);
    it.ask(&["stash", "push", "-p"], "y\ne\nn\nn\n", bad);
    assert_eq!(it.git(&["show", "stash@{0}:f"]), first);
    assert_eq!(it.file(), second);
}

#[test]
fn a_hunk_without_its_line_of_ranges_is_taken() {
    let first = OLD.replace("4\n5\n6\n7\n", "4\nfive\n6\nseven\n");
    let second = OLD.replace("\n15\n", "\nfifteen\n");
    let whole = "-5\n+five\n 6\n-7\n+seven\n";
    // A wrong place is searched for, and wrong counts do not matter.
    for header in ["", "@@ -12,3 +12,3 @@\n", "@@ -2 +2 @@ words\n"] {
        for command in COMMANDS {
            let it = Repo::new(command);
            if command.contains(&"HEAD") {
                // The hunk must fit the index as well.
                it.git(&["add", "f"]);
            }
            let ended = it.ask(command, "e\nn\n", &hunk(header, whole));
            assert_eq!(ended.code, Some(0), "{command:?} {}", ended.err);
            assert!(!ended.out.contains(AGAIN), "{command:?} {}", ended.err);
            match command[0] {
                "add" => assert_eq!(it.git(&["show", ":f"]), first),
                "reset" => assert_eq!(it.git(&["show", ":f"]), second),
                _ => assert_eq!(it.file(), second, "{command:?}"),
            }
        }
    }
}

#[test]
fn the_side_that_stays_can_be_edited() {
    // `-` lines when changes are discarded, `+` lines when they are added.
    let it = Repo::new(&["checkout"]);
    let text = hunk(HEADER, "-FIVE\n+five\n 6\n-7\n+seven\n");
    it.ask(&["checkout", "-p"], "e\nn\n", &text);
    let file = OLD.replace("4\n5\n", "4\nFIVE\n");
    assert_eq!(it.file(), file.replace("\n15\n", "\nfifteen\n"));

    let it = Repo::new(&["checkout"]);
    let text = hunk(HEADER, "-5\n+FIVE\n 6\n-7\n+seven\n");
    let ended = it.ask(&["checkout", "-p"], "e\nn\nn\nn\n", &text);
    assert!(ended.out.contains(AGAIN));
    it.assert_untouched(&["checkout"]);

    let it = Repo::new(&["add"]);
    it.ask(&["add", "-p"], "e\nn\n", &text);
    let index = OLD.replace("4\n5\n6\n7\n", "4\nFIVE\n6\nseven\n");
    assert_eq!(it.git(&["show", ":f"]), index);
}

#[test]
fn a_stash_that_cannot_be_taken_out_leaves_the_file() {
    let it = Repo::new(&["stash"]);
    let text = hunk(HEADER, "-5\n+FIVE\n 6\n-7\n+seven\n");
    let ended = it.ask(&["stash", "push", "-p"], "e\nn\n", &text);
    assert!(
        ended.out.contains("Saved working directory"),
        "{}",
        ended.out
    );
    assert!(
        ended.err.ends_with(
            "error: patch failed: f:4\nerror: f: patch does not apply\nCannot remove worktree changes\n"
        ),
        "{}",
        ended.err
    );
    // git 2.43.0 ends with 1.
    assert!(matches!(ended.code, Some(128 | 1)), "{:?}", ended.code);
    assert_eq!(it.file(), new());
    let stashed = OLD.replace("4\n5\n6\n7\n", "4\nFIVE\n6\nseven\n");
    assert_eq!(it.git(&["show", "stash@{0}:f"]), stashed);
}

#[test]
fn neighbours_of_a_split_are_checked_together() {
    // The second part shares its first line with the first part.
    let good = "@@ -6,5 +6,5 @@\n 6\n-7\n+SEVEN\n 8\n 9\n 10\n";
    let bad = good.replace(" 6\n", " x\n");
    let it = Repo::new(&["add"]);
    it.ask(&["add", "-p"], "s\ny\ne\nn\n", good);
    let index = OLD.replace("4\n5\n6\n7\n", "4\nfive\n6\nSEVEN\n");
    assert_eq!(it.git(&["show", ":f"]), index);

    let it = Repo::new(&["add"]);
    let ended = it.ask(&["add", "-p"], "s\ny\ne\nn\nn\nn\n", &bad);
    assert!(ended.err.contains("hunks do not overlap"), "{}", ended.err);
    assert!(ended.err.contains("patch failed: f:6"), "{}", ended.err);
    assert_eq!(it.git(&["show", ":f"]), OLD.replace("4\n5\n", "4\nfive\n"));
}

#[test]
fn an_editor_that_fails_changes_nothing() {
    for command in COMMANDS {
        let it = Repo::new(command);
        let ended = it.ask_with(command, "e\nn\nn\nn\n", "false");
        assert!(ended.out.contains(AGAIN), "{command:?}: {}", ended.err);
        assert!(ended.err.contains("problem with the editor 'false'"));
        it.assert_untouched(command);
    }
}

#[test]
fn a_hunk_without_lines_stays_as_it_was() {
    for command in COMMANDS {
        let it = Repo::new(command);
        let ended = it.ask(command, "e\nn\nn\n", "# only words\n");
        assert!(!ended.out.contains(AGAIN), "{command:?}");
        it.assert_untouched(command);
    }
}

#[test]
fn a_new_file_goes_as_a_whole_or_not_at_all() {
    let lines = "n1\nn2\nn3\n";
    // Without the first line, and the place says so.
    let part = "@@ -0,0 +2,2 @@\n+n2\n+n3\n";
    for (add, command) in [
        (&["add", "n"][..], &["reset", "-p", "--", "n"][..]),
        (&["add", "n"], &["checkout", "-p", "HEAD", "--", "n"]),
        (&["add", "-N", "n"], &["restore", "-p", "--", "n"]),
    ] {
        let it = Repo::new(&["add"]);
        it.write("n", lines);
        it.git(add);
        let before = it.git(&["ls-files", "-s"]);
        let ended = it.ask(command, "e\nn\nn\n", part);
        let why = "removal patch leaves file contents";
        assert!(ended.err.contains(why), "{command:?}: {}", ended.err);
        assert!(ended.out.contains(AGAIN), "{command:?}");
        let file = fs::read_to_string(it.dir().join("n")).unwrap();
        assert_eq!(file, lines, "{command:?}");
        assert_eq!(it.git(&["ls-files", "-s"]), before, "{command:?}");
    }
}

#[test]
fn an_edited_hunk_that_is_not_chosen_after_all_changes_nothing() {
    let text = hunk(HEADER, "-FIVE\n+five\n 6\n-7\n+seven\n");
    let it = Repo::new(&["checkout"]);
    // The second hunk is chosen, the edited one is refused in the end.
    it.ask(&["checkout", "-p"], "e\nK\nn\ny\n", &text);
    assert_eq!(it.file(), new().replace("\nfifteen\n", "\n15\n"));
}

#[test]
fn a_stash_of_two_files_leaves_both_when_one_does_not_fit() {
    let it = Repo::new(&["stash"]);
    it.write("e", OLD);
    it.git(&["add", "e"]);
    it.git(&["commit", "-qm", "two", "--", "e"]);
    let changed = OLD.replace("\n2\n", "\ntwo\n");
    it.write("e", &changed);
    let text = hunk(HEADER, "-5\n+FIVE\n 6\n-7\n+seven\n");
    let ended = it.ask(&["stash", "push", "-p"], "y\ne\nn\n", &text);
    let why = "Cannot remove worktree changes\n";
    assert!(ended.err.ends_with(why), "{}", ended.err);
    let e = fs::read_to_string(it.dir().join("e")).unwrap();
    assert_eq!((e, it.file()), (changed.clone(), new()));
    assert_eq!(it.git(&["show", "stash@{0}:e"]), changed);
}

#[test]
fn a_hunk_that_grew_up_to_the_next_one_is_refused() {
    // One more old line, and no line is left between the two hunks on that side.
    let text = hunk(HEADER, "-5\n five\n 6\n-7\n+seven\n");
    for command in [
        &["reset", "-p"][..],
        &["checkout", "-p"],
        &["restore", "-p"],
    ] {
        // Also when the next one, or the one before it, is refused already.
        let second = "@@ -11,8 +11,7 @@\n-11\n 12\n 13\n 14\n-15\n+fifteen\n 16\n 17\n 18\n";
        for (answers, text) in [
            ("e\nn\nn\nn\n", &*text),
            ("J\nn\ne\nn\nn\n", &*text),
            ("n\ne\nn\nn\n", second),
        ] {
            let it = Repo::new(command);
            let ended = it.ask(command, answers, text);
            assert!(ended.err.contains("patch failed: f:2"), "{}", ended.err);
            it.assert_untouched(command);
        }
    }
}

#[test]
fn a_new_file_that_the_index_does_not_have_yet_is_asked_about() {
    let it = Repo::new(&["add"]);
    it.write("n", "n1\nn2\n");
    it.git(&["add", "-N", "n"]);
    let command = ["checkout", "-p", "HEAD", "--", "n"];
    let ended = it.ask(&command, "y\nn\n", "");
    let why = "do not apply to the index!";
    assert!((ended.out + &ended.err).contains(why));
    assert!(it.dir().join("n").exists());
    it.ask(&command, "y\ny\n", "");
    assert!(!it.dir().join("n").exists());
}
