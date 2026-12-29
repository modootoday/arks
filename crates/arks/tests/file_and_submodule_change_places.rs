//! A file takes the place of a submodule, or a submodule that of a file, by a switch, a merge, a
//! pick or a reset. Primary: <https://git-scm.com/docs/gitsubmodules> and
//! <https://git-scm.com/docs/git-sparse-checkout>. Stock git is only a test oracle.
#![cfg(unix)]

use std::process::Command;

/// `main` has a commit of its own; `sub` changes `out/s` and adds `in/t`.
const SETUP: &str = r#"set -e; git init -q -b main .; mkdir in out; echo one > in/a; echo '*.ign' > .gitignore
echo f1 > out/s; git add .; git commit -qm base; link="160000,$(git rev-parse HEAD),out/s"
take() { git rm -q --cached out/s 2>/dev/null || :; rm -rf out/s; mkdir -p out; eval "$1"; echo "$2" > in/t; git add in/t; }
submodule() { take 'mkdir -p out/s; git update-index --add --cacheinfo "$link"' "$1"; }
file() { take 'echo f2 > out/s; git add out/s' "$1"; }
nothing() { take : "$1"; }
eval "$FROM first"; git commit -qm from; git switch -q -c sub; eval "$TO second"; git commit -qm sub
git switch -q -f main; rm -rf out/s; if [ "$FROM" = submodule ]; then mkdir -p out/s; fi
if [ "$FROM" = file ]; then echo f2 > out/s; fi
echo m > in/m; git add in/m; git commit -qm own; eval "$MINE"; set +e"#;

const STATE: &str = r#"echo "= $?"; cd "$TOP"; find . -path ./.git -prune -o -print | sort | grep -v '/\.git/' | while read -r f
do if [ -f "$f" ]; then echo "$f: $(cat "$f")"; else echo "$f"; fi; done
git ls-files -s; git ls-files -t; git status --porcelain; git log --format=%s -1"#;

fn run(program: &str, [from, to, mine]: [&str; 3], command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let script = format!("TOP=$PWD; {SETUP}\n{command} >/dev/null 2>&1\n{STATE}");
    let out = Command::new("sh")
        .args(["-c", &script])
        .current_dir(tmp.path())
        .env("P", program)
        .env("FROM", from)
        .env("TO", to)
        .env("MINE", mine)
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

/// Run every command in every state with git and with arks: both end the same, and with `wanted`.
fn compare(from: &str, to: &str, states: &[(&str, &str)], commands: &[&str]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for (mine, wanted) in states {
        for command in commands {
            let mut git = run("git", [from, to, mine], command);
            // A refused `stash pop` ends with 1 in older versions of git (2.43.0) and with 128 in
            // newer ones (2.56.1).
            if command.contains("stash pop") && git.starts_with("= 1\n") {
                git = git.replacen("= 1\n", "= 128\n", 1);
            }
            let arks = run(env!("CARGO_BIN_EXE_arks"), [from, to, mine], command);
            assert!(git.contains(wanted), "{mine} | {command}: {git}");
            if git != arks {
                wrong += &format!("== {mine} | {command}\n-- git\n{git}-- arks\n{arks}\n");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

const DIRECTORY: &str = "echo u > out/s/u";
const REPOSITORY: &str = "git init -q -b x out/s; git -C out/s commit -q --allow-empty -m x";
const OUTSIDE: &str = "git sparse-checkout set in; rm -rf out; mkdir -p out";

/// Whatever is in the place of the submodule goes.
#[test]
fn a_file_takes_the_place_of_a_submodule() {
    let written = "./out/s: f2\n";
    let states = [
        (":", written),
        (DIRECTORY, written),
        (REPOSITORY, written),
        ("rm -rf out/s; echo mine > out/s", written),
        ("rm -rf out/s; ln -s ../in/a out/s", written),
        ("rm -rf out/s", written),
        ("rm -rf out", written),
    ];
    let commands = [
        "$P switch sub",
        "$P checkout --detach sub",
        "$P reset --keep sub",
        "$P reset --merge sub",
        "$P merge --no-edit sub",
        "$P cherry-pick sub",
        "$P rebase sub",
    ];
    compare("submodule", "file", &states, &commands);
}

#[test]
fn the_command_may_start_in_the_submodule() {
    let states = [(DIRECTORY, "./out/s: f2\n")];
    let commands = ["cd out/s; $P switch sub", "cd out/s; $P cherry-pick sub"];
    compare("submodule", "file", &states, &commands);
}

/// A file above the submodule, or another commit of it in the index, is still in the way.
#[test]
fn a_change_of_the_user_is_in_the_way_of_the_file() {
    let states = [
        ("rm -rf out; echo mine > out", "./out: mine\n"),
        (
            "git update-index --cacheinfo 160000,$(git rev-parse HEAD),out/s",
            "./out/s\n",
        ),
    ];
    let commands = ["$P switch sub", "$P cherry-pick sub"];
    compare("submodule", "file", &states, &commands);
}

/// Outside of the sparse patterns no file is written. A directory there stays, and the entry is
/// then no skipped one.
#[test]
fn a_file_for_a_submodule_outside_is_not_written() {
    let dir = format!("{OUTSIDE}/s; echo u > out/s/u");
    let none = format!("{OUTSIDE}; rm -rf out");
    let states = [
        (dir.as_str(), "./out/s/u: u\n"),
        (none.as_str(), "\nS out/s\n"),
    ];
    let commands = [
        "$P switch sub",
        "$P reset --merge sub",
        "$P merge --no-edit sub",
        "$P cherry-pick sub",
    ];
    compare("submodule", "file", &states, &commands);
}

/// `reset --hard` makes the directory of an unmerged submodule outside, and marks no entry.
#[test]
fn a_hard_reset_makes_the_directory_of_an_unmerged_submodule() {
    let unmerged = format!(
        "id=$(git rev-parse HEAD); git update-index --force-remove out/s
for n in 1 2 3; do echo \"160000 $id $n\tout/s\"; done | git update-index --index-info; {OUTSIDE}"
    );
    let states = [(unmerged.as_str(), "\nH out/s\n")];
    compare("submodule", "file", &states, &["$P reset --hard"]);
}

/// A file as it is in the index makes way, also with a new time, and a changed one does not.
#[test]
fn a_submodule_takes_the_place_of_a_file() {
    let states = [
        (":", "= 0\n"),
        ("touch -t 200101010000 out/s", "= 0\n"),
        ("echo mine > out/s", "./out/s: mine\n"),
    ];
    let commands = ["$P merge --no-edit sub", "$P cherry-pick sub"];
    compare("file", "submodule", &states, &commands);
    let applied = "git switch -q --detach sub; git reset -q --soft HEAD^; git stash -q
git switch -q -f main; $P stash pop";
    compare("file", "submodule", &[(":", "= 0\n")], &[applied]);
}

/// An untracked file in the place of a new submodule is not written over, and nothing else is
/// written then. An ignored one makes way.
#[test]
fn an_untracked_file_is_in_the_way_of_a_new_submodule() {
    let states = [
        ("mkdir -p out; echo mine > out/s", "./out/s: mine\n"),
        ("mkdir -p out; ln -s ../in/a out/s", "./out/s: one\n"),
        ("echo mine > out", "./out: mine\n"),
        (
            "mkdir -p out; echo mine > out/s; echo s > .git/info/exclude",
            "= 0\n",
        ),
        ("mkdir -p out/s; echo u > out/s/u", "./out/s/u: u\n"),
    ];
    let commands = ["$P merge --no-edit sub", "$P cherry-pick sub"];
    compare("nothing", "submodule", &states, &commands);
    let stash = "git switch -q --detach sub; git reset -q --soft HEAD^; git stash -q
git switch -q -f main; rm -rf out";
    let states = states.map(|(mine, wanted)| (format!("{stash}; {mine}"), wanted));
    let states: Vec<(&str, &str)> = states.iter().map(|(m, w)| (m.as_str(), *w)).collect();
    let commands = ["$P stash pop", "$P stash pop --index"];
    compare("nothing", "submodule", &states, &commands);
}
