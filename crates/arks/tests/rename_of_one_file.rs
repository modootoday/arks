//! `log --follow`, `log -L` and `blame` look for the file that one new file was made from (#1619).
//!
//! Primary: <https://git-scm.com/docs/git-log> (`--follow`, `-L`),
//! <https://git-scm.com/docs/git-blame>. The rows are measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Exit code and output.
fn run(program: &str, root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for name in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"] {
        command.env_remove(name);
    }
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Rename Tester");
        command.env(format!("GIT_{who}_EMAIL"), "rename@example.com");
    }
    let out = command
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8_lossy(&out.stderr);
    (out.status.code(), text)
}

fn lines(word: &str, count: usize) -> String {
    (0..count).map(|n| format!("{word}{n:07}\n")).collect()
}

/// 200 lines, `kept` of them from `lines("a", 200)`.
fn like(kept: usize, word: &str) -> String {
    lines("a", kept) + &lines(word, 200 - kept)
}

type Files<'a> = &'a [(&'a str, String)];

/// Puts exactly these files into the index.
fn stage(root: &Path, files: Files) {
    let done = run(ARKS, root, &["rm", "-r", "-q", "--ignore-unmatch", "."]);
    assert_eq!(done.0, Some(0), "{done:?}");
    for (name, text) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        assert_eq!(run(ARKS, root, &["add", name]).0, Some(0), "{name}");
    }
}

/// A commit with `old`; `new` is staged.
fn repository(old: Files, new: Files) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    run(ARKS, root, &["init", "-q"]);
    run(ARKS, root, &["config", "core.autocrlf", "false"]);
    stage(root, old);
    assert_eq!(run(ARKS, root, &["commit", "-q", "-m", "one"]).0, Some(0));
    stage(root, new);
    tmp
}

fn has_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// Runs the command in a repository with the two commits, and compares with git.
fn shown(old: Files, new: Files, args: &str) -> String {
    let tmp = repository(old, new);
    let root = tmp.path();
    assert_eq!(run(ARKS, root, &["commit", "-q", "-m", "two"]).0, Some(0));
    let words: Vec<&str> = args.split(' ').collect();
    let mine = run(ARKS, root, &words);
    assert_eq!(mine.0, Some(0), "{args}: {}", mine.1);
    if has_git() {
        assert_eq!(mine, run("git", root, &words), "{args}");
    }
    mine.1
}

/// The history of `f`.
fn followed(old: Files, new: Files, options: &str) -> String {
    let args = format!("log --follow --format=%s --name-status{options} -- f");
    let out = shown(old, new, &args).replace('\t', " ");
    Vec::from_iter(out.lines().filter(|line| !line.is_empty())).join(", ")
}

/// The old names in `blame f`, each once.
fn blamed(old: Files, new: Files) -> Vec<String> {
    let out = shown(old, new, "blame --porcelain HEAD -- f");
    let mut names: Vec<String> = out
        .lines()
        .filter_map(|line| line.strip_prefix("filename "))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names
}

#[test]
fn follow_finds_a_file_that_is_more_like_another_new_one() {
    let old = [("o", lines("a", 200))];
    let new = [("f", like(140, "z")), ("near", like(190, "n"))];
    for options in ["", " --no-renames", " -C", " -M60%"] {
        assert_eq!(followed(&old, &new, options), "two, R070 o f, one, A o");
    }
    assert_eq!(followed(&old, &new, " -M80%"), "two, A f");
}

#[test]
fn follow_takes_the_most_alike_file_whatever_its_name() {
    let old = [("d/f", like(180, "z")), ("g", lines("a", 200))];
    let new = [("f", like(194, "q"))];
    assert_eq!(followed(&old, &new, ""), "two, R097 g f, one, A g");
}

#[test]
fn follow_goes_on_in_the_file_that_was_copied() {
    let text = lines("a", 200);
    let old = [("k", text.clone())];
    let changed = format!("{text}more\n");
    for (kept, new, percent) in [
        (&text, like(180, "z"), "090"),
        (&changed, like(180, "z"), "090"),
        (&text, text.clone(), "100"),
    ] {
        let new = [("f", new), ("k", kept.clone())];
        for options in ["", " -C"] {
            let expected = format!("two, C{percent} k f, one, A k");
            assert_eq!(followed(&old, &new, options), expected);
        }
    }
}

/// The names in the patches of `log -L` for the lines of `f`, the newest commit first. The rest
/// of the output is not the same in the two versions of git.
fn traced(old: Files, new: Files, before: &str, options: &str) -> String {
    let tmp = repository(old, new);
    let root = tmp.path();
    assert_eq!(run(ARKS, root, &["commit", "-q", "-m", "two"]).0, Some(0));
    let args = format!("{before}log -L1,30:f --format=%s{options}");
    let names = |program: &str| {
        let (code, out) = run(program, root, &Vec::from_iter(args.split(' ')));
        assert_eq!(code, Some(0), "{program} {args}: {out}");
        let names = out.lines().filter_map(|line| {
            let name = line.strip_prefix("--- ").or(line.strip_prefix("+++ "))?;
            Some(name.to_string())
        });
        Vec::from_iter(names).join(" ")
    };
    let mine = names(ARKS);
    if has_git() {
        assert_eq!(mine, names("git"), "{args}");
    }
    mine
}

#[test]
fn line_history_goes_on_in_the_old_file_as_the_options_say() {
    let (stops, goes_on) = ("/dev/null b/f", "a/o b/f /dev/null b/o");
    let changed_ends = lines("a", 200).replace('\n', "\r\n");
    let old = [("o", lines("a", 200))];
    // Another new file that is more like the old one does not take it away.
    let new = [("f", changed_ends), ("near", like(190, "n"))];
    for (before, options, expected) in [
        ("", "", goes_on),
        ("", " -C", goes_on),
        ("", " --no-renames", stops),
        ("", " -M95%", stops),
        ("", " -C95%", stops),
        ("", " -M95% -C", goes_on),
        ("", " --no-renames -M", goes_on),
        ("-c diff.renames=false ", "", stops),
        ("-c diff.renames=false ", " -M", goes_on),
    ] {
        assert_eq!(
            traced(&old, &new, before, options),
            expected,
            "{before}{options}"
        );
    }
}

#[test]
fn line_history_prefers_a_file_that_kept_its_name() {
    let old = [("d/f", like(180, "z")), ("g", lines("a", 200))];
    let new = [("f", like(194, "q"))];
    assert_eq!(traced(&old, &new, "", ""), "/dev/null b/d/f");
    assert_eq!(traced(&old, &new, "", " -C"), "/dev/null b/g");
    // A file that still exists is no source, also with `-C`.
    let old = [("k", lines("a", 200))];
    let new = [("k", lines("a", 200) + "more\n"), ("f", like(180, "z"))];
    assert_eq!(traced(&old, &new, "", " -C"), "/dev/null b/f");
}

#[test]
fn blame_prefers_a_file_that_kept_its_name() {
    let old = [("d/f", like(180, "z")), ("g", lines("a", 200))];
    let new = [("f", like(194, "q"))];
    assert_eq!(blamed(&old, &new), ["d/f", "f"]);
    // Another new file has the name too.
    let new = [("e/f", like(170, "q")), ("f", like(194, "q"))];
    assert_eq!(blamed(&old, &new), ["d/f", "f"]);
    // Not alike enough.
    let old = [("d/f", like(120, "z")), ("g", lines("a", 200))];
    let new = [("f", like(194, "q"))];
    assert_eq!(blamed(&old, &new), ["f", "g"]);
}

#[test]
fn blame_looks_at_this_file_only() {
    let old = [("o", lines("a", 200)), ("p", like(160, "z"))];
    let new = [("f", like(170, "q")), ("near", like(190, "n"))];
    assert_eq!(blamed(&old, &new), ["f", "o"]);
}
