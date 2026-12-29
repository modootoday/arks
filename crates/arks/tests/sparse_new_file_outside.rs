//! A new file outside of the sparse patterns is not written, and what stands in its place stays:
//! compared with stock git, which is only a test oracle.
//! <https://git-scm.com/docs/git-sparse-checkout>
#![cfg(unix)]

use std::process::Command;

/// `topic` adds `out/new` and changes `other`, `main` is one commit further.
const SETUP: &str = "set -e; git init -q -b main .
mkdir in out; echo '*.ign' > .gitignore; echo one > in/a; echo one > out/f; echo one > other
git add .; git commit -qm base; git switch -q -c topic; echo two > other; echo new > out/new
git add .; git commit -qm topic; git switch -q main; echo two > in/a; git commit -qam main";

/// The commit, the index, and every file with its text. A file outside that stands there has no
/// mark in one index and one in the other, so the marks are not compared.
const STATE: &str = "echo \"= $?\"; git log --format=%s -1; git ls-files -s
git write-tree; git diff --cached --raw --abbrev=40
find in out other -type f | LC_ALL=C sort | while read -r f; do echo \"$f: $(cat \"$f\")\"; done";

const COMMANDS: [&str; 7] = [
    "switch -q topic",
    "checkout -q topic",
    "switch -q --no-overwrite-ignore topic",
    "merge -q --no-edit topic",
    "cherry-pick topic",
    "rebase -q topic",
    "reset -q --keep topic",
];

fn run(program: &str, script: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("{SETUP}\n{script}\n{STATE}")])
        .current_dir(tmp.path())
        .env("P", program)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", tmp.path())
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "n")
        .env("GIT_AUTHOR_EMAIL", "n@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "n")
        .env("GIT_COMMITTER_EMAIL", "n@example.invalid")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Both programs end the same way. Gives what they leave.
fn same(script: &str) -> String {
    let [git, arks] = ["git", env!("CARGO_BIN_EXE_arks")].map(|program| run(program, script));
    assert_eq!(arks, git, "{script}");
    git
}

#[test]
fn what_stands_in_the_place_of_a_new_file_outside_stays() {
    for command in COMMANDS {
        for (there, file) in [
            (
                "mkdir -p out/new/s; echo hidden > out/new/s/x.ign",
                "out/new/s/x.ign: hidden",
            ),
            ("mkdir -p out/new; echo mine > out/new/x", "out/new/x: mine"),
            ("mkdir -p out; echo mine > out/new", "out/new: mine"),
        ] {
            let script = format!("git sparse-checkout set in; {there}; set +e; $P {command}");
            let left = same(&script);
            assert!(left.contains("= 0\n"), "{script}: {left}");
            assert!(left.contains(file), "{script}: {left}");
        }
        // The same for a file where the directory above it has to be.
        for rule in ["", "echo out >> .git/info/exclude"] {
            let there = format!("git sparse-checkout set in; rm -rf out; echo mine > out\n{rule}");
            // git looks at the entries below the file here, and what arks refuses it leaves alone.
            if command.contains("--keep") {
                continue;
            }
            let left = same(&format!("{there}\nset +e; $P {command}; cat out"));
            assert!(left.contains("mine\n= 0\n"), "{command}: {left}");
        }
    }
}

/// What is staged below the new file stays in the index, except with `reset --keep`. The files
/// stay with every command.
#[test]
fn what_is_staged_below_a_new_file_outside_stays() {
    let below = "git sparse-checkout set --no-cone /in/ /other; mkdir -p out/new
echo mine > out/new/x; git add --sparse out/new/x; echo later > out/new/x; set +e";
    let commands = [
        "switch -q topic",
        "checkout -q topic",
        "switch -q --detach main~1 && $P merge -q --ff-only topic",
    ];
    for command in commands {
        let left = same(&format!("{below}; $P {command}"));
        assert!(left.contains(" 0\tout/new/x\n"), "{command}: {left}");
        assert!(left.contains("out/new/x: later"), "{command}: {left}");
    }
    let left = same(&format!("{below}; $P reset -q --keep topic"));
    assert!(left.contains(" 0\tout/new\n"), "{left}");
    assert!(left.contains("out/new/x: later"), "{left}");
    let above = "git sparse-checkout set --no-cone /in/ /other; echo mine > out
git add --sparse out; set +e";
    let left = same(&format!("{above}; $P switch -q topic; cat out"));
    assert!(left.contains("out: mine"), "{left}");
}

/// A directory outside becomes a file, and the other way round: the index follows, whatever is
/// in the work tree. An entry that the command removes is not one that somebody staged.
#[test]
fn a_directory_outside_becomes_a_file() {
    let versions = "git switch -q -c dir main; git rm -q out/f; mkdir -p out/f; echo x > out/f/x
echo y > out/f/y; git add .; git commit -qm dir; git switch -q -c file; git rm -qr out/f
mkdir -p out; echo again > out/f; git add .; git commit -qm file; git switch -q dir";
    for there in [":", "mkdir -p out/f; echo hidden > out/f/z.ign"] {
        for command in [
            "switch -q file",
            "checkout -q file",
            "reset -q --keep file",
            "merge -q --no-edit file",
            "cherry-pick file",
        ] {
            let script =
                format!("{versions}; git sparse-checkout set in; {there}; set +e; $P {command}");
            let left = same(&script);
            assert!(left.contains(" 0\tout/f\n"), "{command}: {left}");
            assert!(!left.contains(" 0\tout/f/x\n"), "{command}: {left}");
        }
    }
    let left = same(&format!(
        "{versions}; git switch -q file; git sparse-checkout set in; set +e; $P switch -q dir"
    ));
    assert!(left.contains(" 0\tout/f/x\n"), "{left}");
}

/// The same with a submodule in the directory, or as the directory.
#[test]
fn a_submodule_outside_makes_room_for_a_file() {
    for (place, rest) in [
        ("out/f/s", "echo x > out/f/x"),
        ("out/f/s", ":"),
        ("out/f", ":"),
    ] {
        let versions = format!(
            "git switch -q -c sub main; git rm -q out/f; mkdir -p out/f; {rest}; git add .
git update-index --add --cacheinfo 160000,$(git rev-parse main),{place}; git commit -qm sub
git switch -q -c file main; echo again > out/f; git commit -qam file
git switch -q -c above main; git rm -qr out; echo above > out; git add out; git commit -qm above
git switch -q sub; git sparse-checkout set in"
        );
        for (target, entry) in [("file", "out/f"), ("above", "out")] {
            for command in ["switch -q", "checkout -q", "reset -q --keep"] {
                let left = same(&format!("{versions}; set +e; $P {command} {target}"));
                assert!(left.contains("= 0\n"), "{command} {target}: {left}");
                let entry = format!(" 0\t{entry}\n");
                assert!(left.contains(&entry), "{command} {target}: {left}");
            }
        }
    }
}

/// A new submodule outside gets its entry, and what stands in its place stays.
#[test]
fn what_stands_in_the_place_of_a_submodule_outside_stays() {
    let versions = "git switch -q -c sub main
git update-index --add --cacheinfo 160000,$(git rev-parse main),out/sub; git commit -qm sub
git switch -q main; git sparse-checkout set in";
    for command in [
        "switch -q",
        "checkout -q",
        "merge -q --no-edit",
        "cherry-pick",
        "reset -q --keep",
        "reset -q --merge",
        "reset -q --hard",
    ] {
        for there in [":", "mkdir -p out; echo mine > out/sub"] {
            let script = format!("{versions}; {there}; set +e; $P {command} sub; ls -d out/sub");
            let left = same(&script);
            assert!(left.contains(" 0\tout/sub\n"), "{script}: {left}");
            let stays = left.contains("out/sub: mine");
            assert_eq!(stays, there != ":", "{script}: {left}");
        }
    }
}

/// The entry of a file outside gets its mark when a merge is refused over what is staged.
#[test]
fn a_refused_merge_marks_what_is_staged_outside() {
    for command in [
        "merge -q --no-edit topic",
        "merge -q --squash topic",
        "merge -q --no-edit -s recursive topic",
        "merge -q --no-edit -s subtree topic",
        "merge -q --no-edit -s ours topic",
        "merge -q --no-edit -s resolve topic",
        "cherry-pick topic",
    ] {
        let left = same(&format!(
            "git sparse-checkout set in; git update-index --add --cacheinfo \
100644,$(git rev-parse :in/a),out/s; set +e; $P {command}; git ls-files -v"
        ));
        let marked = left.contains("S out/s\n");
        let marks = command.starts_with("merge") && !command.contains("resolve");
        assert_eq!(marked, marks, "{command}: {left}");
    }
}

/// `stash pop` writes a new file outside.
#[test]
fn a_stash_brings_a_new_file_outside_back() {
    for (command, writes) in [
        ("stash pop -q", true),
        ("stash apply -q", true),
        ("stash pop -q --index", false),
    ] {
        let left = same(&format!(
            "echo new > out/new; git add out/new; git stash -q; git sparse-checkout set in; set +e
$P {command}"
        ));
        assert_eq!(left.contains("out/new: new"), writes, "{left}");
    }
}

/// git moves a file aside for a new one of the stash. Here the command is refused, and nothing is
/// changed; with `--index` the new file is not written.
#[test]
fn a_stash_keeps_what_stands_in_the_place_of_its_file() {
    for (there, file) in [
        (
            "mkdir -p out/new; echo hidden > out/new/x.ign",
            "out/new/x.ign: hidden",
        ),
        ("mkdir -p out/new; echo mine > out/new/x", "out/new/x: mine"),
        (
            "mkdir -p out; echo '*' > .git/info/exclude; echo mine > out/new",
            "out/new: mine",
        ),
    ] {
        for command in ["pop", "apply", "pop --index", "apply --index"] {
            let script = format!(
                "echo new > out/new; git add out/new; git stash -q; git sparse-checkout set in
{there}; set +e; $P stash {command} -q"
            );
            let left = run(env!("CARGO_BIN_EXE_arks"), &script);
            assert!(left.contains(file), "{script}: {left}");
            let applied = command.contains("--index");
            assert_eq!(left.starts_with("= 0\n"), applied, "{script}: {left}");
            assert_eq!(left.contains("\tout/new\n"), applied, "{script}: {left}");
            if applied {
                assert_eq!(left, run("git", &script), "{script}");
            }
        }
    }
}

/// The stash has a file for a submodule outside of the patterns.
#[test]
fn a_stash_keeps_what_is_in_the_directory_of_a_submodule() {
    for command in ["pop", "pop --index"] {
        let id = "1".repeat(40);
        let script = format!(
            "git update-index --add --cacheinfo 160000,{id},out/s; git commit -qm link
rm -rf out/s; git rm -q --cached out/s; echo file > out/s; git add out/s; git stash -q
git sparse-checkout set in; rm -rf out/s; mkdir -p out/s; echo hidden > out/s/x.ign
set +e; $P stash {command} -q"
        );
        let left = run(env!("CARGO_BIN_EXE_arks"), &script);
        let refused = left.contains("= 128\n");
        assert!(refused || command != "pop", "{script}: {left}");
        assert!(left.contains("out/s/x.ign: hidden"), "{script}: {left}");
    }
}

/// `switch` does not list what stands in the place of the new file as a change.
#[test]
fn what_stands_in_its_place_is_no_change() {
    for there in [
        "mkdir -p out/new; echo hidden > out/new/x.ign",
        "mkdir -p out; echo mine > out/new",
    ] {
        let left = same(&format!(
            "git sparse-checkout set in; {there}; set +e; $P switch topic"
        ));
        assert!(!left.contains("M\tout/new"), "{left}");
    }
}

#[test]
fn an_abort_of_a_rebase_leaves_a_directory_outside() {
    let left = same(
        "git switch -q topic; echo three > in/a; git commit -qam three; git sparse-checkout set in
mkdir -p out; set +e; $P rebase main >/dev/null 2>&1; rm -f out/new; mkdir -p out/new
echo hidden > out/new/x.ign; $P rebase --abort",
    );
    assert!(left.contains("out/new/x.ign: hidden"), "{left}");
}

/// Without a sparse checkout ignored files make room, and an untracked file does not.
#[test]
fn a_new_file_inside_gets_its_place() {
    for command in COMMANDS {
        let ignored = "mkdir -p out/new; echo hidden > out/new/x.ign";
        let left = same(&format!("{ignored}; set +e; $P {command}"));
        let gives_way = !command.contains("--no-overwrite-ignore");
        assert_eq!(
            left.contains("out/new: new"),
            gives_way,
            "{command}: {left}"
        );
        let left = run(
            env!("CARGO_BIN_EXE_arks"),
            &format!("mkdir -p out/new; echo mine > out/new/x; set +e; $P {command}"),
        );
        assert!(left.contains("out/new/x: mine"), "{command}: {left}");
        assert!(!left.contains("= 0\n"), "{command}: {left}");
    }
}

/// `out/f` came back outside of the patterns. `reset` takes it out of the work tree again when
/// the index has a record of it, and leaves it when not.
#[test]
fn a_file_that_came_back_outside_goes_when_it_is_known() {
    let entry = "id=$(git rev-parse :out/f); git update-index --force-remove out/f
git update-index --add --cacheinfo 100644,$id,out/f";
    let record = "git update-index --no-skip-worktree out/f; git update-index -q --refresh";
    for (index, stays) in [(record, false), (entry, true)] {
        for command in [
            "reset -q --keep",
            "reset -q --merge",
            "reset -q --keep HEAD~1",
        ] {
            let left = same(&format!(
                "git sparse-checkout set in; mkdir -p out; echo one > out/f\n{index}\nset +e\n$P {command}"
            ));
            assert!(left.starts_with("= 0\n"), "{command}: {left}");
            assert_eq!(left.contains("out/f: one"), stays, "{command}: {left}");
        }
    }
}

/// The index has no record of `out/f`, which counts as edited: what is staged stays.
#[test]
fn a_reset_over_a_file_without_a_record_is_refused() {
    for sparse in [
        "true",
        "git sparse-checkout set in; mkdir -p out; echo one > out/f",
    ] {
        let left = same(&format!(
            "git switch -q -c gone; git rm -q out/f; git commit -qm gone; git switch -q main; {sparse}
id=$(git rev-parse :out/f); git update-index --force-remove out/f
git update-index --add --cacheinfo 100644,$id,out/f; git update-index --add --cacheinfo 100644,$id,out/n
set +e; $P reset -q --merge gone"
        ));
        assert!(left.starts_with("= 128\n"), "{left}");
        assert!(
            left.contains("\tout/n\n") && left.contains("out/f: one"),
            "{left}"
        );
    }
}

/// `out/s` is a submodule outside of the patterns; `next` has another commit there, or a file.
#[test]
fn what_stands_in_the_place_of_a_submodule_that_changes_stays() {
    let link = |id: &str| {
        let id = id.repeat(40);
        format!("git update-index --add --replace --cacheinfo 160000,{id},out/s")
    };
    let setup = |to: &str| {
        format!(
            "{}; git commit -qm one; git switch -q -c next; {to}; git commit -qm two
git switch -q -f main; git sparse-checkout set in; rm -rf out; mkdir -p out",
            link("1")
        )
    };
    let moved = setup(&link("2"));
    for command in [
        "switch -q next",
        "checkout -q next",
        "merge -q --ff-only next",
        "cherry-pick next",
        "reset -q --keep next",
    ] {
        let left = same(&format!("{moved}; echo mine > out/s; set +e; $P {command}"));
        assert!(left.contains("= 0\n"), "{command}: {left}");
        assert!(left.contains("out/s: mine"), "{command}: {left}");
    }
    let file = setup("rm -rf out/s; git rm -q --cached out/s; echo file > out/s; git add out/s");
    let left = same(&format!(
        "{file}; mkdir -p out/s; echo hidden > out/s/x.ign; set +e; $P reset -q --merge next"
    ));
    assert!(left.contains("= 0\n"), "{left}");
    assert!(left.contains("out/s/x.ign: hidden"), "{left}");
    // The empty directory above goes with the submodule.
    let gone = setup("git rm -q --cached out/s; rmdir out/s");
    for command in ["reset -q --hard next", "switch -q -f next"] {
        same(&format!("{gone}/s; set +e; $P {command}; ls"));
    }
}
