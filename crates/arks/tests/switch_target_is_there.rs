//! `checkout`, `switch` and a fast-forward to a commit whose content is there already, in the
//! index or in an untracked file. Stock git is only a test oracle.
#![cfg(unix)]

use std::process::Command;

const STATE: &str = r#"echo "= $?"; for f in f e l d/f; do
if [ -L $f ]; then echo "$f -> $(readlink $f)"; elif [ -f $f ]; then echo "$f: $(cat $f) $([ -x $f ] && echo x)"; else ls -d $f 2>/dev/null; fi; done
git status --porcelain; git ls-files -s; git log --format=%s -1; git symbolic-ref HEAD"#;

fn run(program: &str, coming: &str, mine: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let setup = "git init -q -b main .; echo 0 > a; echo old > e; git add .; git commit -qm base\n\
         git checkout -q -b other; eval \"$COMING\"; git add .; git commit -qm other\n\
         p=$(git diff --name-only main other); git checkout -q main\n\
         target() { git restore --source=other \"$@\" -- $p; }; eval \"$MINE\"";
    let out = Command::new("sh")
        .args([
            "-c",
            &format!("{setup}\n$P {command} 2>err; {STATE}\ngrep error: err"),
        ])
        .current_dir(tmp.path())
        .env("P", program)
        .env("COMING", coming)
        .env("MINE", mine)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", tmp.path())
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn as_git(comings: &[&str], mines: &[&str]) {
    let mut wrong = String::new();
    for coming in comings {
        for mine in mines {
            for command in [
                "checkout -q other",
                "switch -q other",
                "merge -q other",
                "pull -q --ff-only . other",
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

/// The same content is no reason to take an untracked file over. An ignored one gives way.
#[test]
fn an_untracked_file_with_the_content_of_the_target() {
    as_git(
        &["echo t > f", "ln -s a l", "mkdir d; echo t > d/f"],
        &["target -W", "target -W; echo $p > .git/info/exclude"],
    );
}

/// The index has the target: an edit after that is carried over.
#[test]
fn an_edit_after_the_target_was_staged() {
    as_git(
        &[
            "echo t > f",
            "echo new > e",
            "chmod +x e",
            "mkdir d; echo t > d/f",
        ],
        &[
            "target -SW",
            "target -SW; echo more >> $p",
            "target -SW; chmod +x $p",
            "target -SW; rm $p; ln -s a $p",
            "target -SW; rm $p; mkdir $p; echo i > $p/i",
            "echo x > $p; git add $p; echo y > $p",
        ],
    );
}
