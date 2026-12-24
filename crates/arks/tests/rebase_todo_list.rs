//! A todo list that cannot run stops `rebase -i` before its first step.
//!
//! Git behaviour: git-rebase(1) <https://git-scm.com/docs/git-rebase> and
//! `rebase.missingCommitsCheck` in git-config(1). `matches_stock_git` runs
//! every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `topic` has c1, c2 and c3, a file each; `main` is one commit ahead of
/// their base. `$CLASH` makes c2 conflict with it. `t` is an annotated tag on c1, and `again`
/// has the change of `main`.
const SETUP: &str = "set -e; git init -q -b main .; echo 1 > a; echo k > k; git add a k; git commit -qm base
git checkout -q -b topic; for n in 1 2 3; do echo $n > f$n; git add f$n
[ $n = 2 ] && [ -n \"$CLASH\" ] && echo 2 > a; git commit -qam c$n; done
git checkout -q main; echo m > m; echo 3 > a; git add m; git commit -qam m
git checkout -q -b merged topic~2; git merge -q --no-ff -m merge main
git checkout -q -b again topic~2; git cherry-pick main >/dev/null; git tag -a t -m t topic~2; git checkout -q topic";

/// What is there after the last command.
const STATE: &str = "ls .git | grep -E 'rebase-|(MERGE|PICK)_HEAD$'; git log --format='%s|%b' main..HEAD
git log --format=%s -1 main; git status --porcelain; cat k; git stash list; git for-each-ref --format='%(refname) %(subject)'";

fn sh(dir: &Path, program: &str, clash: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("CLASH", clash)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout)
        // Progress; newer versions of git end it differently.
        .replace("\r\x1b[K", "")
        .replace(program, "git");
    (out.status.code(), text)
}

/// `rebase -i main` with the list edited by `sed`.
fn edited(sed: &str) -> String {
    format!("GIT_SEQUENCE_EDITOR='sed -i.bak {sed}' $P rebase -i main")
}

/// The same with an edit of a tracked file, which `--autostash` sets aside.
fn edited_beside_an_edit(sed: &str) -> String {
    format!("echo edit > k; {} --autostash", edited(sed))
}

/// The output (with `words`) and exit status of every command, then the state.
fn run(program: &str, clash: &str, commands: &[String], words: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, text) = sh(dir, "git", clash, SETUP);
    assert_eq!(code, Some(0), "{text}");
    let mut all = String::new();
    for command in commands {
        let (code, text) = sh(dir, program, clash, command);
        let text = if words { text.as_str() } else { "" };
        all += &format!("$ {command}\n{text}=> {code:?}\n");
    }
    all + &sh(dir, program, clash, STATE).1
}

/// The words are those of git 2.43. Next to another git only exit status and
/// state count.
fn same_words() -> bool {
    let out = Command::new("git").arg("--version").output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" 2.43."))
}

fn stock_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Each edit of the list with whether it can run.
const LISTS: &[(&str, bool)] = &[
    ("1s/pick/squash/", false),
    ("1s/pick/fixup/", false),
    ("\"1s/pick/fixup -C/\"", false),
    ("-e 1s/pick/drop/ -e 2s/pick/squash/", false),
    ("-e \"1s/^/noop\\\\\n/\" -e 1s/pick/squash/", false),
    ("-e \"1s/^/exec true\\\\\n/\" -e 1s/pick/squash/", true),
    ("-e 1s/pick/reword/ -e 2s/pick/squash/", true),
    ("1s/pick/pikc/", false),
    ("3s/pick/pikc/", false),
    ("-e 1s/pick/foo/ -e 2s/pick/squash/ -e 3s/pick/bar/", false),
    ("\"2s/pick [0-9a-f]*/pick 1234567/\"", false),
    ("2s/.*/pick/", false),
    ("2s/.*/exec/", false),
    ("2s/.*/label/", false),
    ("\"2s/.*/fixup -C/\"", false),
    ("\"2s/.*/update-ref/\"", false),
    ("\"2s/.*/update-ref zz/\"", false),
    ("\"2s@.*@update-ref refs/heads/a..b@\"", false),
    ("\"2s@.*@update-ref refs/heads/zz@\"", true),
    ("-e \"1s/^/# note\\\\\n\\\\\n/\" -e 3s/pick/pikc/", false),
    ("\"1s/^/noop x\\\\\n/\"", false),
    ("2d", true),
    ("\"2s/^/  /\"", true),
];

/// Nothing is replayed, and `--abort` puts the branch back.
#[test]
fn a_list_that_cannot_run_changes_nothing() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for (sed, runs) in LISTS {
        let commands = [
            edited(sed),
            "git log --format=%s -1".into(),
            "$P rebase --abort".into(),
        ];
        let text = run(ARKS, "", &commands, true);
        let stopped = text.contains("You can fix this with 'git rebase --edit-todo'");
        assert_eq!(stopped, !runs, "{sed}: {text}");
        if stopped {
            assert!(text.contains("%s -1\nm\n=> Some(0)"), "{sed}: {text}");
            assert!(text.contains("c3|\nc2|\nc1|\n"), "{sed}: {text}");
        }
    }
}

/// The commands to compare, with a value for `$CLASH`.
fn cases() -> Vec<(&'static str, Vec<String>)> {
    let go = || "$P rebase --continue".to_string();
    let retry = |sed: &str| format!("GIT_SEQUENCE_EDITOR='sed -i.bak {sed}' $P rebase --edit-todo");
    let s = |t: &str| t.to_string();
    let error = || "git config rebase.missingCommitsCheck error".to_string();
    let mut all: Vec<(&str, Vec<String>)> = LISTS
        .iter()
        // The text after the wrong line is quoted, with the help below the list.
        .filter(|(sed, _)| !sed.contains("noop x"))
        .map(|(sed, _)| ("", vec![edited(sed), go()]))
        .collect();
    all.extend([
        (
            "",
            vec![edited("1s/pick/pikc/"), retry("1s/pikc/pick/"), go()],
        ),
        (
            "",
            vec![
                edited("3s/pick/pikc/"),
                retry("1s/pick/drop/"),
                go(),
                s("$P rebase --skip"),
            ],
        ),
        (
            "",
            vec![
                edited("\"1s/$/\\\\\nbreak/\""),
                retry("1s/pick/squash/"),
                go(),
            ],
        ),
        (
            "",
            vec![edited("\"1s/$/\\\\\nbreak/\""), retry("1s/pick/zz/"), go()],
        ),
        ("", vec![edited("\"1s/$/\\\\\nbreak/\""), retry("d"), go()]),
        (
            "",
            vec![error(), edited("2,3d"), go(), retry("s/x/x/"), go()],
        ),
        ("", vec![error(), edited("2s/pick/drop/")]),
        (
            "",
            vec![error(), edited("\"1s/$/\\\\\nbreak/\""), retry("1d"), go()],
        ),
        (
            "",
            vec![
                s("git config rebase.missingCommitsCheck warn"),
                edited("2d"),
            ],
        ),
        // A commit that is there already is the user's decision under `-i`.
        (
            "",
            vec![s(
                "GIT_SEQUENCE_EDITOR='sed -i.bak 2p' $P rebase -i --empty=drop main",
            )],
        ),
        (
            "",
            vec![s(
                "GIT_SEQUENCE_EDITOR='sed -i.bak 2p' $P rebase -i --empty=keep main",
            )],
        ),
        (
            "",
            vec![
                s("GIT_SEQUENCE_EDITOR='sed -i.bak 2p' $P rebase -i main >/dev/null 2>&1"),
                go(),
            ],
        ),
        (
            "",
            vec![
                s("GIT_SEQUENCE_EDITOR='sed -i.bak 2p' $P rebase -i main >/dev/null 2>&1"),
                s("git commit -q --allow-empty -m twice"),
                go(),
            ],
        ),
        ("", vec![edited("\"2s/pick [0-9a-f]*/pick merged/\""), go()]),
        ("", vec![edited("\"2s/pick [0-9a-f]*/squash merged/\"")]),
        ("", vec![edited("\"2s/pick [0-9a-f]*/drop merged/\"")]),
        (
            "",
            vec![
                edited("1s/pick/edit/"),
                s("sed -i.bak '1s/pick [0-9a-f]*/reword merged/' .git/rebase-merge/git-rebase-todo"),
                go(),
            ],
        ),
        (
            "clash",
            vec![
                edited("s/x/x/"),
                s("sed -i.bak 1s/.*/zz/ .git/rebase-merge/git-rebase-todo"),
                go(),
                s("echo r > a; git add a"),
                go(),
                s("$P rebase --skip"),
            ],
        ),
        (
            "clash",
            vec![edited("2s/pick/squash/"), s("cat .git/MERGE_MSG")],
        ),
        (
            "clash",
            vec![
                s("$P rebase main"),
                s("$P rebase main"),
                s("$P rebase --apply main"),
            ],
        ),
        (
            "clash",
            vec![
                s("$P rebase --apply main >/dev/null 2>&1"),
                s("$P rebase main"),
                s("$P rebase -i main"),
            ],
        ),
        (
            "clash",
            vec![
                s("git format-patch -q -1 main -o p; git am p/* >/dev/null 2>&1; rm -r p"),
                s("$P rebase main"),
                s("$P rebase --quit"),
            ],
        ),
        // The edit comes back with `--abort` and at the end.
        (
            "",
            vec![
                edited_beside_an_edit("1s/pick/squash/"),
                s("$P rebase --abort"),
            ],
        ),
        (
            "",
            vec![
                edited_beside_an_edit("3s/pick/pikc/"),
                s("$P rebase --quit"),
            ],
        ),
        (
            "",
            vec![
                edited_beside_an_edit("1s/pick/pikc/"),
                go(),
                retry("1s/pikc/pick/"),
                go(),
            ],
        ),
        // An annotated tag names its commit.
        ("", vec![edited("\"1s/pick [0-9a-f]*/pick t/\""), go()]),
        ("", vec![edited("\"1s/pick [0-9a-f]*/edit t/\""), go()]),
        // `--exec` keeps a commit whose change is there already, `-i` asks.
        (
            "",
            vec![s(
                "git checkout -q again; $P rebase --reapply-cherry-picks --exec true main 2>/dev/null",
            )],
        ),
        (
            "",
            vec![s(
                "git checkout -q again; $P rebase --reapply-cherry-picks --exec true --empty=drop main 2>/dev/null",
            )],
        ),
        (
            "",
            vec![s(
                "git checkout -q again; $P rebase -i --reapply-cherry-picks --exec true main >/dev/null 2>&1",
            )],
        ),
        ("", vec![s("$P rebase --signoff main~1")]),
        (
            "clash",
            vec![
                s("$P rebase --signoff main"),
                s("echo r > a; git add a; cat .git/MERGE_MSG"),
                go(),
            ],
        ),
    ]);
    for sed in [
        "2s/pick/squash/",
        "2s/pick/edit/",
        "2s/pick/reword/",
        "2s/pick/fixup/",
        "\"2s/pick/fixup -C/\"",
        "-e 2s/pick/squash/ -e \"3s/pick/fixup -C/\"",
    ] {
        all.push((
            "",
            vec![
                format!("{} --signoff", edited(sed)),
                s("test ! -d .git/rebase-merge || { echo x >> f2; git add f2; }"),
                go(),
            ],
        ));
    }
    all
}

/// The words of git 2.56.1 about a merge commit in a line that cannot take one.
#[test]
fn a_merge_commit_in_the_list_is_refused() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let hint = "hint: Disable this message with \"git config set advice.rebaseTodoError false\"\n";
    for (word, said) in [
        (
            "pick",
            "error: 'pick' does not accept merge commits\nhint: 'pick' does not take a merge commit. If you wanted to\nhint: replay the merge, use 'merge -C' on the commit.\n",
        ),
        (
            "reword",
            "error: 'reword' does not accept merge commits\nhint: 'reword' does not take a merge commit. If you wanted to\nhint: replay the merge and reword the commit message, use\nhint: 'merge -c' on the commit\n",
        ),
        (
            "edit",
            "error: 'edit' does not accept merge commits\nhint: 'edit' does not take a merge commit. If you wanted to\nhint: replay the merge, use 'merge -C' on the commit, and then\nhint: 'break' to give the control back to you so that you can\nhint: do 'git commit --amend && git rebase --continue'.\n",
        ),
        (
            "fixup",
            "error: cannot squash merge commit into another commit\n",
        ),
    ] {
        let list = edited(&format!("\"2s/pick [0-9a-f]*/{word} merged/\""));
        let text = run(ARKS, "", std::slice::from_ref(&list), true);
        let hint = if word == "fixup" { "" } else { hint };
        let whole = format!("{said}{hint}error: invalid line 2: {word} merged");
        assert!(text.contains(&whole), "{text}");
        let quiet = "git config advice.rebaseTodoError false".to_string();
        let text = run(ARKS, "", &[quiet, list], true);
        assert!(!text.contains("hint:"), "{text}");
    }
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    let words = same_words();
    // arks refuses a merge commit before the first step and signs off in `--continue`,
    // as git 2.56.1. A git that does not is not asked about it.
    let merged = edited("\"2s/pick [0-9a-f]*/pick merged/\"");
    let refused = run("git", "", &[merged], true).contains("does not accept merge commits");
    let signed = [
        "$P rebase --signoff main",
        "echo r > a; git add a",
        "$P rebase --continue",
    ];
    let signed = run("git", "clash", &signed.map(String::from), false).contains("c2|Signed-off-by");
    let other_rule =
        |c: &String| !refused && c.contains(" merged") || !signed && c.contains("--signoff");
    for (clash, commands) in cases() {
        if commands.iter().any(other_rule) {
            continue;
        }
        let (git, arks) = (
            run("git", clash, &commands, words),
            run(ARKS, clash, &commands, words),
        );
        if git != arks {
            wrong += &format!("==== git\n{git:?}\n==== arks\n{arks:?}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
