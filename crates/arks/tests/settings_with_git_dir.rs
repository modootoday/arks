//! End-to-end CLI tests: with the option `--git-dir` the settings are those of the repository
//! that it names, also when the command starts in the work tree of another one. What is expected
//! comes from runs of git, which each case repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/git#Documentation/git.txt---git-dirpath>,
//! <https://git-scm.com/docs/git-config#FILES>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env_remove(format!("GIT_{role}_NAME"));
        command.env_remove(format!("GIT_{role}_EMAIL"));
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env_remove("GIT_EDITOR")
        .env_remove("EMAIL")
        .env("LC_ALL", "C")
        .output()
        .unwrap()
}

/// What a command that has to succeed prints.
fn ok(program: &str, dir: &Path, args: &[&str]) -> String {
    let out = run(program, dir, args);
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn programs() -> Vec<&'static str> {
    let git = Command::new("git").arg("--version").output().is_ok();
    [Some(ARKS), git.then_some("git")]
        .into_iter()
        .flatten()
        .collect()
}

/// The git directory `named` with the work tree `work`; when `other`, `work` is the work tree
/// of a second repository with other settings.
fn two_repositories(root: &Path, other: bool) {
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    ok(ARKS, root, &["init", "-q", "--bare", "-b", "main", "named"]);
    let mut settings = vec![("../named/config", "Named")];
    if other {
        ok(ARKS, &work, &["init", "-q", "-b", "main"]);
        settings.push((".git/config", "Other"));
    }
    for (file, name) in settings {
        for (key, value) in [
            ("user.name", name.to_string()),
            ("user.email", format!("{name}@example.com")),
            ("core.editor", format!("editor-{name}")),
        ] {
            ok(ARKS, &work, &["config", "--file", file, key, &value]);
        }
    }
}

#[test]
fn commits_tags_and_the_log_get_the_name_from_the_named_repository() {
    for program in programs() {
        for other in [true, false] {
            let root = TempDir::new().unwrap();
            two_repositories(root.path(), other);
            let work = root.path().join("work");
            let named = |args: &[&str]| {
                let at = ["--git-dir=../named", "--work-tree=."];
                ok(program, &work, &[&at[..], args].concat())
            };
            fs::write(work.join("f"), "1\n").unwrap();
            named(&["add", "f"]);
            named(&["commit", "-qm", "one"]);
            named(&["tag", "-a", "-m", "t", "t"]);
            named(&["notes", "add", "-m", "n"]);
            fs::write(work.join("f"), "2\n").unwrap();
            named(&["stash", "-q"]);

            let who = "--format=%an <%ae> %cn <%ce>";
            let twice = "Named <Named@example.com> Named <Named@example.com>\n";
            for name in ["main", "refs/notes/commits", "stash"] {
                let shown = named(&["log", "-1", who, name]);
                assert_eq!(shown, twice, "{program}, other {other}: {name}");
            }
            let tagger = named(&["for-each-ref", "--format=%(taggername)", "refs/tags"]);
            assert_eq!(tagger, "Named\n", "{program}, other {other}");
            let log = named(&["log", "-g", "-1", "--format=%gn", "main"]);
            assert_eq!(log, "Named\n", "{program}, other {other}");
        }
    }
}

/// The path of `--git-dir` counts from where `-C` goes, before and after it.
#[test]
fn a_relative_path_goes_together_with_a_change_of_directory() {
    for program in programs() {
        let root = TempDir::new().unwrap();
        two_repositories(root.path(), true);
        let var = ["var", "GIT_EDITOR"];
        for at in [
            ["-C", "work", "--git-dir=../named"],
            ["--git-dir=../named", "-C", "work"],
        ] {
            let shown = ok(program, root.path(), &[&at[..], &var].concat());
            assert_eq!(shown, "editor-Named\n", "{program} {at:?}");
        }
        let found = ok(program, &root.path().join("work"), &var);
        assert_eq!(found, "editor-Other\n", "{program}");
    }
}

/// `replace --edit` looked for a `.git` above the git directory.
#[test]
fn replace_reads_the_editor_from_a_git_directory_of_any_name() {
    for program in programs() {
        let root = TempDir::new().unwrap();
        two_repositories(root.path(), false);
        let work = root.path().join("work");
        fs::write(work.join("f"), "1\n").unwrap();
        fs::write(work.join("new"), "2\n").unwrap();
        let copy = "cp new";
        ok(
            ARKS,
            &work,
            &["config", "--file", "../named/config", "core.editor", copy],
        );
        let named = |args: &[&str]| {
            let at = ["--git-dir=../named", "--work-tree=."];
            ok(program, &work, &[&at[..], args].concat())
        };
        let blob = named(&["hash-object", "-w", "f"]);
        named(&["replace", "--edit", blob.trim()]);
        let shown = named(&["for-each-ref", "--format=%(objectname)", "refs/replace"]);
        assert_eq!(shown, named(&["hash-object", "new"]), "{program}");
    }
}

/// The command of `rebase --exec` and of `bisect run`, an editor and a merge driver work in the
/// named repository too.
#[test]
fn a_command_that_is_started_finds_the_named_repository() {
    for program in programs() {
        let root = TempDir::new().unwrap();
        two_repositories(root.path(), true);
        let work = root.path().join("work");
        let named = |args: &[&str]| {
            let at = ["--git-dir=../named", "--work-tree=."];
            ok(program, &work, &[&at[..], args].concat())
        };
        for text in ["1", "2", "3"] {
            fs::write(work.join("f"), text).unwrap();
            named(&["add", "f"]);
            named(&["commit", "-qm", text]);
        }
        let ask = format!(
            "'{}' config user.name >>../seen",
            program.replace('\\', "/")
        );
        named(&["rebase", "-q", "--exec", &ask, "HEAD~1"]);
        named(&["bisect", "start", "HEAD", "HEAD~2"]);
        named(&["bisect", "run", "sh", "-c", &format!("{ask}; false")]);
        named(&["bisect", "reset"]);
        for (key, command) in [
            ("core.editor", format!("{ask}; :")),
            ("merge.ask.driver", format!("{ask}; exit 0")),
        ] {
            let file = ["config", "--file", "../named/config", key];
            ok(ARKS, &work, &[&file[..], &[command.as_str()]].concat());
        }
        named(&["config", "--edit"]);
        fs::write(root.path().join("named/info/attributes"), "f merge=ask\n").unwrap();
        named(&["checkout", "-q", "-b", "side", "HEAD~1"]);
        fs::write(work.join("f"), "4").unwrap();
        named(&["commit", "-qam", "4", "--no-edit"]);
        named(&["merge", "-q", "--no-edit", "main"]);
        let seen = fs::read_to_string(root.path().join("seen")).unwrap();
        assert_eq!(seen, "Named\n".repeat(4), "{program}");
    }
}

/// The command of a `!` alias too.
#[test]
fn an_alias_finds_the_named_repository() {
    for program in programs() {
        let root = TempDir::new().unwrap();
        two_repositories(root.path(), true);
        let work = root.path().join("work");
        let ask = format!("!'{}' config user.name", program.replace('\\', "/"));
        let file = ["config", "--file", "../named/config", "alias.who", &ask];
        ok(ARKS, &work, &file);
        let at = ["--git-dir=../named", "--work-tree=.", "who"];
        assert_eq!(ok(program, &work, &at), "Named\n", "{program}");
    }
}

/// The commits of Kinetic Mode and its log get the name of the named repository.
#[test]
fn drafts_get_the_name_from_the_named_repository() {
    let root = TempDir::new().unwrap();
    two_repositories(root.path(), true);
    let work = root.path().join("work");
    let at = ["--git-dir=../named", "--work-tree=."];
    let named = |args: &[&str]| kinetic(&work, &[&at[..], args].concat());
    fs::write(work.join("f"), "1\n").unwrap();
    named(&["add", "f"]);
    named(&["commit", "-qm", "one"]);
    named(&["kinetic", "enable"]);
    fs::write(work.join("f"), "2\n").unwrap();
    named(&["draft", "-m", "d"]);
    named(&["undo"]);
    fs::write(work.join("f"), "3\n").unwrap();
    named(&["lane", "create", "l"]);
    named(&["lane", "assign", "f", "--lane", "l"]);
    named(&["lane", "commit", "l", "-m", "x"]);
    let who = named(&["log", "--all", "--format=%an %cn"]);
    // Kinetic Mode has commits of its own under a fixed name as well.
    let named_ones = who.lines().filter(|line| *line == "Named Named");
    assert!(named_ones.count() >= 4, "{who}");
    assert!(!who.contains("Other"), "{who}");
    let other = ok(ARKS, &work, &["status", "--porcelain"]);
    assert_eq!(other, "?? f\n");
}

/// arks under its own name.
fn kinetic(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(ARKS)
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env_remove("ARKS_PERSONALITY")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `rebase` works from the top of the work tree. A relative path still counts from the directory
/// in which it was started, for the settings and for the command of `--exec`.
#[test]
fn a_relative_path_counts_from_the_start_when_rebase_goes_to_the_top() {
    for program in programs() {
        let root = TempDir::new().unwrap();
        two_repositories(root.path(), true);
        let dir = root.path().join("work/d");
        fs::create_dir(&dir).unwrap();
        let named = |args: &[&str]| {
            let at = ["--git-dir=../../named", "--work-tree=.."];
            ok(program, &dir, &[&at[..], args].concat())
        };
        for text in ["1", "2", "3"] {
            fs::write(dir.join(text), text).unwrap();
            named(&["add", text]);
            named(&["commit", "-qm", text]);
        }
        let ask = format!(
            "'{}' config user.name >>../seen",
            program.replace('\\', "/")
        );
        named(&["rebase", "-q", "--force-rebase", "--exec", &ask, "HEAD~2"]);
        let seen = fs::read_to_string(root.path().join("seen")).unwrap();
        assert_eq!(seen, "Named\n".repeat(2), "{program}");
        let names = named(&["log", "-g", "--format=%cn %gn", "HEAD"]);
        assert!(!names.contains("Other"), "{program}: {names}");
    }
}
