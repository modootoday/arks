//! The files that `sparse-checkout` writes go through `filter.<name>.smudge`, compared with stock
//! git, which is only a test oracle. <https://git-scm.com/docs/gitattributes#_filter>
#![cfg(unix)]

use std::process::Command;

/// The filter turns text into capitals, `out/b.txt` is stored as `hello`.
const SETUP: &str = "set -e; git init -q -b main .; git config maintenance.auto false
git config filter.up.clean 'tr A-Z a-z'; git config filter.up.smudge 'tr a-z A-Z'
mkdir in out; echo '*.txt filter=up' > .gitattributes; echo hello > in/a.txt
echo hello > out/b.txt; git add .; git commit -qm base
git sparse-checkout init --cone; git sparse-checkout set in; test ! -e out/b.txt; set +e";

fn run(program: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args([
            "-c",
            &format!("{SETUP}\n{command}\necho \"= $?\"; cat out/b.txt"),
        ])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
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
fn a_file_that_comes_back_goes_through_the_filter() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    for command in [
        "$P sparse-checkout disable",
        "$P sparse-checkout add out",
        "$P sparse-checkout set in out",
        "printf '/*\\n!/*/\\n/in/\\n/out/\\n' > .git/info/sparse-checkout; $P sparse-checkout reapply",
    ] {
        for program in ["git", env!("CARGO_BIN_EXE_arks")] {
            assert_eq!(
                run(program, command),
                "= 0\nHELLO\n",
                "{program}: {command}"
            );
        }
    }
}
