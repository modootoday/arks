//! `apply` and the counts in the hunk headers of a patch, compared with git.
//! Cite: <https://git-scm.com/docs/git-apply> (`--recount`, `--cached`).

use std::fs;
use std::path::Path;
use std::process::Command;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const HEAD: &str = "--- a/f\n+++ b/f\n";

/// `program` in `dir`, without the configuration of the machine.
fn command(program: &str, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    command
}

/// The exit code and what `program` writes to standard error.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = command(program, dir).args(args).output().unwrap();
    let mut text = String::from_utf8(out.stdout).unwrap();
    text.push_str(&String::from_utf8(out.stderr).unwrap());
    (out.status.code(), text)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

/// A repository `r` with the files `f` and `g`, each with the lines 1 to 3; none without git.
fn repository() -> Option<tempfile::TempDir> {
    Command::new("git").arg("--version").output().ok()?;
    let outer = tempfile::tempdir().unwrap();
    let dir = outer.path().join("r");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-q"]);
    for file in ["f", "g"] {
        fs::write(dir.join(file), "1\n2\n3\n").unwrap();
    }
    git(&dir, &["add", "f", "g"]);
    Some(outer)
}

/// The number of the line that is called corrupt, as git has written it before and after 2.44.
fn corrupt_line(text: &str) -> Option<usize> {
    let (_, place) = text.split_once("corrupt patch at ")?;
    let number = place.lines().next()?.rsplit([':', ' ']).next()?;
    number.parse().ok()
}

/// What `apply` with `args` does to `patch`: exit code, corrupt line, both files, the index.
fn applied(
    program: &str,
    dir: &Path,
    patch: &str,
    args: &[&str],
) -> (Option<i32>, Option<usize>, [String; 3]) {
    let _ = fs::remove_file(dir.join("e"));
    git(dir, &["checkout-index", "-f", "-a"]);
    let before = git(dir, &["write-tree"]);
    fs::write(dir.join("../p"), patch).unwrap();
    let (code, text) = run(program, dir, &[&["apply"], args, &["../p"]].concat());
    let read = |file: &str| fs::read_to_string(dir.join(file)).unwrap_or_default();
    let after = [read("f"), read("g"), git(dir, &["ls-files", "-s"])];
    git(dir, &["read-tree", before.trim()]);
    (code, corrupt_line(&text), after)
}

#[test]
fn every_pair_of_counts_is_taken_as_by_git() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let second = "@@ -3 +3 @@\n-3\n+drei\n";
    for lines in [" 1\n-2\n+two\n 3\n", " 1\n-2\n+two\n+more\n 3\n"] {
        for after in ["", second, "-- \n2.43.0\n\n", "text\n"] {
            for (old, new) in (0..25).map(|n| (n / 5, n % 5)) {
                let patch = format!("{HEAD}@@ -1,{old} +1,{new} @@\n{lines}{after}");
                for args in [&["--cached"][..], &["--recount"]] {
                    let expected = applied("git", &dir, &patch, args);
                    let found = applied(ARKS, &dir, &patch, args);
                    assert_eq!(found, expected, "{args:?}\n{patch}");
                }
            }
        }
    }
}

#[test]
fn headers_in_other_places_are_taken_as_by_git() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let hunk = "@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n";
    let of_g = HEAD.replace("/f", "/g");
    let patches = [
        format!("text\n{hunk}{HEAD}{hunk}"),
        format!("diff --git a/f b/f\n{hunk}"),
        format!("diff --git a/f b/f\nindex 0..1 100644\n{hunk}"),
        format!("{HEAD}{}", hunk.replace(" @@\n", "\n")),
        format!("{HEAD}{}", hunk.replace("-1,3", "-1,x")),
        format!("{HEAD}{}", hunk.trim_end()),
        format!("{HEAD}{}", hunk.replace(" 1\n", "\\ x\n 1\n")),
        format!("{HEAD}{}", hunk.replace(" 1\n", "\t1\n")),
        format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n 2\n 3\n"),
        format!("{HEAD}{hunk}{of_g}{}", hunk.replace(",3", ",4")),
        format!(
            "{HEAD}{}diff --git a/g b/g\n{of_g}{hunk}",
            hunk.replace(",3", ",2")
        ),
        format!("{HEAD}{hunk}text\n{hunk}"),
        format!(
            "{HEAD}{}\\ No newline at end of file\n@@ -3 +3 @@\n-3\n+x\n",
            hunk
        ),
        format!("{HEAD}{hunk}\\ short\n"),
        format!(
            "diff --git a/f b/f\n{HEAD}{hunk}{HEAD}{}",
            hunk.replace("two", "2")
                .replace("-2", "-two")
                .replace("+2", "+zwei")
        ),
        format!("{HEAD}text\n"),
        "diff --git a/f b/f\nindex 0..1 100644\n".to_owned(),
        "diff --git a/f b/f\nold mode 100644\nnew mode 100755".to_owned(),
        "diff --git a/f b/f\ndeleted file mode 100644".to_owned(),
        "diff --git a/f b/e\nrename from f\nrename to e\n".to_owned(),
        "diff --git a/f b/e\nrename from f\nrename to e".to_owned(),
        "diff --git a/f b/e\nrename from f\n".to_owned(),
        "diff --git a/f b/e\nrename to e\n".to_owned(),
        format!("diff --git a/f b/f\n--- a/f\n{hunk}"),
        format!("diff --git a/f b/f\n+++ b/f\n{hunk}"),
        format!("diff --git a/f b/f\nold mode 100644\nnew mode 100755\n--- a/f\n{hunk}"),
        format!("diff --git a/f b/e\nrename to e\n--- a/f\n{hunk}"),
        format!("diff --git a/f b/e\nrename from f\n+++ b/e\n{hunk}"),
        format!("diff --git a/f b/e\nrename to e\n+++ b/e\n{hunk}"),
        "diff --git a/e b/e\nnew file mode 100644\n+++ b/e\n@@ -0,0 +1 @@\n+1\n".to_owned(),
        "diff --git a/e b/e\nnew file mode 100644\n--- /dev/null\n@@ -0,0 +1 @@\n+1\n".to_owned(),
        "diff --git a/f b/f\ndeleted file mode 100644\n--- a/f\n@@ -1,3 +0,0 @@\n-1\n-2\n-3\n"
            .to_owned(),
        format!("{HEAD}{hunk}text\n@@ -9 +9 @@"),
        format!("{HEAD}@@ -1,3 +1,3 @@"),
    ];
    for patch in &patches {
        for args in [&["--cached"][..], &["--recount"], &["--check"], &["-R"]] {
            let expected = applied("git", &dir, patch, args);
            let found = applied(ARKS, &dir, patch, args);
            assert_eq!(found, expected, "{args:?}\n{patch}");
        }
    }
}

#[test]
fn a_file_changed_twice_is_undone() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let second = "@@ -1,3 +1,3 @@\n 1\n-two\n+zwei\n 3\n";
    let patch = format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n{HEAD}{second}");
    fs::write(dir.join("../p"), patch).unwrap();
    for args in [&["apply", "../p"][..], &["apply", "-R", "../p"]] {
        assert_eq!(run(ARKS, &dir, args), (Some(0), String::new()), "{args:?}");
    }
    assert_eq!(fs::read_to_string(dir.join("f")).unwrap(), "1\n2\n3\n");
}

#[test]
fn a_file_with_other_line_ends_is_unchanged_after_apply_cached() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    fs::write(dir.join(".gitattributes"), "f text eol=crlf\n").unwrap();
    fs::write(dir.join("f"), "1\r\ntwo\r\n3\r\n").unwrap();
    let patch = format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n");
    fs::write(dir.join("../p"), patch).unwrap();
    let (code, text) = run(ARKS, &dir, &["apply", "--cached", "../p"]);
    assert_eq!(code, Some(0), "{text}");
    let status = git(&dir, &["status", "--porcelain", "f"]);
    assert_eq!(status, "A  f\n");
}

/// Patches of `f` without a line end behind the last line.
const CUT: [&str; 6] = [
    "--- a/f\n+++ b/f\n@@ -1,3 +1,3 @@\n 1\n 2\n-3\n+x\n\\ No newline at end of file",
    "diff --git a/f b/f\nold mode 100644\nnew mode 100755",
    "diff --git a/f b/e\nsimilarity index 100%\nrename from f\nrename to e",
    "diff --git a/z b/z\nnew file mode 100644",
    "diff --git a/z b/z\nnew file mode 100644\nindex 0000000..e69de29",
    "",
];

#[test]
fn a_patch_without_a_last_line_end_is_kept_apart_from_the_next() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let base = git(&dir, &["write-tree"]);
    let next = [
        "diff --git a/g b/h\nsimilarity index 100%\nrename from g\nrename to h\n",
        "diff --git a/g b/g\nold mode 100644\nnew mode 100755\n",
        "diff --git a/n b/n\nnew file mode 100755\nindex 0000000..e69de29\n",
        "--- a/g\n+++ b/g\n@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n",
    ];
    for (first, second) in CUT.iter().flat_map(|cut| next.map(|next| (cut, next))) {
        fs::write(dir.join("../1"), first).unwrap();
        fs::write(dir.join("../2"), second).unwrap();
        for from_input in [false, true] {
            let result = |program: &str| {
                git(&dir, &["read-tree", "--reset", base.trim()]);
                let mut apply = command(program, &dir);
                apply.args([
                    "apply",
                    "--cached",
                    if from_input { "-" } else { "../1" },
                    "../2",
                ]);
                apply.stdin(fs::File::open(dir.join("../1")).unwrap());
                let out = apply.output().unwrap();
                (out.status.code(), git(&dir, &["ls-files", "-s"]))
            };
            let expected = result("git");
            let is_read = first.contains("\\ No newline") || first.contains("index 0");
            let code = if is_read { 0 } else { 128 };
            assert_eq!(expected.0, Some(code), "{first}\n{second}");
            assert_eq!(
                result(ARKS),
                expected,
                "input: {from_input}\n{first}\n{second}"
            );
        }
    }
}

#[test]
fn patches_are_applied_in_the_order_of_the_arguments() {
    let Some(outer) = repository() else {
        return;
    };
    let dir = outer.path().join("r");
    let hunk = |old: &str, new: &str| format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-{old}\n+{new}\n 3\n");
    fs::write(dir.join("../1"), hunk("2", "two")).unwrap();
    fs::write(dir.join("../2"), hunk("two", "zwei")).unwrap();
    let both = [
        ("2", &["apply", "../1", "-"][..], "../2"),
        ("2", &["apply", "-", "../2"], "../1"),
        ("zwei", &["apply", "-R", "../2", "../1"], "../1"),
        ("zwei", &["apply", "-R", "../1", "../2"], "../1"),
    ];
    for (line, args, input) in both {
        let result = |program: &str| {
            fs::write(dir.join("f"), format!("1\n{line}\n3\n")).unwrap();
            let mut apply = command(program, &dir);
            apply.args(args);
            apply.stdin(fs::File::open(dir.join(input)).unwrap());
            let code = apply.output().unwrap().status.code();
            (code, fs::read_to_string(dir.join("f")).unwrap())
        };
        let expected = result("git");
        let is_applied = args[1..] != ["-R", "../1", "../2"];
        assert_eq!(expected.0, Some(i32::from(!is_applied)), "{args:?}");
        assert_eq!(result(ARKS), expected, "{args:?}");
    }
}

#[test]
fn an_entry_of_apply_cached_is_clean_when_the_file_has_the_content() {
    let commands: [&[&str]; 7] = [
        &["status", "--porcelain"],
        &["diff", "--quiet"],
        &["diff", "--stat"],
        &["checkout", "-q", "same"],
        &["checkout", "-q", "patched"],
        &["checkout", "-q", "other"],
        &["stash", "push", "-q"],
    ];
    for command in commands {
        let result = |program: &str| {
            let outer = repository()?;
            let dir = outer.path().join("r");
            for (key, value) in [("user.name", "t"), ("user.email", "t@example.com")] {
                git(&dir, &["config", key, value]);
            }
            git(&dir, &["commit", "-q", "-m", "base"]);
            git(&dir, &["branch", "work"]);
            for (branch, file, text) in [
                ("same", "g", "g\n"),
                ("patched", "f", "1\ntwo\n3\n"),
                ("other", "f", "other\n"),
            ] {
                git(&dir, &["checkout", "-q", "-b", branch, "work"]);
                fs::write(dir.join(file), text).unwrap();
                git(&dir, &["commit", "-q", "-a", "-m", branch]);
            }
            git(&dir, &["checkout", "-q", "work"]);
            let patch = format!("{HEAD}@@ -1,3 +1,3 @@\n 1\n-2\n+two\n 3\n");
            fs::write(dir.join("../p"), patch).unwrap();
            fs::write(dir.join("f"), "1\ntwo\n3\n").unwrap();
            let applied = run(program, &dir, &["apply", "--cached", "../p"]);
            assert_eq!(applied, (Some(0), String::new()), "{program}");
            let (code, mut text) = run(program, &dir, command);
            if code != Some(0) {
                // Both name the file; arks adds a code to the message.
                assert!(text.contains("\tf\n"), "{program}: {text}");
                text.clear();
            }
            let state = [
                fs::read_to_string(dir.join("f")).unwrap(),
                git(&dir, &["ls-files", "-s"]),
                git(&dir, &["status", "--porcelain"]),
                git(&dir, &["branch", "--show-current"]),
                run(
                    "git",
                    &dir,
                    &["rev-parse", "-q", "--verify", "stash^{tree}"],
                )
                .1,
                run(
                    "git",
                    &dir,
                    &["rev-parse", "-q", "--verify", "stash^2^{tree}"],
                )
                .1,
            ];
            Some((code, text, state))
        };
        assert_eq!(result(ARKS), result("git"), "{command:?}");
    }
}
