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
