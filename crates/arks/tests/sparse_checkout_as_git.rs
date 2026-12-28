//! Commands that go to a commit with other files outside of a sparse checkout, compared with
//! stock git, which is only a test oracle. <https://git-scm.com/docs/git-sparse-checkout>
#![cfg(unix)]

use std::process::Command;

/// Sparse on `d1`; `$COMING` is what `other` changes, `$MINE` what the user did.
const SETUP: &str = r#"set -e; git init -q -b main .; mkdir d1 d3; echo 1 > d1/f; echo 1 > d3/f; git add .
git commit -qm base; git checkout -q -b other; eval "$COMING"; git add -A; git commit -qm other
git checkout -q main; git sparse-checkout set d1; eval "$MINE"; set +e"#;

const STATE: &str = r#"echo "= $?"; grep '^error: ' words; rm words; find . -name .git -prune -o -type f -print | sort | while read f; do
echo "$f: $(cat "$f")"; done; git ls-files -t; git ls-files -s; git status --porcelain; git log --format=%s -1"#;

fn run(program: &str, coming: &str, mine: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args([
            "-c",
            &format!("{SETUP}\n{command} 2>words >/dev/null\n{STATE}"),
        ])
        .current_dir(tmp.path())
        .env("P", program)
        .env("COMING", coming)
        .env("MINE", mine)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn what_is_outside_stays_outside() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for coming in [
        "echo 2 > d3/f",
        "git rm -q d3/f; echo 2 > d1/f",
        "mkdir d4; echo 4 > d4/f; echo 9 > d1/new",
    ] {
        // Nothing, an edit inside, and a file outside in spite of the mark: the same, or edited.
        for mine in [
            "true",
            "echo e > d1/mine",
            "mkdir d3; echo 1 > d3/f",
            "mkdir d3; echo mine > d3/f",
        ] {
            for command in [
                "$P switch other",
                "$P checkout other",
                "$P merge other",
                "$P reset -q --hard other 2>/dev/null; (exit $?)",
                "$P cherry-pick other",
                "$P rebase other",
            ] {
                let git = run("git", coming, mine, command);
                let arks = run(env!("CARGO_BIN_EXE_arks"), coming, mine, command);
                assert!(git.contains("= "), "{coming} {mine}: {git}");
                if git != arks {
                    wrong += &format!(
                        "== {coming} | {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// An unchanged file outside goes, a changed one stays. `d1/f` is what the commit changes.
#[test]
fn a_file_of_the_user_outside_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for (mine, stays) in [
        ("echo 1 > d3/f", false),
        ("echo 5 > d3/f", true),
        (
            "git update-index --no-skip-worktree d3/f; echo 1 > d3/f; git update-index --refresh; touch -r d3/f t; echo 5 > d3/f; touch -r t d3/f; rm t",
            true,
        ),
        ("echo 5 > d3/f; chmod 0 d3/f", true),
        ("echo 1 > d3/f; chmod +x d3/f", true),
        ("ln -s ../d1/f d3/f", true),
        ("mkdir d3/f; echo 5 > d3/f/mine", true),
    ] {
        for drop in ["", "git update-index --no-skip-worktree d3/f; "] {
            let mine = format!("mkdir d3; {mine}; {drop}");
            for command in ["$P switch other", "$P cherry-pick other", "$P reset -q"] {
                let look = "ls d3 2>/dev/null; chmod 644 d3/f 2>/dev/null; cat d3/f d3/f/mine 2>/dev/null; rm -rf d3; true";
                let command = format!(
                    "{command} >/dev/null 2>words; s=$?; ({look}) > seen; echo $s >> seen; mv seen d1/seen; rm -f words; true"
                );
                let of = |program| run(program, "echo 2 > d1/f", &mine, &command);
                let (git, arks) = (of("git"), of(env!("CARGO_BIN_EXE_arks")));
                let seen = |text: &str| text.split("./d1/seen:").nth(1).unwrap_or("").to_string();
                let there = seen(&arks).starts_with(" f\n");
                // Without `--hard` the files are left alone.
                let stays = stays || command.contains("reset");
                if there != stays || seen(&git).starts_with(" f\n") != stays {
                    wrong += &format!("== {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The stash holds no deletion of the files outside, and paths that are asked for come.
#[test]
fn a_stash_and_a_checkout_of_paths() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for command in [
        "$P stash -q; git diff --name-status HEAD stash",
        "$P stash -q; $P stash pop -q",
        "$P checkout -q other -- d3",
        "$P reset -q other",
        "mkdir d3; echo 1 > d3/f; $P reset -q other",
        "mkdir d3; echo 1 > d3/f; $P reset -q",
        "mkdir d3; echo 1 > d3/f; $P stash -q",
        "git checkout -q d1/f; mkdir d3; echo 1 > d3/f; $P stash -q",
        "mkdir d3; echo 5 > d3/f; $P stash -q",
    ] {
        let of = |program| run(program, "echo 2 > d3/f", "echo e > d1/f", command);
        assert_eq!(of(env!("CARGO_BIN_EXE_arks")), of("git"), "{command}");
    }
}

/// A missing file without the mark is not taken for one outside. arks stops there; git writes the
/// file again.
#[test]
fn only_the_mark_counts() {
    for command in ["$P switch other", "$P merge other"] {
        let arks = env!("CARGO_BIN_EXE_arks");
        let after = run(arks, "echo 2 > d1/f", "rm d1/f", command);
        assert!(after.starts_with("= 1\n"), "{command}: {after}");
        assert!(after.contains("H d1/f\nS d3/f\n"), "{command}: {after}");
        assert!(after.ends_with(" D d1/f\nbase\n"), "{command}: {after}");
    }
}

/// `reset` keeps the bit for a file outside; `commit -a` deletes nothing there.
#[test]
fn a_reset_of_the_index_keeps_the_mark() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for command in [
        "$P reset -q",
        "$P reset -q -- d3/f",
        "$P reset -q .",
        "$P reset -q other -- d3/f",
        "$P reset -q; $P commit -q -a -m x; (exit $?)",
    ] {
        let of = |program| run(program, "echo 2 > d3/f", "echo e > d1/f", command);
        assert_eq!(of(env!("CARGO_BIN_EXE_arks")), of("git"), "{command}");
    }
}

/// What lies outside where the index has no entry is not tracked: the entry comes, the file or
/// directory stays.
#[test]
fn what_is_not_tracked_outside_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for there in [
        "mkdir d3; echo mine > d3/f",
        "mkdir d3; echo 1 > d3/f",
        "mkdir d3; echo mine > d3/f; echo d3 >> .git/info/exclude",
        "mkdir -p d3/f; echo mine > d3/f/x",
        "true",
    ] {
        let mine = format!("git rm -q --sparse --cached d3/f; {there}");
        for command in [
            "reset -q --hard",
            "reset -q --hard other",
            "reset -q --merge",
            "reset -q --merge other",
            "checkout -q -f",
            "checkout -q -f other",
            "switch -q --discard-changes other",
            "switch -q --discard-changes --no-overwrite-ignore other",
            "stash -q",
            "read-tree --reset -u HEAD",
            "read-tree --reset -u other",
            "read-tree -m -u HEAD",
            "read-tree -m -u other",
        ] {
            let command = format!("$P {command}");
            let of = |program| run(program, "echo 2 > d3/f; echo 3 > d3/new", &mine, &command);
            let (git, arks) = (of("git"), of(env!("CARGO_BIN_EXE_arks")));
            assert!(git.starts_with("= 0\n"), "{mine} | {command}: {git}");
            if git != arks {
                wrong += &format!("== {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A directory in the place of a file of the index. It stays when the file is outside, and it is
/// outside with `!/*/` too: with a directory there, the pattern counts.
#[test]
fn a_directory_in_the_place_of_a_file_outside_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    let patterns = "echo 1 > top; git add top; git commit -qm top; git sparse-checkout set --no-cone '/*' '!/*/' '/d1/'";
    for mine in [
        "mkdir -p d3/f; echo mine > d3/f/x",
        "mkdir -p d3/f; echo mine > d3/f/x; git sparse-checkout reapply 2> /dev/null",
        &format!("{patterns}; rm top; mkdir top; echo mine > top/x"),
        &format!("{patterns}; git rm -q --cached top; rm -f top; mkdir top; echo mine > top/x"),
    ] {
        for command in [
            "reset -q --hard",
            "reset -q --hard other",
            "checkout -q -f",
            "checkout -q -f other",
            "switch -q -f other",
            "switch -q --discard-changes other",
            "stash -q",
            "read-tree --reset -u HEAD",
            "read-tree --reset -u other",
        ] {
            let mine = format!("{mine}; echo edit > d1/f");
            let command = format!("$P {command}");
            let of = |program| run(program, "echo 2 > d3/f; echo 2 > top", &mine, &command);
            let (git, arks) = (of("git"), of(env!("CARGO_BIN_EXE_arks")));
            assert!(git.contains("/x: mine"), "{mine} | {command}: {git}");
            if git != arks {
                wrong += &format!("== {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Two paths are out of the index: outside, a directory stands in the place of one; inside, the
/// file of the other is edited. The stash has the edit.
#[test]
fn a_stash_keeps_an_edit_beside_a_directory_outside() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mine = "git rm -q --sparse --cached d3/f d1/f; echo edit > d1/f; mkdir -p d3/f; echo mine > d3/f/x";
    for stash in ["stash -q", "stash push -q"] {
        let command = format!(
            "$P {stash}; s=$?; (git show stash@{{0}}:d1/f; git diff --name-status HEAD stash@{{0}}) > d1/kept; (exit $s)"
        );
        let of = |program| run(program, "echo 2 > d1/f", mine, &command);
        let (git, arks) = (of("git"), of(env!("CARGO_BIN_EXE_arks")));
        assert!(git.contains("./d1/kept: edit"), "{git}");
        assert!(git.contains("./d3/f/x: mine"), "{git}");
        assert_eq!(git, arks, "{stash}");
    }
}

/// A name that only a remote has as a branch, and a file of `add -N`, which stays.
#[test]
fn a_branch_of_a_remote_and_an_announced_file() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let remote = "git remote add o \"$PWD\"; git fetch -q o; git branch -qD other";
    let announced = "mkdir -p d3; : > d3/n; git add -N --sparse d3/n";
    for (mine, command) in [
        (remote, "$P checkout other"),
        (remote, "$P switch other"),
        (announced, "$P sparse-checkout reapply"),
        (announced, "$P sparse-checkout set d1"),
        (announced, "$P switch other"),
    ] {
        // git 2.43.0 does its work and crashes at the end with such a file.
        let command = format!("({command}); true");
        let of = |program| {
            run(
                program,
                "echo 2 > d1/f; echo 2 > d3/f; echo 1 > d3/m",
                mine,
                &command,
            )
        };
        assert_eq!(of("git"), of(env!("CARGO_BIN_EXE_arks")), "{command}");
    }
}

/// A file that has to come back cannot be read, so none goes and none comes.
#[test]
fn no_file_goes_when_another_cannot_come() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mine = "git sparse-checkout disable; echo lost > d3/lost; git add d3/lost; git commit -qm lost
id=$(git rev-parse :d3/lost); git sparse-checkout set d1; rm -f \".git/objects/$(echo $id | cut -c1-2)/$(echo $id | cut -c3-)\"";
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        let seen = run(program, "echo 2 > d1/f", mine, "$P sparse-checkout set d3");
        assert!(!seen.contains("= 0"), "{program}: {seen}");
        assert!(seen.contains("./d1/f: 1"), "{program}: {seen}");
        assert!(seen.contains("H d1/f"), "{program}: {seen}");
        assert!(!seen.contains("./d3/f"), "{program}: {seen}");
    }
}
