//! Who stands in a line of a reflog. Git asks for a name and an address when it makes a commit
//! or a tag, and makes them up from the account and the host for a log. Every value is what
//! git 2.43.0 and 2.56.1 write; what is made up is compared by its form.
//!
//! Cite: git-commit-tree(1) "COMMIT INFORMATION", git-config(1) `user.useConfigOnly`,
//! <https://git-scm.com/docs/git-commit-tree>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const PERSON: [&str; 5] = [
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "EMAIL",
];

fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    for name in PERSON {
        cmd.env_remove(name);
    }
    cmd.args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) {
    let person = PERSON.map(|name| (name, "t@example.com"));
    let o = run(dir, args, &person);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(o.status.success(), "{args:?}: {err}");
}

/// Two commits on `main`, `side` on the first, edits in the work tree.
fn repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    ok(d, &["init", "-q", "-b", "main"]);
    ok(d, &["config", "maintenance.auto", "false"]);
    for text in ["one", "two"] {
        fs::write(d.join("f"), text).unwrap();
        ok(d, &["add", "f"]);
        ok(d, &["commit", "-q", "-m", text]);
        ok(d, &["branch", if text == "one" { "side" } else { "same" }]);
    }
    tmp
}

/// The lines of a log.
fn log(dir: &Path, name: &str) -> Vec<String> {
    let text = fs::read_to_string(dir.join(".git/logs").join(name)).unwrap_or_default();
    text.lines().map(String::from).collect()
}

/// Name and address in a line of a log.
fn person(line: &str) -> (String, String) {
    let ids = line.splitn(3, ' ').nth(2).unwrap();
    let (name, rest) = ids.split_once('<').unwrap();
    let (email, _) = rest.split_once('>').unwrap();
    (name.trim_end().into(), email.into())
}

fn is_made_up((name, email): (String, String)) -> bool {
    let (login, host) = email.split_once('@').unwrap_or_default();
    !name.is_empty() && !login.is_empty() && !host.is_empty() && !host.contains(' ')
}

#[test]
fn every_command_notes_a_move_without_a_person() {
    for only in ["false", "true"] {
        for (args, name, lines) in [
            (&["branch", "new"][..], "refs/heads/new", 1),
            (&["branch", "-f", "side", "main"], "refs/heads/side", 1),
            (
                &["update-ref", "refs/heads/new", "HEAD"],
                "refs/heads/new",
                1,
            ),
            (&["tag", "--create-reflog", "t"], "refs/tags/t", 1),
            (&["checkout", "-q", "same"], "HEAD", 1),
            (&["switch", "-q", "-c", "new"], "HEAD", 1),
            (&["checkout", "-q", "--detach"], "HEAD", 1),
            (&["reset", "-q", "--hard", "side"], "HEAD", 1),
            (&["reset", "-q", "--hard", "side"], "refs/heads/main", 1),
            (
                &["fetch", "-q", ".", "main:refs/heads/new"],
                "refs/heads/new",
                1,
            ),
            (
                &["worktree", "add", "-q", "-b", "wt", "../wt"],
                "refs/heads/wt",
                1,
            ),
            (
                &["symbolic-ref", "-m", "why", "HEAD", "refs/heads/side"],
                "HEAD",
                1,
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let d = tmp.path().join("r");
            let from = repo();
            copy(from.path(), &d);
            ok(&d, &["config", "user.useConfigOnly", only]);
            let before = log(&d, name).len();
            let o = run(&d, args, &[]);
            let said = String::from_utf8_lossy(&o.stderr);
            assert_eq!(o.status.code(), Some(0), "{args:?}: {said}");
            let now = log(&d, name);
            assert_eq!(now.len() - before, lines, "{args:?} {name}: {now:?}");
            assert!(is_made_up(person(now.last().unwrap())), "{args:?}");
        }
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => drop(fs::copy(entry.path(), to).unwrap()),
        }
    }
}

#[test]
fn a_clone_needs_no_person() {
    let from = repo();
    let tmp = tempfile::tempdir().unwrap();
    let url = from.path().to_str().unwrap();
    let o = run(tmp.path(), &["clone", "-q", url, "c"], &[]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{said}");
    for name in ["HEAD", "refs/heads/main"] {
        let lines = log(&tmp.path().join("c"), name);
        assert_eq!(lines.len(), 1, "{name}");
        assert!(is_made_up(person(&lines[0])), "{name}");
    }
}

#[test]
fn what_is_set_stands_in_the_line() {
    let user = "[user]\n\tname = U\n\temail = u@x\n";
    let role = "[committer]\n\tname = C\n\temail = c@x\n";
    let own = [("GIT_COMMITTER_NAME", "E"), ("GIT_COMMITTER_EMAIL", "e@x")];
    let mail = [("EMAIL", "m@x")];
    for (config, env, name, email) in [
        (user.to_string(), &[][..], "U", "u@x"),
        (format!("{user}{role}"), &[], "C", "c@x"),
        (format!("{user}{role}"), &own, "E", "e@x"),
        (user.to_string(), &mail, "U", "u@x"),
        ("[user]\n\tname = U\n".into(), &mail, "U", "m@x"),
        (
            "[user]\n\tname = U\n\temail = \"\"\n".into(),
            &mail,
            "U",
            "",
        ),
        (
            "[user]\n\tname = \"  \"\n\temail = u@x\n".into(),
            &[],
            "",
            "u@x",
        ),
        (
            "[user]\n\tname = \" ,N, Jr. '\"\n\temail = <u@x>\n".into(),
            &[],
            "N, Jr.",
            "u@x",
        ),
        (
            "[user]\n\tname = a<b>c\n\temail = u@x\n".into(),
            &[],
            "abc",
            "u@x",
        ),
    ] {
        let tmp = repo();
        let d = tmp.path();
        let file = d.join(".git/config");
        let text = fs::read_to_string(&file).unwrap() + &config;
        fs::write(&file, text).unwrap();
        let o = run(d, &["update-ref", "refs/heads/new", "HEAD"], env);
        assert_eq!(o.status.code(), Some(0), "{config}");
        let line = log(d, "refs/heads/new").pop().unwrap();
        assert_eq!(person(&line), (name.into(), email.into()), "{config}");
    }
}

/// What makes a commit or a tag goes on asking.
#[test]
fn a_commit_and_a_tag_need_a_person() {
    let tmp = repo();
    let d = tmp.path();
    ok(d, &["config", "user.useConfigOnly", "true"]);
    let before = log(d, "HEAD").len();
    for args in [
        &["commit", "-q", "--allow-empty", "-m", "x"][..],
        &["tag", "-a", "-m", "x", "t"],
        &["commit-tree", "-m", "x", "HEAD^{tree}"],
        &["notes", "add", "-m", "x"],
    ] {
        assert!(!run(d, args, &[]).status.success(), "{args:?}");
    }
    assert_eq!(log(d, "HEAD").len(), before);
    assert!(!d.join(".git/refs/tags/t").exists());
}

/// The entry of the stash that is left of `--autostash` is a line of a log and no commit.
#[test]
fn an_autostash_entry_needs_no_person() {
    let tmp = repo();
    let d = tmp.path();
    fs::write(d.join("g"), "g").unwrap();
    ok(d, &["add", "g"]);
    ok(d, &["commit", "-q", "-m", "three"]);
    ok(d, &["checkout", "-q", "side"]);
    fs::write(d.join("h"), "h").unwrap();
    ok(d, &["add", "h"]);
    ok(d, &["commit", "-q", "-m", "four"]);
    ok(d, &["checkout", "-q", "main"]);
    fs::write(d.join("g"), "edit").unwrap();
    ok(d, &["merge", "-q", "--autostash", "--no-commit", "side"]);
    let o = run(d, &["merge", "--quit"], &[]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{said}");
    let lines = log(d, "refs/stash");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let who = person(&lines[0]);
    assert_ne!(who.1, "git@stash");
    assert!(is_made_up(who));
}
