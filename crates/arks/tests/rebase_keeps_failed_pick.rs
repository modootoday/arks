//! A step that could not run stays on the list of `rebase`, `cherry-pick`,
//! `revert` and `am` (#1239).
//!
//! git-rebase(1) (<https://git-scm.com/docs/git-rebase>) puts a command it could
//! not execute back on the todo list, and `--continue` runs it again. The state
//! files under `.git/rebase-merge` are compared with stock git, which is used
//! strictly as a test oracle; without it only the fixed expectations run.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use tempfile::TempDir;

const DATE: &str = "2026-01-01T00:00:00Z";
const ALL: &str = "one two three four";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    Arks,
    StockGit,
}

struct Repo {
    tool: Tool,
    dir: PathBuf,
    _tmp: TempDir,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn tools() -> Vec<Tool> {
    // arks-oracle: stock git is invoked strictly as a test oracle.
    if Command::new("git").arg("--version").output().is_ok() {
        vec![Tool::Arks, Tool::StockGit]
    } else {
        eprintln!("SKIP oracle half: no stock git");
        vec![Tool::Arks]
    }
}

impl Repo {
    /// `topic` with the commits one (file `c`), two (adds `new`), three
    /// (removes `new`), four (file `d`); `main` with a commit of its own.
    fn new(tool: Tool) -> Self {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("r");
        fs::create_dir_all(&dir).unwrap();
        let r = Self {
            tool,
            dir,
            _tmp: tmp,
        };
        r.ok(&["init", "-q", "-b", "main"]);
        r.ok(&["config", "core.autocrlf", "false"]);
        for f in ["b", "c", "d"] {
            r.write(f, "1\n2\n3\n");
        }
        r.commit("base");
        r.ok(&["checkout", "-q", "-b", "topic"]);
        r.write("c", "1\n2\n3\none\n");
        r.commit("one");
        r.write("new", "new\n");
        r.commit("two");
        fs::remove_file(r.dir.join("new")).unwrap();
        r.commit("three");
        r.write("d", "1\n2\n3\nfour\n");
        r.commit("four");
        r.ok(&["checkout", "-q", "main"]);
        r.write("b", "1\n2\n3\nmain\n");
        r.commit("main");
        r.ok(&["checkout", "-q", "topic"]);
        r
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut cmd = match self.tool {
            Tool::Arks => Command::new(env!("CARGO_BIN_EXE_arks")),
            Tool::StockGit => Command::new("git"),
        };
        cmd.current_dir(&self.dir)
            .args(args)
            .env("ARKS_PERSONALITY", "git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("LC_ALL", "C")
            .env("GIT_EDITOR", "true")
            .env("GIT_AUTHOR_NAME", "p")
            .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
            .env("GIT_COMMITTER_NAME", "p")
            .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
            .env("GIT_AUTHOR_DATE", DATE)
            .env("GIT_COMMITTER_DATE", DATE)
            .envs(env.iter().copied())
            .output()
            .expect("spawn")
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let out = self.run_env(args, &[]);
        (
            out.status.code().unwrap_or(-1),
            text(&out.stdout) + &text(&out.stderr),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run_env(args, &[]);
        assert!(
            out.status.success(),
            "{:?} {args:?}: {}{}",
            self.tool,
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    fn write(&self, name: &str, body: &str) {
        let p = self.dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn commit(&self, subject: &str) {
        self.ok(&["add", "-A"]);
        self.ok(&["commit", "-q", "-m", subject]);
    }

    /// An untracked directory where commit `two` needs a file.
    fn block(&self) {
        self.write("new/mine", "mine\n");
    }

    fn unblock(&self) {
        assert_eq!(
            fs::read_to_string(self.dir.join("new/mine")).unwrap(),
            "mine\n",
            "{:?}: the untracked file is kept",
            self.tool
        );
        fs::remove_dir_all(self.dir.join("new")).unwrap();
    }

    fn hook(&self, name: &str, body: &str) {
        let p = self.dir.join(".git/hooks").join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Subjects of `range`, oldest first.
    fn subjects(&self, range: &str) -> String {
        self.ok(&["log", "--reverse", "--format=%s", range])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `verb subject` per line of a list in the state directory.
    fn list(&self, name: &str) -> Vec<String> {
        let text = ["rebase-merge", "rebase-apply"]
            .iter()
            .find_map(|d| fs::read_to_string(self.dir.join(".git").join(d).join(name)).ok())
            .unwrap_or_default();
        text.lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(|l| {
                let w: Vec<&str> = l.split_whitespace().collect();
                if w.len() > 2 {
                    format!("{} {}", w[0], w[w.len() - 1])
                } else {
                    l.to_string()
                }
            })
            .collect()
    }

    /// The state a user or a tool can read after a stop.
    fn state(&self) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = ["git-rebase-todo", "done", "msgnum", "end"]
            .iter()
            .map(|n| ((*n).to_string(), self.list(n)))
            .collect();
        let stopped = self.dir.join(".git/rebase-merge/stopped-sha").exists();
        out.push(("stopped".into(), vec![stopped.to_string()]));
        let head = fs::read_to_string(self.dir.join(".git/REBASE_HEAD"))
            .map(|h| self.ok(&["log", "-1", "--format=%s", h.trim()]))
            .unwrap_or_default();
        out.push(("REBASE_HEAD".into(), vec![head.trim().to_string()]));
        out.push(("HEAD".into(), vec![self.subjects("main..HEAD")]));
        out.push((
            "status".into(),
            self.ok(&["status", "--porcelain"])
                .lines()
                .map(String::from)
                .collect(),
        ));
        out
    }

    fn in_progress(&self) -> bool {
        self.dir.join(".git/rebase-merge").exists() || self.dir.join(".git/rebase-apply").exists()
    }

    fn assert_complete(&self) {
        assert!(!self.in_progress(), "{:?}: still in progress", self.tool);
        assert_eq!(self.subjects("main..topic"), ALL, "{:?}", self.tool);
        assert_eq!(self.ok(&["status", "--porcelain"]), "", "{:?}", self.tool);
        assert_eq!(
            self.ok(&["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/topic"
        );
    }
}

/// Run `steps` with every tool and compare what each of them returns.
fn same<T: PartialEq + std::fmt::Debug>(steps: impl Fn(&Repo) -> T) -> T {
    let mut results: Vec<(Tool, T)> = tools()
        .into_iter()
        .map(|t| (t, steps(&Repo::new(t))))
        .collect();
    if let Some((_, git)) = results.get(1) {
        assert_eq!(&results[0].1, git, "arks (left) and stock git (right)");
    }
    results.remove(0).1
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn refused_pick_goes_back_on_the_list() {
    let first = same(|r| {
        r.block();
        assert_eq!(r.run(&["rebase", "main"]).0, 1);
        let refused = r.state();
        // Still blocked: refused once more, counted once more.
        assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
        let again = r.state();
        r.unblock();
        assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
        r.assert_complete();
        (refused, again)
    });
    let get = |n: &str| first.0.iter().find(|(k, _)| k == n).unwrap().1.clone();
    assert_eq!(
        get("git-rebase-todo"),
        strings(&["pick two", "pick three", "pick four"])
    );
    assert_eq!(get("done"), strings(&["pick one", "pick two"]));
    assert_eq!(get("REBASE_HEAD"), strings(&["two"]));
    assert_eq!(get("HEAD"), strings(&["one"]));
}

#[test]
fn skip_and_abort_after_a_refused_pick() {
    same(|r| {
        r.block();
        assert_eq!(r.run(&["rebase", "main"]).0, 1);
        // Nothing of the pick was done, so there is nothing to skip yet.
        assert_eq!(r.run(&["rebase", "--skip"]).0, 1);
        let state = r.state();
        r.unblock();
        assert_eq!(r.run(&["rebase", "--skip"]).0, 0);
        r.assert_complete();
        state
    });
    same(|r| {
        let before = r.ok(&["rev-parse", "topic"]);
        r.block();
        assert_eq!(r.run(&["rebase", "main"]).0, 1);
        assert_eq!(r.run(&["rebase", "--abort"]).0, 0);
        assert!(!r.in_progress());
        assert_eq!(r.ok(&["rev-parse", "topic"]), before);
        r.unblock();
    });
}

#[test]
fn edit_todo_shows_the_refused_pick() {
    same(|r| {
        r.block();
        let env = [("GIT_SEQUENCE_EDITOR", "true")];
        assert_eq!(
            r.run_env(&["rebase", "-i", "main"], &env).status.code(),
            Some(1)
        );
        let env = [("GIT_SEQUENCE_EDITOR", "grep '^pick' >&2")];
        let shown = r.run_env(&["rebase", "--edit-todo"], &env);
        assert_eq!(shown.status.code(), Some(0));
        let shown = text(&shown.stderr);
        for (n, subject) in ["two", "three", "four"].iter().enumerate() {
            let line = shown.lines().nth(n).unwrap_or_default();
            assert!(line.ends_with(subject), "{:?}: {shown}", r.tool);
        }
    });
}

#[test]
fn refused_fast_forward_leaves_head_alone() {
    same(|r| {
        // `topic` sits on `main`, so every pick is a fast-forward.
        assert_eq!(r.run(&["rebase", "main"]).0, 0);
        r.block();
        let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e '1s/$/\\\nbreak/'")];
        let out = r.run_env(&["rebase", "-i", "main"], &env);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
        let state = r.state();
        r.unblock();
        assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
        r.assert_complete();
        state
    });
}

#[test]
fn refused_pick_of_the_apply_backend_is_not_dropped() {
    // Stock git stops here as `am` does and wants the result staged by hand;
    // arks runs the step again.
    let r = Repo::new(Tool::Arks);
    r.block();
    assert_eq!(r.run(&["rebase", "--apply", "main"]).0, 1);
    assert_eq!(
        r.list("git-rebase-todo"),
        strings(&["pick two", "pick three", "pick four"])
    );
    r.unblock();
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

#[test]
fn refused_squash_melds_after_continue() {
    let r = Repo::new(Tool::Arks);
    r.block();
    let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e 2s/pick/fixup/")];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(r.list("git-rebase-todo")[0], "fixup two");
    r.unblock();
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    assert_eq!(r.subjects("main..topic"), "one three four");
    let files = r.ok(&["show", "--format=", "--name-only", "topic~2"]);
    assert_eq!(files.split_whitespace().collect::<Vec<_>>(), ["c", "new"]);
}

#[test]
fn a_line_that_cannot_run_stays_on_the_list() {
    let r = Repo::new(Tool::Arks);
    let env = [(
        "GIT_SEQUENCE_EDITOR",
        "sed -i.bak -e 2s/^pick/pikc/ -e '3s/pick [0-9a-f]*/pick 1234567/'",
    )];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(r.list("git-rebase-todo").len(), 3);
    let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e 1s/^pikc/pick/")];
    let out = r.run_env(&["rebase", "--edit-todo"], &env);
    assert_eq!(out.status.code(), Some(0));
    // The unknown commit comes next and stays as well.
    assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
    assert_eq!(
        r.list("git-rebase-todo"),
        strings(&["pick three", "pick four"])
    );
    let three = r.ok(&["rev-parse", "topic~1"]);
    let fix = format!("sed -i.bak -e 1s/1234567/{}/", three.trim());
    let env = [("GIT_SEQUENCE_EDITOR", fix.as_str())];
    r.run_env(&["rebase", "--edit-todo"], &env);
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

/// Fails for the commit `two` until `.git/ok` exists.
const FAIL_TWO: &str = "[ -e .git/ok ] || ! grep -q two \"$1\"";

#[test]
fn a_commit_that_a_hook_stops_is_made_by_continue() {
    // Stock git keeps the step on the list here and asks for a manual commit;
    // arks records it as stopped, as for a conflict. Neither loses it.
    let r = Repo::new(Tool::Arks);
    r.hook("prepare-commit-msg", FAIL_TWO);
    assert_eq!(r.run(&["rebase", "main"]).0, 1);
    assert!(r.dir.join(".git/rebase-merge/stopped-sha").exists());
    assert_eq!(r.list("done"), strings(&["pick one", "pick two"]));
    // The hook still fails: still stopped.
    assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
    assert!(r.dir.join(".git/rebase-merge/stopped-sha").exists());
    r.write(".git/ok", "");
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

#[test]
fn a_hook_that_stops_continue_keeps_the_resolution() {
    same(|r| {
        r.ok(&["checkout", "-q", "main"]);
        r.write("c", "1\n2\n3\nmain\n");
        r.commit("main-c");
        r.ok(&["checkout", "-q", "topic"]);
        assert_eq!(r.run(&["rebase", "main"]).0, 1);
        r.write("c", "1\n2\n3\nresolved\n");
        r.ok(&["add", "c"]);
        r.hook("prepare-commit-msg", "[ -e .git/ok ]");
        assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
        let state = r.state();
        r.write(".git/ok", "");
        assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
        r.assert_complete();
        assert_eq!(r.ok(&["show", "topic:c"]), "1\n2\n3\nresolved\n");
        state
    });
}

#[test]
fn reword_survives_a_failing_editor() {
    let r = Repo::new(Tool::Arks);
    let env = [
        ("GIT_SEQUENCE_EDITOR", "sed -i.bak -e 2s/pick/reword/"),
        ("GIT_EDITOR", "false"),
    ];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

/// Every commit is in `git-rebase-todo` or `done` while a step runs, and a
/// process killed there costs no commit.
#[cfg(unix)]
#[test]
fn a_killed_rebase_loses_no_commit() {
    let r = Repo::new(Tool::Arks);
    r.hook(
        "prepare-commit-msg",
        "[ -e .git/ok ] || ! grep -q two \"$1\" || kill -9 $PPID",
    );
    assert_eq!(r.run(&["rebase", "main"]).0, -1);
    let mut listed = r.list("done");
    listed.extend(r.list("git-rebase-todo"));
    assert_eq!(
        listed,
        strings(&["pick one", "pick two", "pick three", "pick four"])
    );
    r.write(".git/ok", "");
    // What the killed step staged is not overwritten; the step is back.
    for _ in 0..2 {
        let (code, out) = r.run(&["rebase", "--continue"]);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("interrupted"), "{out}");
        assert_eq!(
            r.list("git-rebase-todo"),
            strings(&["pick two", "pick three", "pick four"])
        );
    }
    r.ok(&["reset", "-q", "--hard"]);
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

#[cfg(unix)]
#[test]
fn a_kill_after_the_commit_does_not_repeat_it() {
    same(|r| {
        r.hook(
            "post-commit",
            "[ -e .git/ok ] || { [ \"$(git log -1 --format=%s)\" = two ] && kill -9 $PPID; }; exit 0",
        );
        assert_eq!(r.run(&["rebase", "main"]).0, -1);
        r.write(".git/ok", "");
        assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
        r.assert_complete();
    });
}

#[cfg(unix)]
#[test]
fn skip_drops_the_step_of_a_killed_rebase() {
    let r = Repo::new(Tool::Arks);
    r.hook(
        "prepare-commit-msg",
        "[ -e .git/ok ] || ! grep -q one \"$1\" || kill -9 $PPID",
    );
    assert_eq!(r.run(&["rebase", "main"]).0, -1);
    r.write(".git/ok", "");
    assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
    assert_eq!(r.run(&["rebase", "--skip"]).0, 0);
    assert_eq!(r.subjects("main..topic"), "two three four");
}

/// Kill the process while it commits `subject`; the hook is off afterwards.
#[cfg(unix)]
fn kill_at(r: &Repo, subject: &str, sequence_editor: &str) {
    r.hook(
        "prepare-commit-msg",
        &format!("[ -e .git/ok ] || ! grep -q {subject} \"$1\" || kill -9 $PPID"),
    );
    let env = [("GIT_SEQUENCE_EDITOR", sequence_editor)];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), None, "{}", text(&out.stderr));
    r.write(".git/ok", "");
}

#[cfg(unix)]
fn edit_todo_with(r: &Repo, editor: &str) -> Option<i32> {
    let env = [("GIT_SEQUENCE_EDITOR", editor)];
    r.run_env(&["rebase", "--edit-todo"], &env).status.code()
}

/// After a kill the list is what `--edit-todo` leaves, the killed step too.
#[cfg(unix)]
#[test]
fn edit_todo_after_a_kill_decides_about_the_step() {
    for (editor, result) in [
        ("true", ALL),
        ("sed -i.bak -e 1d", "one three four"),
        ("sed -i.bak -e '1{h;d;}' -e '2{G;}'", "one three two four"),
    ] {
        let r = Repo::new(Tool::Arks);
        // `three` removes the file of `two`; without that they can be moved.
        r.ok(&["reset", "-q", "--hard", "topic~3"]);
        for name in ["two", "three", "four"] {
            r.write(name, "x\n");
            r.commit(name);
        }
        kill_at(&r, "two", "true");
        assert_eq!(edit_todo_with(&r, editor), Some(0));
        // What the killed step staged is still there.
        assert_eq!(r.run(&["rebase", "--continue"]).0, 1, "{editor}");
        r.ok(&["reset", "-q", "--hard"]);
        assert_eq!(r.run(&["rebase", "--continue"]).0, 0, "{editor}");
        assert_eq!(r.subjects("main..topic"), result, "{editor}");
    }
}

#[cfg(unix)]
#[test]
fn a_failing_editor_leaves_the_list_of_a_killed_rebase() {
    let r = Repo::new(Tool::Arks);
    kill_at(&r, "two", "true");
    let before = r.list("git-rebase-todo");
    assert_eq!(
        edit_todo_with(&r, "sed -i.bak -e 1d \"$1\"; false"),
        Some(1)
    );
    assert_eq!(r.list("git-rebase-todo"), before);
    r.ok(&["reset", "-q", "--hard"]);
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

/// The first of two equal steps is done, the second is killed.
#[cfg(unix)]
#[test]
fn a_kill_in_the_second_of_two_equal_steps() {
    let r = Repo::new(Tool::Arks);
    r.hook(
        "prepare-commit-msg",
        "[ -e .git/ok ] || ! grep -q two \"$1\" && exit 0\n[ -e .git/first ] && kill -9 $PPID\n: > .git/first",
    );
    // one, two, three, two, four
    let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e '2{h;}' -e '3{G;}'")];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), None, "{}", text(&out.stderr));
    r.write(".git/ok", "");
    assert_eq!(
        r.list("done"),
        strings(&["pick one", "pick two", "pick three", "pick two"])
    );
    assert_eq!(r.run(&["rebase", "--continue"]).0, 1);
    r.ok(&["reset", "-q", "--hard"]);
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    assert_eq!(r.subjects("main..topic"), "one two three two four");
}

/// A commit the user makes after the kill does not stand for the killed step.
#[cfg(unix)]
#[test]
fn a_commit_of_the_user_after_a_kill_replaces_no_step() {
    let r = Repo::new(Tool::Arks);
    kill_at(&r, "two", "true");
    r.ok(&["reset", "-q", "--hard"]);
    r.write("mine", "x\n");
    r.commit("mine");
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    assert_eq!(r.subjects("main..topic"), "one mine two three four");
}

/// A step whose result is empty leaves HEAD alone. Killed after that, it runs
/// again and is empty again.
#[test]
fn a_kill_after_an_empty_step_changes_nothing() {
    let r = Repo::new(Tool::Arks);
    let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e '2s/$/\\\nbreak/'")];
    let out = r.run_env(&["rebase", "-i", "main"], &env);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let two = r.ok(&["rev-parse", "topic~2"]);
    r.write(
        ".git/rebase-merge/running",
        &format!("2 pick {} two\n", two.trim()),
    );
    assert_eq!(r.run(&["rebase", "--continue"]).0, 0);
    r.assert_complete();
}

/// Changes that belong to no recorded stop would be overwritten or lost.
#[test]
fn continue_refuses_changes_that_belong_to_no_stop() {
    for add in [false, true] {
        let seen = same(|r| {
            let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e '1s/$/\\\nbreak/'")];
            let out = r.run_env(&["rebase", "-i", "main"], &env);
            assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
            r.write("d", "1\n2\n3\nmine\n");
            if add {
                r.ok(&["add", "d"]);
            }
            let (code, out) = r.run(&["rebase", "--continue"]);
            assert_eq!(
                fs::read_to_string(r.dir.join("d")).unwrap(),
                "1\n2\n3\nmine\n"
            );
            (code, out, r.list("git-rebase-todo"))
        });
        assert_eq!(seen.0, 1);
        assert_eq!(seen.2.len(), 3);
    }
}

#[test]
fn edit_todo_works_without_interactive() {
    same(|r| {
        r.block();
        assert_eq!(r.run(&["rebase", "main"]).0, 1);
        let env = [("GIT_SEQUENCE_EDITOR", "sed -i.bak -e 1d")];
        let out = r.run_env(&["rebase", "--edit-todo"], &env);
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        r.list("git-rebase-todo")
    });
    let r = Repo::new(Tool::Arks);
    r.block();
    assert_eq!(r.run(&["rebase", "--apply", "main"]).0, 1);
    assert_eq!(r.run(&["rebase", "--edit-todo"]).0, 128);
}

#[test]
fn a_stop_says_how_to_go_on() {
    let r = Repo::new(Tool::Arks);
    r.block();
    let (_, out) = r.run(&["rebase", "--apply", "main"]);
    assert!(
        out.contains("The step is back on the list; run \"git rebase --continue\""),
        "{out}"
    );
    let r = Repo::new(Tool::Arks);
    r.hook("prepare-commit-msg", FAIL_TWO);
    for args in [["rebase", "main"], ["rebase", "--continue"]] {
        let (code, out) = r.run(&args);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("then run \"git rebase --continue\""), "{out}");
        assert!(out.contains("\"git rebase --skip\""), "{out}");
    }
}

/// The user commits the stopped step by hand: nothing is left of the stop.
#[test]
fn a_stopped_commit_made_by_hand() {
    let r = Repo::new(Tool::Arks);
    r.hook("prepare-commit-msg", FAIL_TWO);
    assert_eq!(r.run(&["rebase", "main"]).0, 1);
    r.write(".git/ok", "");
    r.ok(&["commit", "-q", "-m", "two"]);
    let (code, out) = r.run(&["rebase", "--continue"]);
    assert_eq!(code, 0, "{out}");
    assert!(!out.contains("changed"), "no summary line: {out}");
    r.assert_complete();
}

fn sequencer_todo(r: &Repo) -> Vec<String> {
    fs::read_to_string(r.dir.join(".git/sequencer/todo"))
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            format!("{} {}", w[0], w[w.len() - 1])
        })
        .collect()
}

#[test]
fn cherry_pick_and_revert_keep_a_refused_step() {
    let todo = same(|r| {
        r.ok(&["checkout", "-q", "main"]);
        r.block();
        assert_ne!(r.run(&["cherry-pick", "main~1..topic"]).0, 0);
        let todo = sequencer_todo(r);
        r.unblock();
        todo
    });
    assert_eq!(todo, strings(&["pick two", "pick three", "pick four"]));

    let r = Repo::new(Tool::Arks);
    r.ok(&["checkout", "-q", "main"]);
    let base = r.ok(&["rev-parse", "main"]);
    r.block();
    assert_ne!(r.run(&["cherry-pick", "main~1..topic"]).0, 0);
    r.unblock();
    assert_eq!(r.run(&["cherry-pick", "--continue"]).0, 0);
    assert_eq!(r.subjects(&format!("{}..main", base.trim())), ALL);

    // `revert` of four and three: three brings `new` back.
    let todo = same(|r| {
        r.block();
        assert_ne!(r.run(&["revert", "--no-edit", "topic~2..topic"]).0, 0);
        let todo = sequencer_todo(r);
        r.unblock();
        assert_eq!(r.run(&["revert", "--continue"]).0, 0);
        todo
    });
    assert_eq!(todo, strings(&["revert three"]));
}

#[test]
fn am_keeps_a_refused_patch() {
    same(|r| {
        let mbox = r.ok(&["format-patch", "--stdout", "main"]);
        r.write("../m", &mbox);
        r.ok(&["checkout", "-q", "main"]);
        r.write("new", "mine\n");
        assert_ne!(r.run(&["am", "../m"]).0, 0);
        let next = || fs::read_to_string(r.dir.join(".git/rebase-apply/next")).unwrap();
        assert_eq!(next().trim(), "2");
        fs::remove_file(r.dir.join("new")).unwrap();
        // Nothing staged: both ask for the result and keep the patch.
        assert_ne!(r.run(&["am", "--continue"]).0, 0);
        assert_eq!(next().trim(), "2");
    });
}
