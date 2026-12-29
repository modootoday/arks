//! `switch`, `checkout`, a fast-forward `merge` and `rebase` between commits that differ in a
//! submodule: the index entry moves and the files of the submodule stay, as
//! <https://git-scm.com/docs/gitsubmodules> says. Stock git is only a test oracle.
#![cfg(unix)]

use std::process::Command;

const ONE: &str = "git init -q -b s d/p; (cd d/p; echo s > s; git add s; git commit -qm s)";
const NONE: &str = "true";

/// `$FROM` and `$TO` make the submodule of `main` and of `other`, `$MINE` is what the user did.
const SETUP: &str = r#"set -e; git init -q -b main .; mkdir d; echo 1 > a; eval "$FROM"; git add . 2>/dev/null
git commit -qm base; git checkout -q -b other; rm -rf d; mkdir d; echo 2 > a; eval "$TO"; git add . 2>/dev/null
git commit -qm other; rm -rf d; git checkout -q -f main; rm -rf d; mkdir d; eval "$FROM"; eval "$MINE""#;

const STATE: &str = r#"echo "= $?"; grep '^error: ' words; rm words; find d | grep -v '\.git/'  | sort | while read f; do
if [ -f "$f" ]; then echo "$f: $(cat "$f")"; else echo "$f/"; fi; done
git status --porcelain; git ls-files -s; git log --format=%s -1; git -C d/p log --format=%s -1 2>/dev/null"#;

fn run(program: &str, vars: [&str; 3], command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args([
            "-c",
            &format!("{SETUP}\nset +e; {command} 2>words >/dev/null\n{STATE}"),
        ])
        .current_dir(tmp.path())
        .env("P", program)
        .env("FROM", vars[0])
        .env("TO", vars[1])
        .env("MINE", vars[2])
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn the_entry_moves_and_the_files_stay() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let two = ONE.replace("echo s", "echo two");
    let commit = "(cd d/p && echo z > z && git add z && git commit -qm z)";
    let cases = [
        (
            ONE,
            two.as_str(),
            vec![
                "true",
                "echo e >> d/p/s",
                "echo u > d/p/u",
                "rm -rf d/p",
                "rm -rf d/p; mkdir d/p",
                commit,
            ],
        ),
        (
            ONE,
            NONE,
            vec!["true", "echo e >> d/p/s", "rm -rf d/p; mkdir d/p", commit],
        ),
        (
            NONE,
            ONE,
            vec!["true", ONE, two.as_str(), "mkdir d/p; echo mine > d/p/mine"],
        ),
    ];
    let staged = format!("{commit}; git add d/p");
    let mut wrong = String::new();
    for (from, to, mut mine) in cases {
        if from == ONE {
            mine.push(&staged);
        }
        for mine in mine {
            for command in [
                "$P switch other",
                "$P checkout other",
                "$P merge -q other",
                "$P rebase -q other",
            ] {
                // Not yet as git: a rebase asks about submodules before it starts.
                let asks = mine == staged || mine == "rm -rf d/p";
                if asks && command.contains("rebase") {
                    continue;
                }
                let git = run("git", [from, to, mine], command);
                let arks = run(env!("CARGO_BIN_EXE_arks"), [from, to, mine], command);
                assert!(git.contains("= "), "{from} {to} {mine}: {git}");
                if git != arks {
                    wrong += &format!(
                        "== {from} | {to} | {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

const FILE: &str = "rm -rf d/p; echo mine > d/p";
const DIR: &str = "rm -rf d/p; mkdir d/p; echo mine > d/p/f";

/// What the user has in the place of a submodule or in it, when the target moves the submodule,
/// has the same one, or has none. A file that is not staged goes when the submodule moves, as in
/// git, and stays with the two other targets. All the rest is kept or refused.
#[test]
fn a_file_in_the_place_goes_only_when_the_submodule_moves() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let two = ONE.replace("echo s", "echo two");
    let staged_file = format!("{FILE}; git add d/p");
    let staged_dir = format!("{DIR}; git rm -q --cached d/p; git add d/p/f");
    let mine = [
        FILE,
        DIR,
        "echo mine >> d/p/s",
        "echo mine > d/p/n",
        staged_file.as_str(),
        staged_dir.as_str(),
    ];
    let mut wrong = String::new();
    for (target, to) in [("moves", two.as_str()), ("same", ONE), ("none", NONE)] {
        for mine in mine {
            for command in [
                "$P switch other",
                "$P checkout other",
                "$P merge -q other",
                "$P merge -q --autostash other",
                "$P rebase -q --autostash other",
            ] {
                // Not yet as git: an autostash of a staged change of a submodule.
                if mine.contains("git add") && command.contains("autostash") {
                    continue;
                }
                let git = run("git", [ONE, to, mine], command);
                let arks = run(env!("CARGO_BIN_EXE_arks"), [ONE, to, mine], command);
                assert!(git.contains("= "), "{target} {mine}: {git}");
                let gone = !git.contains("mine\n");
                assert_eq!(
                    gone,
                    (target, mine) == ("moves", FILE),
                    "{target} | {mine} | {command}: {git}"
                );
                if git != arks {
                    wrong += &format!(
                        "== {target} | {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user has staged the commit of the target already: nothing moves, and the file stays.
#[test]
fn a_file_in_the_place_stays_when_the_index_has_the_target() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let two = ONE.replace("echo s", "echo two");
    let mine = format!("rm -rf d/p; {two}; git add d/p; {FILE}");
    for command in ["$P switch other", "$P checkout other", "$P merge -q other"] {
        let git = run("git", [ONE, &two, &mine], command);
        let arks = run(env!("CARGO_BIN_EXE_arks"), [ONE, &two, &mine], command);
        assert!(git.contains("d/p: mine\n"), "{command}: {git}");
        assert_eq!(git, arks, "{command}");
    }
}

#[test]
fn a_rebase_replaces_the_file_in_the_place() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let two = ONE.replace("echo s", "echo two");
    let command = "$P rebase -q other";
    let git = run("git", [ONE, &two, FILE], command);
    let arks = run(env!("CARGO_BIN_EXE_arks"), [ONE, &two, FILE], command);
    assert!(git.contains("= 0"), "{git}");
    assert_eq!(git, arks);
}

/// Not yet as git: without an autostash `pull --rebase` is refused before it starts, and the file
/// stays.
#[test]
fn a_refused_pull_keeps_the_file_in_the_place() {
    let two = ONE.replace("echo s", "echo two");
    let command = "$P pull -q --rebase . other";
    let arks = run(env!("CARGO_BIN_EXE_arks"), [ONE, &two, FILE], command);
    assert!(!arks.contains("= 0"), "{arks}");
    assert!(arks.contains("d/p: mine\n"), "{arks}");
    assert!(arks.contains("\nbase\n"), "{arks}");
}

/// Our side has a commit of its own, and only the other side changed the submodule.
const OWN: &str = "echo o > o; git add o; git commit -qm own -- o; ";

/// `revert` of a commit that went from the tree of `other` to that of `main`.
const REVERT: &str = "x=$(git commit-tree -p other -m x main^{tree}); $P revert --no-edit $x";

#[test]
fn a_merge_or_pick_changes_a_submodule() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let two = ONE.replace("echo s", "echo two");
    let ahead = |command: &str| format!("{OWN}{command}");
    let commands = [
        ahead("$P merge -q --no-edit other"),
        ahead("$P merge -q --no-commit other"),
        ahead("$P merge -q --no-edit --autostash other"),
        ahead("$P cherry-pick other"),
        ahead("$P cherry-pick -n other"),
        ahead(REVERT),
        "$P cherry-pick --ff other".into(),
        "$P reset -q --keep other".into(),
    ];
    let mine = [
        "true",
        FILE,
        DIR,
        "rm -rf d/p",
        "rm -rf d/p; mkdir d/p",
        "echo mine >> d/p/s",
        "echo mine > d/p/n",
        "(cd d/p && echo z > z && git add z && git commit -qm z)",
    ];
    let mut wrong = String::new();
    for (from, to) in [(ONE, two.as_str()), (ONE, ONE), (ONE, NONE), (NONE, ONE)] {
        for mine in mine {
            if from == NONE && mine != "true" {
                continue;
            }
            for command in &commands {
                // Not yet as git: an autostash of a submodule whose directory is gone.
                if mine == "rm -rf d/p" && command.contains("autostash") {
                    continue;
                }
                let git = run("git", [from, to, mine], command);
                let arks = run(env!("CARGO_BIN_EXE_arks"), [from, to, mine], command);
                assert!(git.contains("= 0"), "{to} | {mine} | {command}: {git}");
                if git != arks {
                    wrong += &format!(
                        "== {from} | {to} | {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A staged change of the submodule is still in the way, and nothing is written over.
#[test]
fn a_staged_change_of_the_submodule_is_in_the_way() {
    let two = ONE.replace("echo s", "echo two");
    let staged = format!("{FILE}; git add d/p");
    for command in [
        "merge -q other",
        "cherry-pick other",
        "cherry-pick -n other",
        "reset -q --keep other",
    ] {
        let command = format!("{OWN}$P {command}");
        let arks = run(env!("CARGO_BIN_EXE_arks"), [ONE, &two, &staged], &command);
        assert!(!arks.contains("= 0"), "{command}: {arks}");
        assert!(arks.contains("d/p: mine\n"), "{command}: {arks}");
    }
}

/// Both sides took `n` away, and the user has a new one: it stays.
#[test]
fn a_new_file_where_both_sides_removed_one_stays() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let had = "echo n > d/n";
    let mine = "git rm -q d/n; git commit -qm own; mkdir -p d; echo mine > d/n";
    for command in [
        "$P merge -q --no-edit other",
        "$P rebase -q other",
        "$P cherry-pick other",
    ] {
        let git = run("git", [had, NONE, mine], command);
        let arks = run(env!("CARGO_BIN_EXE_arks"), [had, NONE, mine], command);
        assert!(
            git.contains("= 0") && git.contains("d/n: mine\n"),
            "{command}: {git}"
        );
        assert_eq!(git, arks, "{command}");
    }
}

/// The commit of the submodule may be in the repository or not: it is never read as a file.
#[test]
fn a_file_becomes_a_submodule() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let absent = "1234567890123456789012345678901234567890";
    for from in ["echo f > d/p", "ln -s ../a d/p"] {
        for id in [absent, "$(git rev-parse HEAD)"] {
            let to =
                format!("mkdir d/p; git update-index --add --replace --cacheinfo 160000,{id},d/p");
            let fresh = "git update-index -q --refresh";
            for sparse in ["true", "git sparse-checkout set in"] {
                let mine = format!("{fresh}; {sparse}");
                for command in [
                    "$P switch other",
                    "$P checkout other",
                    "$P merge --ff-only other",
                    "$P reset --keep other",
                    "$P reset --hard other",
                ] {
                    let vars = [from, to.as_str(), mine.as_str()];
                    let git = run("git", vars, command);
                    let arks = run(env!("CARGO_BIN_EXE_arks"), vars, command);
                    assert_eq!(arks, git, "{from}, {id}, {sparse}: {command}");
                    assert!(arks.starts_with("= 0\n"), "{arks}");
                    assert!(arks.contains("160000 "), "{arks}");
                }
            }
            // An edit of the file is in the way.
            let vars = [from, to.as_str(), "rm d/p; echo mine > d/p"];
            let git = run("git", vars, "$P switch other");
            let arks = run(env!("CARGO_BIN_EXE_arks"), vars, "$P switch other");
            assert_eq!(arks, git, "{from}, {id}: edited");
            assert!(arks.contains("d/p: mine"), "{arks}");
        }
    }
}
