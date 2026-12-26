//! While a rebase runs, the edits that `--autostash` set aside are no entry of the stash: what
//! the user does with the stash in between does not touch them.
//!
//! Git behaviour: git-rebase(1) <https://git-scm.com/docs/git-rebase>, `--autostash` and
//! `--quit`. `matches_stock_git` runs every case with stock git as well.
#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};

/// `topic` has c1 to c3; c2 conflicts with `main`. No commit changes `k` and `z`.
const SETUP: &str =
    "set -e; git init -q -b main .; echo 1 > a; echo k > k; echo z > z; git add a k z
git commit -qm base; git checkout -q -b topic
for n in 1 2 3; do echo $n > f$n; [ $n != 2 ] || echo 2 > a; git add a f$n; git commit -qm c$n; done
git checkout -q main; echo 3 > a; git commit -qam m; git checkout -q topic";

/// After a merge the order of `git log` depends on the second in which each commit was made.
const STATE: &str = "git status --porcelain -b; git log --format=%s | sort
git log --first-parent --format=%s; cat k z; ls .git | grep rebase
git stash list | sed 's/On [^:]*: //'; git stash list --format=%H | while read c; do git diff --name-only $c^ $c; done";

/// A rebase that stops at `edit`, and one that stops at a conflict.
const EDIT: &str =
    "echo edit > k; GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/edit/' $P rebase -i --autostash main~1";
const CONFLICT: &str = "echo edit > k; $P rebase --autostash main; echo r > a; git add a";
const APPLY: &str = "echo edit > k; $P rebase --autostash --apply main; echo r > a; git add a";
const PUSH: &str = "echo own > z; $P stash push -q -m own";

/// The same in a linked work tree.
const LINKED: &str = "git worktree add -q -b other linked topic; cd linked; echo edit > k
GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/edit/' $P rebase -i --autostash main~1";

/// A merge that stops, and what makes the file that names its edits unreadable.
const MERGE: &str = "echo edit > k; $P merge -q --autostash main; echo r > a; git add a";
const UNREADABLE: &[&str] = &[
    "chmod 0 .git/MERGE_AUTOSTASH",
    "rm .git/MERGE_AUTOSTASH; mkdir .git/MERGE_AUTOSTASH",
];
const MERGE_ENDS: &[&str] = &[
    "$P merge --continue; echo autostash $? file $(ls .git | grep -c AUTO)",
    "$P merge --abort; echo autostash $? file $(ls .git | grep -c AUTO)",
    "$P merge --quit; echo autostash $? file $(ls .git | grep -c AUTO)",
];

/// What the user does while the rebase is stopped.
const MEANWHILE: &[&str] = &[
    "$P stash list",
    PUSH,
    "echo own > k; $P stash push -q -m own",
    "$P stash clear",
    "$P stash drop",
    "$P stash pop",
];

/// The commit of the edits is gone, or the file that names it is damaged.
const DAMAGE: &[&str] = &[
    "x=$(cat .git/rebase-merge/autostash); rm -f .git/objects/$(echo $x | cut -c1-2)/$(echo $x | cut -c3-)",
    "echo nonsense > .git/rebase-merge/autostash",
    "printf '\\377\\n' > .git/rebase-merge/autostash",
    "git rev-parse HEAD > .git/rebase-merge/autostash",
    "chmod 0 .git/rebase-merge/autostash",
    "rm .git/rebase-merge/autostash; mkdir .git/rebase-merge/autostash",
    "cut -c1-20 .git/rebase-merge/autostash > .git/x; mv .git/x .git/rebase-merge/autostash",
];

/// Another program holds the lock of the stash while the rebase ends.
const LOCK: &str = ": > .git/refs/stash.lock";
const UNLOCK: &str = "rm .git/refs/stash.lock";

/// A rebase that stops at `edit`; at its end the edits do not apply.
const NOT_APPLYING: &str = "git checkout -q main; echo main > k; git commit -qam k
git checkout -q topic; echo edit > k
GIT_SEQUENCE_EDITOR='sed -i.bak 1s/pick/edit/' $P rebase -i --autostash -X theirs main";

const ENDS: &[&str] = &[
    "$P rebase --continue",
    "$P rebase --skip",
    "$P rebase --abort",
    "$P rebase --quit",
];

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("exec 2>&1\n{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_EDITOR", "true")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), text)
}

/// The exit status of every command, what `stash list` or an autostash says, and the state.
fn run(program: &str, commands: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let (code, text) = sh(dir, "git", SETUP);
    assert_eq!(code, Some(0), "{text}");
    let mut all = String::new();
    for command in commands {
        let (code, text) = sh(dir, program, command);
        let said =
            |l: &&str| l.starts_with("stash@") || l.contains("utostash") && !l.contains("Created");
        let mut said: Vec<&str> = text.split(['\n', '\r']).filter(said).collect();
        if text.contains("cannot store ") {
            said.push("cannot store");
        }
        // Newer versions of git use other words for this.
        if text.contains("resulted in conflicts.") {
            said = vec!["it does not apply"];
        }
        // Which status `stash drop` and `pop` have without an entry differs between versions.
        let code = code.filter(|_| command.contains("rebase"));
        all += &format!("$ {command}\n{}\n=> {code:?}\n", said.join("\n"));
    }
    all + &sh(dir, "git", STATE).1
}

fn stock_git() -> bool {
    let there = Command::new("git").arg("--version").output().is_ok();
    if !there {
        eprintln!("stock git not installed; skipped");
    }
    there
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

#[test]
fn the_edits_come_back_without_their_entry() {
    if !stock_git() {
        return;
    }
    let state = run(ARKS, &[EDIT, "$P stash list; $P stash clear", ENDS[0]]);
    assert!(!state.contains("stash@"), "{state}");
    assert!(state.ends_with("base\nedit\nz\n"), "{state}");
}

#[test]
fn quit_puts_the_edits_on_top_of_the_stash() {
    if !stock_git() {
        return;
    }
    let state = run(ARKS, &[EDIT, PUSH, ENDS[3]]);
    assert!(
        state.ends_with("\nk\nz\nstash@{0}: autostash\nstash@{1}: own\nk\nz\n"),
        "{state}"
    );
}

/// arks 1.3.16 and 2.2.5 left the edits in the stash, and an empty file in the state directory.
#[test]
fn a_rebase_of_an_older_release_can_end() {
    if !stock_git() {
        return;
    }
    let old = "git stash store -m autostash $(cat .git/rebase-merge/autostash); : > .git/rebase-merge/autostash";
    for end in [ENDS[0], ENDS[2]] {
        let state = run(ARKS, &[EDIT, old, end]);
        assert!(state.ends_with("base\nedit\nz\n"), "{state}");
        let state = run(ARKS, &[EDIT, old, PUSH, end]);
        assert!(
            state.contains("autostash set aside are in stash@{1}\n"),
            "{state}"
        );
        assert!(
            state.ends_with("\nk\nz\nstash@{0}: own\nstash@{1}: autostash\nz\nk\n"),
            "{state}"
        );
    }
}

#[test]
fn a_damaged_note_does_not_keep_the_rebase_open() {
    if !stock_git() {
        return;
    }
    for damage in DAMAGE {
        for end in ENDS {
            let all = run(ARKS, &[EDIT, damage, end]);
            let (before, state) = all.rsplit_once("=> ").unwrap();
            assert!(state.starts_with("Some(0)\n"), "{before}=> {state}");
            assert!(!state.contains("rebase-merge"), "{before}=> {state}");
        }
    }
}

/// Edits that apply need no entry of the stash. Others are only in their commit then, which
/// the start of the rebase has named.
#[test]
fn a_locked_stash_does_not_keep_the_rebase_open() {
    if !stock_git() {
        return;
    }
    let state = run(ARKS, &[EDIT, LOCK, ENDS[0], UNLOCK]);
    assert!(state.contains("\nApplied autostash.\n"), "{state}");
    assert!(state.ends_with("base\nedit\nz\n"), "{state}");

    let start = format!("{NOT_APPLYING} > .git/said 2>&1");
    // The full name: a short one of digits only is `stash@{<number>}` for `stash apply`.
    let back = "$P reset -q --hard; $P checkout -q main~1
$P stash apply -q $(git rev-parse $(sed -n 's/^Created autostash: //p' .git/said))";
    for end in [ENDS[0], ENDS[3]] {
        let state = run(ARKS, &[&start, LOCK, end, UNLOCK]);
        assert!(
            state.contains("\ncannot store\n=> Some(0)\n"),
            "{end}: {state}"
        );
        assert!(!state.contains("stash@"), "{end}: {state}");
        assert!(!state.contains("rebase-merge"), "{end}: {state}");
        let state = run(ARKS, &[&start, LOCK, end, UNLOCK, back]);
        assert!(state.ends_with("\nedit\nz\n"), "{end}: {state}");
    }
}

#[test]
fn matches_stock_git() {
    if !stock_git() {
        return;
    }
    let mut cases: Vec<Vec<&str>> = Vec::new();
    for end in ENDS {
        cases.extend(MEANWHILE.iter().map(|m| vec![EDIT, m, end]));
        cases.extend(DAMAGE.iter().map(|d| vec![EDIT, d, end]));
        cases.push(vec![PUSH, EDIT, "$P stash list", end]);
        cases.push(vec![CONFLICT, PUSH, end]);
        cases.push(vec![APPLY, end]);
        cases.push(vec![EDIT, LOCK, end, UNLOCK, end]);
        cases.push(vec![NOT_APPLYING, end]);
        cases.push(vec![NOT_APPLYING, LOCK, end, UNLOCK]);
    }
    for damage in UNREADABLE {
        cases.extend(MERGE_ENDS.iter().map(|end| vec![MERGE, damage, end]));
    }
    cases.push(vec![
        "echo edit > k; $P rebase --autostash --exec '$P stash list' main~1",
    ]);
    let own = "echo edit > k; $P rebase --autostash --exec 'echo own > z; $P stash push -q -m own' main~1 main";
    cases.push(vec![own]);
    // Stock git 2.43 lets `gc` remove the edits.
    let gc = "$P gc -q --prune=now";
    if run("git", &[EDIT, gc, ENDS[0]]).contains("Applied") {
        for end in ENDS {
            cases.push(vec![EDIT, gc, end]);
            cases.push(vec![APPLY, gc, end]);
        }
        for end in [
            "$P rebase --continue",
            "$P rebase --abort",
            "$P rebase --quit",
        ] {
            let end = &*format!("cd linked; {end}").leak();
            cases.push(vec![LINKED, gc, end, "cd linked; echo autostash $(cat k)"]);
        }
    }
    let mut wrong = String::new();
    for commands in &cases {
        let (git, arks) = (run("git", commands), run(ARKS, commands));
        if git != arks {
            wrong += &format!("==== git\n{git}\n==== arks\n{arks}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}
