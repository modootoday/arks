//! The lines of `$GIT_DIR/info/sparse-checkout` and the settings beside them, compared with stock
//! git, which is only a test oracle. <https://git-scm.com/docs/git-sparse-checkout>
#![cfg(unix)]

use std::process::Command;

/// `out/` has a file, a second one and a directory below it; `side` changes `out/f`.
const SETUP: &str = r#"set -e; git init -q -b main r; cd r; mkdir -p in out/d
for f in in/a out/f out/g out/d/h t.txt; do echo one >$f; done; git add in out t.txt; git commit -qm base
git checkout -qb side; echo two >out/f; git commit -qam side; git checkout -q main; mkdir -p .git/info; set +e"#;

const STATE: &str = r#"echo "= $s"; git ls-files -t; git ls-files -s
find . -name .git -prune -o -type f -print | sort | while read f; do echo "$f: $(cat "$f")"; done
git log --format=%s --name-status -1"#;

fn state(program: &str, before: &str, command: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let script = format!("{SETUP}\n{before}\n{command}\ns=$?\n{STATE}");
    let out = Command::new("sh")
        .args(["-c", &script])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("GIT_EDITOR", "true")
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
    // Newer versions of git name `git config set` in their hints.
    String::from_utf8_lossy(&out.stdout).replace("git config set advice.", "git config advice.")
}

fn compare(rows: &[(String, &str)]) {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = String::new();
    for (before, command) in rows {
        let git = state("git", before, command);
        assert!(git.contains("= "), "{before}: {git}");
        let arks = state(env!("CARGO_BIN_EXE_arks"), before, command);
        if git != arks {
            wrong += &format!("== {before} | {command}\n-- git\n{git}-- arks\n{arks}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The nearest name with a line decides, and only a file of cone lines is read as a cone.
#[test]
fn the_lines_are_read_as_git_reads_them() {
    let mut rows = Vec::new();
    for lines in [
        "",
        "# in\\n",
        "/*\\n!/*/\\n/in/\\n",
        "/*\\n!/*/\\n/in/  \\n",
        "/*\\n!/*/\\n /in/\\n",
        "/*\\r\\n!/*/\\r\\n/in/\\r\\n",
        "/*\\n!/*/\\n/IN/\\n",
        "/*\\n!/*/\\n/out/\\n!/out/*/\\n",
        "/*\\n!/*/\\n/out/d/\\n!/out/d/*/\\n",
        "/*\\n!/*/\\n/out/\\n!/out/*/\\n!/out/f\\n",
        "/out/g\\n!out/\\n",
        "!in/\\n",
        "/*\\n!in/\\n",
        "[io]n/\\n",
        "o?t/\\n!out/g\\n",
        "out/**/h\\n",
        "out/d\\n",
    ] {
        for cone in [
            "",
            "git config core.sparseCheckoutCone true",
            "git config core.sparseCheckoutCone false",
        ] {
            let before = format!(
                "git config core.sparseCheckout true; {cone}\nprintf '{lines}' >.git/info/sparse-checkout"
            );
            rows.push((before, "$P checkout -q -f 2>&-"));
        }
    }
    let before = "git config core.sparseCheckout true; git config core.ignoreCase true\nprintf '/IN/\\n' >.git/info/sparse-checkout";
    rows.push((before.into(), "$P checkout -q -f"));
    compare(&rows);
}

/// Without a file of patterns nothing counts as outside.
#[test]
fn no_file_of_patterns() {
    let before = "git sparse-checkout set in; rm .git/info/sparse-checkout".to_string();
    let rows = [
        "$P merge -q side 2>&-",
        "$P checkout -q side 2>&-",
        "echo new >out.txt; $P add out.txt",
        "$P sparse-checkout list 2>&-",
        "$P sparse-checkout add out 2>&-",
    ];
    compare(&rows.map(|command| (before.clone(), command)));
}

/// `add` names what it leaves out, and keeps the rest.
#[test]
fn an_add_outside() {
    let before =
        "git sparse-checkout set in; mkdir -p out; echo new >out/n; echo new >in/n".to_string();
    let rows = [
        "$P add . 2>&1",
        "$P add -A 2>&1",
        "$P add -u 2>&1",
        "$P add out/n in 2>&1",
        "$P add 'out/*' 2>&1",
        "$P add 'out/f*' 2>&1",
        "$P add out/f 2>&1",
        "rm -r out; $P add out 2>&1",
        "$P add ':!in' 2>&1",
        "$P add --sparse . 2>&1",
        "$P -c advice.updateSparsePath=false add out/n 2>&1",
    ];
    compare(&rows.map(|command| (before.clone(), command)));
}

/// The settings of a linked work tree are its own, and what is outside stays in the commit.
#[test]
fn a_linked_work_tree() {
    let before = "git worktree add -q ../w; cd ../w; git sparse-checkout set in".to_string();
    let mine = "echo mine >>in/a; ";
    let rows = [
        "$P merge -q side 2>&-".to_string(),
        "$P cherry-pick side >&- 2>&-".to_string(),
        format!("$P merge -q side 2>&-; {mine}$P commit -qam mine"),
        format!("{mine}$P add -A; $P commit -qm mine"),
        "$P sparse-checkout set out; git config --show-origin --get-regexp 'sparse|worktreeconfig' | sed 's/.*.git/.git/'".to_string(),
        "$P sparse-checkout disable; git -C ../r config --worktree core.sparseCheckout".to_string(),
    ];
    let rows = rows.iter().map(|c| (before.clone(), c.as_str()));
    compare(&rows.collect::<Vec<_>>());
}

/// Turning the sparse checkout off brings the files back and leaves every edit alone.
#[test]
fn disable_keeps_edits() {
    let before = "chmod +x out/g; ln -s f out/link; git add out; git commit -qm more; git sparse-checkout set in; echo mine >in/a; echo staged >t.txt; git add t.txt; mkdir -p out; echo own >out/f".to_string();
    let modes = "ls out; test -x out/g; echo $?; readlink out/link";
    let rows = [
        format!("$P sparse-checkout disable; {modes}"),
        format!("$P sparse-checkout set in out; {modes}"),
        "rm t.txt; mkdir t.txt; echo mine >t.txt/n; $P sparse-checkout disable".to_string(),
        "$P sparse-checkout disable; git config --get-regexp sparse | sort".to_string(),
    ];
    let rows = rows.iter().map(|c| (before.clone(), c.as_str()));
    compare(&rows.collect::<Vec<_>>());
}

/// What cannot be read, has another mode, or has a file in the place of its directory stays.
#[test]
fn what_is_not_known_to_be_the_same_stays() {
    let rows = [
        "echo mine >out/f; chmod 000 out/f; $P sparse-checkout set in 2>&-; s=$?; chmod 644 out/f; (exit $s)",
        "chmod 000 out/f; $P sparse-checkout set in 2>&-; s=$?; chmod 644 out/f; (exit $s)",
        "chmod +x out/f; $P sparse-checkout set in 2>&-",
        "git sparse-checkout set in; echo mine >out; $P sparse-checkout set in out 2>&-",
        "git sparse-checkout set in; echo mine >out; $P sparse-checkout disable 2>&-",
        "git sparse-checkout set in; mkdir -p out/f; echo mine >out/f/n; $P sparse-checkout disable 2>&-",
    ];
    compare(&rows.map(|command| (String::new(), command)));
}

/// The settings of the only work tree go to `config.worktree` too, and what belongs to the main
/// work tree alone goes with them.
#[test]
fn a_single_work_tree() {
    let show = "git config --show-origin --get-regexp 'sparse|worktree|bare' | sed 's#[^ ]*/w\\?r*/##' | sort";
    let rows = [
        format!("$P sparse-checkout set in; {show}"),
        format!("$P sparse-checkout set --no-cone /in/; {show}"),
        format!("$P sparse-checkout init; $P sparse-checkout disable; {show}"),
        format!("git config core.sparseCheckout false; $P sparse-checkout set in; {show}"),
        "git config core.worktree ../../r; $P sparse-checkout set in; git config -f .git/config core.worktree; git config -f .git/config.worktree core.worktree; git status --short 2>&1".to_string(),
        "git clone -q --bare . ../b; git -C ../b worktree add -q ../w; cd ../w; $P sparse-checkout set in; git -C ../b rev-parse --is-bare-repository; git config -f ../b/config core.bare; git config -f ../b/config.worktree core.bare; $P status --short".to_string(),
    ];
    let rows = rows.iter().map(|c| (String::new(), c.as_str()));
    compare(&rows.collect::<Vec<_>>());
}

/// The file of a conflict outside stays until the user is done with it.
#[test]
fn a_conflict_outside() {
    let before = "echo three >out/f; git commit -qam three; git sparse-checkout set in; git merge -q side >&- 2>&-".to_string();
    let rows = [
        "$P add out/f 2>&1",
        "$P add . 2>&1",
        "$P add -u 2>&1",
        "$P commit -qam x >&- 2>&-",
        "$P merge --abort",
        "$P reset -q --hard",
    ];
    compare(&rows.map(|command| (before.clone(), command)));
}
