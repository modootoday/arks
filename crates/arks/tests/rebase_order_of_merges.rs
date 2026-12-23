//! The order in which `rebase` replays a range that has merges in it: lines of
//! history one after the other, as `git rev-list --topo-order --reverse` lists
//! them, whatever the dates are (git-rebase(1), git-rev-list(1)).

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

/// Run arks at second `at`; commits get this date.
fn arks(root: &Path, at: u32, args: &[&str]) -> String {
    let date = format!("{} +0000", 1_700_000_000 + at);
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command.args(args).current_dir(root);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "Order Tester");
        command.env(format!("GIT_{role}_EMAIL"), "order@example.com");
        command.env(format!("GIT_{role}_DATE"), &date);
    }
    let out = command
        .env("GIT_EDITOR", "true")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A commit named `name` that adds the file `name`.
fn commit(root: &Path, at: u32, name: &str) {
    fs::write(root.join(name), "x\n").unwrap();
    arks(root, at, &["add", name]);
    arks(root, at, &["commit", "-q", "-m", name]);
}

/// `topic` merges `side`; both have two commits on `base`, made in turns.
/// `upstream` has one commit on `base`.
fn two_lines() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir(&root).unwrap();
    arks(&root, 0, &["init", "-q", "-b", "topic"]);
    commit(&root, 0, "base");
    arks(&root, 0, &["branch", "side"]);
    arks(&root, 0, &["branch", "upstream"]);
    commit(&root, 1, "ours-1");
    arks(&root, 2, &["switch", "-q", "side"]);
    commit(&root, 2, "side-1");
    arks(&root, 3, &["switch", "-q", "topic"]);
    commit(&root, 3, "ours-2");
    arks(&root, 4, &["switch", "-q", "side"]);
    commit(&root, 4, "side-2");
    arks(&root, 5, &["switch", "-q", "upstream"]);
    commit(&root, 5, "new");
    arks(&root, 6, &["switch", "-q", "topic"]);
    arks(&root, 6, &["merge", "-q", "--no-edit", "side"]);
    (dir, root)
}

fn subjects(root: &Path) -> Vec<String> {
    let log = arks(
        root,
        9,
        &["log", "--topo-order", "--reverse", "--format=%s"],
    );
    log.lines().map(str::to_owned).collect()
}

#[test]
fn lines_of_history_are_not_mixed() {
    let (_dir, root) = two_lines();
    arks(&root, 9, &["rebase", "-q", "upstream"]);
    assert_eq!(
        subjects(&root),
        ["base", "new", "ours-1", "ours-2", "side-1", "side-2"]
    );
}

#[test]
fn the_same_with_onto() {
    let (_dir, root) = two_lines();
    arks(&root, 9, &["rebase", "-q", "--onto", "upstream", "side~2"]);
    assert_eq!(
        subjects(&root),
        ["base", "new", "ours-1", "ours-2", "side-1", "side-2"]
    );
}

/// Shell functions: `c <name> <file>` commits a line in `<file>`, `m <branch>` merges it. Each
/// commit is `$STEP` seconds after the last one.
const MAKE: &str = r#"set -e; n=0; git init -q -b main .; git config user.name n; git config user.email n@e
at() { n=$((n + STEP)); GIT_AUTHOR_DATE="$((1700000000 + n)) +0000"; GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE; export GIT_AUTHOR_DATE GIT_COMMITTER_DATE; }
c() { at; echo "$1" > "$2"; git add "$2"; git commit -q -m "$1"; }
m() { at; git merge -q --no-ff --allow-unrelated-histories -m "merge $1" "$1"; }
co() { git checkout -q "$@"; }
echo 'cat "$1" > ../list' > ../keep
c one a; git branch up
"#;

/// Histories on `main`. `up` gets one commit of its own at the end.
const HISTORIES: &[&str] = &[
    // No merge, and edits of one file.
    "c two a; c three a; c four a",
    // One merge: edits of one file on `main`, then edits of separate files.
    "c two a; co -b topic; c t1 t; co main; c three a; m topic; c four a",
    "c two b; co -b topic; c t1 t; co main; c three d; m topic; c four e",
    "c two a; co -b topic; c t1 t; c t2 t; co main; c three a; c four a; m topic; c five a",
    // The merged line is the older one, and the merge is the last commit.
    "co -b topic; c t1 t; co main; c two a; co topic; c t2 t; co main; c three a; m topic",
    // A merge of a merge.
    "c two a; co -b in; c i1 i; co -b deep; c d1 d; co in; c i2 i; m deep; co main; c three a; m in; c four a",
    // Two merges, one after the other.
    "co -b x; c x1 x; co main; c two a; m x; co -b y; c y1 y; co main; c three a; m y; c four a",
    // A second root.
    "c two a; co --orphan other; git rm -rqf .; c r1 r; c r2 r; co main; c three a; m other; c four a",
];

const COMMANDS: &[&str] = &[
    "$P rebase -q up",
    "$P rebase -q --onto up up~1",
    "$P rebase -q --onto up~1 up~1 --no-ff",
    "$P rebase -q --apply up",
    "$P rebase -q --root --onto up",
    "GIT_SEQUENCE_EDITOR='sh ../keep' $P rebase -q -i up; grep ^pick ../list | sed 's/ # / /'",
];

/// What `command` ends with and leaves on such a history.
fn after(program: &str, history: &str, step: u32, command: &str) -> String {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir(&root).unwrap();
    let sh = |script: &str| {
        let out = Command::new("sh")
            .args(["-c", script])
            .current_dir(&root)
            .env("P", program)
            .env("STEP", step.to_string())
            .env("HOME", dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_EDITOR", "true")
            .env("ARKS_PERSONALITY", "git")
            .env("LC_ALL", "C")
            .output()
            .expect("run sh");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };
    let made = sh(&format!("{MAKE}{history}; co up; c new new; co main"));
    assert!(made.0, "{history}: not made");
    let text = sh(&format!(
        "{command} 2> /dev/null; echo \"exit $?\"; git log --topo-order --format=%s; git status --porcelain"
    ));
    text.1
}

/// Commits in one second, and a minute apart.
#[test]
#[cfg_attr(windows, ignore = "the rows are shell scripts")]
fn matches_stock_git() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("stock git not installed; skipped");
        return;
    }
    let mut wrong = Vec::new();
    for history in HISTORIES {
        for step in [0, 60] {
            for command in COMMANDS {
                let git = after("git", history, step, command);
                let arks = after(env!("CARGO_BIN_EXE_arks"), history, step, command);
                let list = command.contains(" -i ");
                assert_eq!(git.contains("pick "), list, "{command}: {git}");
                if arks != git {
                    wrong.push(format!(
                        "{history} | {step} | {command}\n== git\n{git}== arks\n{arks}"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} rows\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
