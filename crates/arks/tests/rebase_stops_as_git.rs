//! How `rebase` stops and goes on when a hook, the editor, a signature or a
//! file in the way stops a step, and what `--continue` does with staged
//! changes.
//!
//! Git behaviour: git-rebase(1)
//! <https://git-scm.com/docs/git-rebase#_interactive_mode>, githooks(5)
//! `prepare-commit-msg` <https://git-scm.com/docs/githooks#_prepare_commit_msg>.
//! Every case runs with stock git as well and compares exit status, both
//! streams, the commits, the status, the reflog and what is left in `.git`.
#![cfg(unix)]

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

/// `c1`, `c2`, `c3` on `topic` add a file each; `main` adds another one.
const PLAIN: &str = "echo a > a; git add a; git commit -qm base; git checkout -q -b topic
for i in 1 2 3; do echo $i > f$i; git add f$i; git commit -qm c$i; done
git checkout -q main; echo m > m; git add m; git commit -qm m; git checkout -q topic
";

/// `c2` changes `a`, and so does `main`.
const CONFLICT: &str = "echo a > a; git add a; git commit -qm base; git checkout -q -b topic
echo 1 > f1; git add f1; git commit -qm c1; echo t > a; git commit -qam c2
echo 3 > f3; git add f3; git commit -qm c3
git checkout -q main; echo m > a; git commit -qam m; git checkout -q topic
";

/// `c3` conflicts, after a commit that can meld and before another.
const LATE_CONFLICT: &str = "echo a > a; git add a; git commit -qm base; git checkout -q -b topic
for i in 1 2 3 4; do echo $i > f$i; [ $i != 3 ] || echo t > a; git add .; git commit -qm c$i; done
git checkout -q main; echo m > a; git commit -qam m; git checkout -q topic
";

/// `$1` is a hook, `$2` its body.
const HOOK: &str =
    "hook() { printf '#!/bin/sh\\n%s\\n' \"$2\" > .git/hooks/$1; chmod +x .git/hooks/$1; }
";

const FAILS_C2: &str =
    "hook prepare-commit-msg 'case \"$(cat \"$1\")\" in *c2*) echo no >&2; exit 1;; esac'
";

/// `c4` removes `f2` again, so an untracked `f2` can lie where `c2` needs it.
const IN_THE_WAY: &str = "git rm -q f2; git commit -qm c4; echo mine > f2
";

const CONTINUE: &str = "$P rebase --continue";
/// The editor puts a word before the message.
const EDIT_CONTINUE: &str = "GIT_EDITOR='sed -i.bak 1s/^/edited-/' $P rebase --continue";
const NO_HOOK: &str = "rm -f .git/hooks/prepare-commit-msg";
const RESOLVE: &str = "echo r > a; git add a";

/// Start an interactive rebase with `verb` for the second commit.
fn interactive(verb: &str) -> String {
    format!("GIT_SEQUENCE_EDITOR='sed -i.bak 2s/pick/{verb}/' $P rebase -i main")
}

fn sh(dir: &Path, program: &str, script: &str) -> (Option<i32>, String, String) {
    let out = Command::new("sh")
        .args(["-c", &format!("{HOOK}{script}")])
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("P", program)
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
        .env("TERM", "xterm")
        .env("LC_ALL", "C")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("run sh");
    let text = |b: &[u8]| {
        String::from_utf8_lossy(b)
            // Progress, and how git versions clear it.
            .replace('\r', "\n")
            .replace("\x1b[K", "")
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.is_empty() && !l.starts_with("Rebasing ("))
            // What the signing program said is told in other words.
            .filter(|l| !l.starts_with("error: gpg failed") && *l != "(no gpg output)")
            .filter(|l| !l.starts_with("commit -S: "))
            .map(|l| format!("{l}\n"))
            .collect::<String>()
    };
    (out.status.code(), text(&out.stdout), text(&out.stderr))
}

const STATE: &str = "git log --format='%an|%s|%b' --name-status main..HEAD; git status --porcelain
if [ -d .git/rebase-merge ] || [ -d .git/rebase-apply ]; then echo 'in progress'
for f in REBASE_HEAD MERGE_MSG CHERRY_PICK_HEAD; do [ -e .git/$f ] && echo $f; done; fi
git reflog --format=%gs; [ ! -e .git/pairs ] || cat .git/pairs";

/// The words are those of git 2.43. Next to another git only exit status and
/// state count.
fn same_words() -> bool {
    let out = Command::new("git").arg("--version").output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(" 2.43."))
}

fn report(program: &str, setup: &str, steps: &[&str], words: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("r");
    fs::create_dir(&root).unwrap();
    let (code, _, err) = sh(
        &root,
        program,
        &format!("set -e; git init -q -b main .\n{setup}"),
    );
    assert_eq!(code, Some(0), "{err}");
    let mut out = String::new();
    for s in steps {
        let (code, o, e) = sh(&root, program, s);
        let said = if words {
            format!("{o}--\n{e}")
        } else {
            String::new()
        };
        out += &format!("$ {s}\n{said}=> {code:?}\n");
    }
    out + &sh(&root, program, STATE).1
}

/// Run each list of steps with git and with arks.
fn same(setup: &str, start: &str, ways: &[&[&str]]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let words = same_words();
    let mut wrong = String::new();
    for way in ways {
        let steps: Vec<&str> = std::iter::once(start).chain(way.iter().copied()).collect();
        let git = report("git", setup, &steps, words);
        let arks = report(env!("CARGO_BIN_EXE_arks"), setup, &steps, words);
        if git != arks {
            wrong += &format!("==== git\n{git}==== arks\n{arks}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_hook_that_stops_a_pick_puts_the_step_back() {
    // Newer versions run the step again without a word.
    if !same_words() {
        return;
    }
    let setup = format!("{PLAIN}{FAILS_C2}");
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &[NO_HOOK, CONTINUE],
        &[NO_HOOK, "git commit -q -m own", CONTINUE],
        &[NO_HOOK, "echo x >> f2", CONTINUE],
        &[NO_HOOK, "git reset -q --hard", CONTINUE],
        &["$P rebase --skip"],
        &["$P rebase --abort"],
    ];
    same(&setup, "$P rebase main", ways);
    same(&setup, &interactive("reword"), &[&[CONTINUE]]);
    same(&setup, &interactive("edit"), &[&[CONTINUE]]);
}

#[test]
fn the_apply_backend_does_not_run_that_hook() {
    let setup = format!("{PLAIN}{FAILS_C2}");
    same(&setup, "$P rebase --apply main", &[&[]]);
}

/// The user edits the message of a squash, so git makes it with `git commit`.
#[test]
fn a_hook_that_stops_a_squash_waits_for_continue() {
    let setup = format!("{PLAIN}{FAILS_C2}");
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &[NO_HOOK, CONTINUE],
        &[NO_HOOK, "git commit -q -m own", CONTINUE],
        &[NO_HOOK, "git reset -q --hard", CONTINUE],
        &["$P rebase --skip"],
        &["$P rebase --abort"],
    ];
    same(&setup, &interactive("squash"), ways);
}

#[test]
fn a_failing_editor() {
    let failing = |verb| format!("GIT_EDITOR=false {}", interactive(verb));
    // The commit of a `reword` is made before the editor starts.
    let again = format!("GIT_EDITOR=false {CONTINUE}");
    same(
        PLAIN,
        &failing("reword"),
        &[
            &[CONTINUE],
            &[&again],
            &["echo x >> f2; git add f2", EDIT_CONTINUE],
        ],
    );
    let empty = format!("GIT_EDITOR='cp /dev/null' {}", interactive("reword"));
    same(PLAIN, &empty, &[&[CONTINUE]]);
    same(
        PLAIN,
        &failing("squash"),
        &[&[CONTINUE], &[&again, CONTINUE]],
    );
}

/// Lines that meld into one commit: the editor starts once, at the end of the
/// run, with all messages; `--continue` always starts it.
#[test]
fn a_run_of_squashes_is_edited_once() {
    // Puts a word before line 1, a comment, and one after the last message.
    let editor = "GIT_EDITOR='sed -i.bak -e \"1s/^/edited-/\" -e \"s/^c/C/\"'";
    let resolved = format!("{RESOLVE}; {editor} $P rebase --continue");
    for first in ["squash", "fixup", "fixup -C", "fixup -c"] {
        for second in ["pick", "squash", "fixup"] {
            let start = format!(
                "{editor} GIT_SEQUENCE_EDITOR='sed -i.bak -e \"2s/pick/{first}/\" -e \"3s/pick/{second}/\"' $P rebase -i main"
            );
            same(PLAIN, &start, &[&[]]);
            same(CONFLICT, &start, &[&[&resolved]]);
        }
    }
    // The last line of a run is left out, and another run follows.
    let start = "GIT_SEQUENCE_EDITOR='sed -i.bak -e 2s/pick/squash/ -e \"3s/pick/squash/\"' $P rebase -i main";
    same(CONFLICT, start, &[&["$P rebase --skip"]]);
    // The user commits the resolution by hand, and stages more or does not.
    let own = format!("{RESOLVE}; git commit -q -m own");
    let more = format!("{own}; echo z > z; git add z");
    same(
        CONFLICT,
        &interactive("squash"),
        &[&[&own, CONTINUE], &[&more, CONTINUE]],
    );
}

/// The end of a run is left out: the commit gets the message without it.
#[test]
fn a_run_without_its_last_line_has_its_message() {
    let own = format!("{RESOLVE}; git commit -q -m own");
    let amended = format!("{RESOLVE}; git commit -q --amend -m own");
    // git leaves REBASE_HEAD behind a run that ends the rebase.
    let clean = "test -d .git/rebase-merge || rm -f .git/REBASE_HEAD";
    for second in ["squash", "fixup", "fixup -C"] {
        for third in ["squash", "fixup", "fixup -C"] {
            for fourth in ["pick", "squash"] {
                let start = format!(
                    "GIT_SEQUENCE_EDITOR='sed -i.bak -e \"2s/pick/{second}/\" -e \"3s/pick/{third}/\" -e \"4s/pick/{fourth}/\"' $P rebase -i main"
                );
                same(
                    LATE_CONFLICT,
                    &start,
                    &[
                        &["$P rebase --skip", clean],
                        &["git checkout -q HEAD -- .", CONTINUE, clean],
                        &[&own, CONTINUE, clean],
                        &[&amended, CONTINUE, clean],
                    ],
                );
            }
        }
    }
}

#[test]
fn continue_after_a_conflict() {
    let fails = format!("GIT_EDITOR=false {CONTINUE}");
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &[RESOLVE, CONTINUE],
        &[RESOLVE, EDIT_CONTINUE],
        &[RESOLVE, &fails, CONTINUE],
        &[RESOLVE, "echo x >> f1", CONTINUE],
        &["git checkout -q HEAD -- a; git add a", CONTINUE],
        &[RESOLVE, "git commit -q -m own", CONTINUE],
    ];
    same(CONFLICT, "$P rebase main", ways);
    let hook = format!("{CONFLICT}{FAILS_C2}");
    let ways: &[&[&str]] = &[
        &[RESOLVE, CONTINUE],
        &[RESOLVE, CONTINUE, NO_HOOK, CONTINUE],
        &[RESOLVE, CONTINUE, "$P rebase --skip"],
    ];
    same(&hook, "$P rebase main", ways);
}

#[test]
fn continue_under_apply_wants_staged_changes() {
    let start = "$P rebase --apply main";
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &[RESOLVE, EDIT_CONTINUE],
        &[RESOLVE, "echo x >> f1", CONTINUE],
        &["git checkout -q HEAD -- a; git add a", CONTINUE],
    ];
    same(CONFLICT, start, ways);
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &["rm f2", CONTINUE, CONTINUE],
        &["rm f2; echo 2 > f2; git add f2", CONTINUE],
        &["rm f2", "$P rebase --skip"],
        &["$P rebase --skip"],
    ];
    same(&format!("{PLAIN}{IN_THE_WAY}"), start, ways);
}

/// A commit that is skipped, or that the user commits by hand, counts as the commit that HEAD
/// is at. `STATE` prints what the hook got.
#[test]
fn the_hook_is_told_of_a_skipped_commit() {
    let setup = format!("{CONFLICT}hook post-rewrite 'cat > .git/pairs'\n");
    let by_hand = "echo mine > a; git commit -qam own";
    let ways: &[&[&str]] = &[
        &["$P rebase --skip"],
        &[RESOLVE, CONTINUE],
        &[by_hand, CONTINUE],
    ];
    same(&setup, "$P rebase --apply main", ways);
    same(&setup, "$P rebase --merge main", ways);
}

/// `rebase.backend` counts where no option names a backend or needs the other one.
#[test]
fn the_setting_names_the_backend() {
    let applies: &[&[&str]] = &[&["[ -d .git/rebase-apply ]", "$P rebase --abort"]];
    for (setting, options) in [
        ("apply", ""),
        ("apply", "-f"),
        ("apply", "--signoff"),
        ("apply", "--merge"),
        ("apply", "-i"),
        ("apply", "--exec true"),
        ("apply", "--keep-empty"),
        ("apply", "--no-keep-empty"),
        ("apply", "--empty=drop"),
        ("apply", "-X patience"),
        ("apply", "--reapply-cherry-picks"),
        ("apply", "--update-refs"),
        ("merge", ""),
        ("merge", "--apply"),
        ("nonsense", ""),
        ("nonsense", "--merge"),
        ("nonsense", "--apply"),
        ("Apply", ""),
        ("", ""),
    ] {
        let start = format!("$P -c rebase.backend={setting} rebase {options} main >/dev/null 2>&1");
        same(CONFLICT, &start, applies);
    }
}

/// `rebase --apply` makes a patch of each commit, and an empty commit has none.
#[test]
fn an_empty_commit_stops_the_apply_backend() {
    let empty = "git commit -q --allow-empty -m empty";
    let setup = format!("{PLAIN}{empty}; {empty}2; echo 4 > f4; git add f4; git commit -qm c4\n");
    let skip = "$P rebase --skip";
    let own = "git commit -q --allow-empty -m own";
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &["echo new > new; git add new", CONTINUE, skip],
        &[skip],
        &[skip, skip],
        &[own, skip, skip],
        &["$P rebase --abort"],
        &["$P rebase --quit"],
    ];
    same(&setup, "$P rebase --apply main", ways);
    same(
        &setup,
        "$P -c rebase.backend=apply rebase main",
        &[&[skip, skip]],
    );
    same(&setup, "$P rebase --merge main", &[&[]]);
    // The hooks of a patch do not run for a commit without one.
    let hooks = "hook applypatch-msg 'echo message >&2'; hook post-rewrite 'cat > .git/pairs'\n";
    let hooks = format!("{setup}{hooks}");
    let staged = "echo new > new; git add new";
    let ways: &[&[&str]] = &[&[skip, skip], &[own, skip, skip], &[staged, CONTINUE, skip]];
    same(&hooks, "$P rebase --apply main", ways);
    // The first commit on the new base, and one that has HEAD as its parent.
    let first = format!("{PLAIN}git checkout -q -b first main~1; {empty}\n");
    same(&first, "$P rebase --apply main", &[&[], &[skip]]);
    let quiet = "$P rebase --apply --quiet --onto topic~1 main";
    same(&format!("{PLAIN}{empty}\n"), quiet, &[&[skip]]);
}

/// A new base that holds the whole branch: `rebase --apply` replays nothing, and an empty
/// commit does not come twice.
#[test]
fn a_new_base_that_holds_the_branch_replays_nothing() {
    let more = "git commit -q --allow-empty -m empty; git checkout -q -b ahead
echo h > h; git add h; git commit -qm h; git checkout -q topic\n";
    let setup = format!("{PLAIN}{more}");
    let detached = format!("{setup}git checkout -q --detach\n");
    for rest in ["--onto ahead main", "--quiet --onto ahead main", "ahead"] {
        let start =
            format!("$P rebase --apply {rest}; git log --format=%s ahead..; git status -sb");
        same(&setup, &start, &[&[]]);
        same(&detached, &start, &[&[]]);
    }
    let edits = format!("{setup}echo edit >> a\n");
    same(
        &edits,
        "$P rebase --apply --autostash --onto ahead main >/dev/null; cat a",
        &[&[]],
    );
    let configured = format!("{setup}git branch -q -u ahead\n");
    same(&configured, "$P rebase --apply", &[&[]]);
}

#[test]
fn a_file_in_the_way_puts_the_step_back() {
    let ways: &[&[&str]] = &[
        &[CONTINUE],
        &["rm f2", CONTINUE],
        &["git add f2", CONTINUE],
        &["rm f2", "$P rebase --skip"],
        &["$P rebase --skip"],
    ];
    same(&format!("{PLAIN}{IN_THE_WAY}"), "$P rebase main", ways);
}

#[test]
fn an_edit_stop_takes_staged_changes_into_the_commit() {
    let stage = "echo x >> f2; git add f2";
    let fails = format!("GIT_EDITOR=false {CONTINUE}");
    let hook = format!("hook prepare-commit-msg 'exit 1'; {stage}");
    let pre_commit = format!("hook pre-commit 'exit 1'; {stage}");
    let ways: &[&[&str]] = &[
        &[stage, EDIT_CONTINUE],
        &[stage, &fails, EDIT_CONTINUE],
        &[&hook, CONTINUE],
        &[&pre_commit, CONTINUE],
        &["echo n > n; git add n", CONTINUE],
        &["git rm -q f2", CONTINUE],
        &["echo x >> f2", CONTINUE],
        &[stage, "echo y >> f2", CONTINUE],
        &[stage, "git commit -q -m own", stage, CONTINUE],
        &[stage, "git commit -q --amend -m own", CONTINUE],
        &[stage, "git commit -q --amend -m own", stage, CONTINUE],
        &["git reset -q --soft HEAD~1", CONTINUE],
        &["git reset -q HEAD~1", CONTINUE],
        &[stage, "$P rebase --skip"],
    ];
    same(PLAIN, &interactive("edit"), ways);
    // The commit fast-forwards.
    let start = interactive("edit")
        .replace("-i main", "-i main~1")
        .replace("2s/", "1s/");
    let stage = "echo x >> f1; git add f1";
    same(PLAIN, &start, &[&[stage, EDIT_CONTINUE]]);
}

#[test]
fn staged_changes_at_another_stop_are_refused() {
    let stage = "echo x >> f1; git add f1";
    // A form that the `sed` of BSD and macOS takes too.
    let start = "GIT_SEQUENCE_EDITOR='sed -i.bak \"1s/$/\\\nbreak/\"' $P rebase -i main";
    same(
        PLAIN,
        start,
        &[&[stage, CONTINUE], &["echo x >> f1", CONTINUE]],
    );
}

#[test]
fn a_failing_signature() {
    let setup = format!(
        "{PLAIN}git config user.signingkey k; git config gpg.program \"$PWD/.git/gpg\"\nprintf '#!/bin/sh\\ncat > /dev/null; exit 1\\n' > .git/gpg; chmod +x .git/gpg"
    );
    same(&setup, "$P rebase -S main", &[&[CONTINUE]]);
    same(&setup, "$P rebase --apply -S main", &[&[CONTINUE]]);
}

/// The hook learns the commit that is there in the end.
#[test]
fn post_rewrite_follows_an_amended_commit() {
    let setup = format!(
        "{PLAIN}hook post-rewrite 'exec >&2; echo by $1; while read a b; do git log -1 --format=%s $a; git log -1 --format=%s $b; done'"
    );
    let stage = "echo x >> f2; git add f2";
    same(
        &setup,
        &interactive("edit"),
        &[
            &[stage, EDIT_CONTINUE],
            &[stage, "git commit -q --amend -m own 2> /dev/null", CONTINUE],
        ],
    );
}
