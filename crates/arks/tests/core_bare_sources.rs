//! Which `core.bare` counts, compared with git: the work tree follows from the repository's
//! own configuration, `rev-parse --is-bare-repository` takes the last value of all of it.
//! Cite: <https://git-scm.com/docs/git-config> ("Includes", `core.bare`),
//! <https://git-scm.com/docs/git-rev-parse> (`--is-bare-repository`).

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const EXPLICIT: &[&str] = &["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"];

/// The exit code and the standard output of `program` with the global configuration
/// `global`, a file beside the repository.
fn run(program: &str, dir: &Path, global: &Path, git_dir: Option<&Path>, args: &[&str]) -> Seen {
    let mut command = Command::new(program);
    for name in EXPLICIT {
        command.env_remove(name);
    }
    if let Some(git_dir) = git_dir {
        command.env("GIT_DIR", git_dir);
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    (out.status.code(), text)
}

type Seen = (Option<i32>, String);

/// What `--is-bare-repository` says with `settings`: the `core.bare` of the repository, of a
/// file that it includes, of the global file and of the command line. All else is as in git.
fn is_bare(settings: [Option<bool>; 4], in_linked: bool) -> String {
    let temp = TempDir::new().unwrap();
    let [repo, global, none] = ["repo", "global", "none"].map(|name| temp.path().join(name));
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let (code, text) = run("git", &repo, &none, None, args);
        assert_eq!(code, Some(0), "git {args:?}: {text}");
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("file"), "a\n").unwrap();
    git(&["add", "file"]);
    git(&["-c", "maintenance.auto=false", "commit", "-qm", "one"]);
    git(&["worktree", "add", "-q", "../linked"]);
    std::fs::write(repo.join("file"), "edited\n").unwrap();
    std::fs::write(temp.path().join("linked/file"), "edited\n").unwrap();

    let [own, included, in_global, given] = settings;
    let section = |bare: Option<bool>| bare.map(|bare| format!("[core]\n\tbare = {bare}\n"));
    let config = repo.join(".git/config");
    let kept = std::fs::read_to_string(&config).unwrap();
    let mut text: String = kept
        .lines()
        .filter(|line| !line.contains("bare"))
        .map(|line| format!("{line}\n"))
        .collect();
    text += &section(own).unwrap_or_default();
    if let Some(included) = section(included) {
        std::fs::write(repo.join(".git/more"), included).unwrap();
        text += "[include]\n\tpath = more\n";
    }
    std::fs::write(&config, text).unwrap();
    std::fs::write(&global, section(in_global).unwrap_or_default()).unwrap();
    let given = given.map(|bare| format!("core.bare={bare}"));
    let options: Vec<&str> = given.iter().flat_map(|given| ["-c", &**given]).collect();

    let dir = match in_linked {
        true => temp.path().join("linked"),
        false => repo.clone(),
    };
    let git_dir = match in_linked {
        true => repo.join(".git/worktrees/linked"),
        false => repo.join(".git"),
    };
    let mut answers = Vec::new();
    for named in [None, Some(&*git_dir)] {
        for args in [
            &["rev-parse", "--is-bare-repository"][..],
            &["rev-parse", "--show-toplevel"],
            &["status", "--porcelain"],
        ] {
            let args = [&options[..], args].concat();
            let [arks, git] =
                [ARKS, "git"].map(|program| run(program, &dir, &global, named, &args));
            // `status` refuses with 1 where git refuses with 128.
            let result =
                |(code, printed): &(Option<i32>, String)| (*code == Some(0), printed.clone());
            assert_eq!(
                result(&arks),
                result(&git),
                "{settings:?} {in_linked} {named:?} {args:?}"
            );
            answers.push(git.1);
        }
    }
    answers.swap_remove(0)
}

#[test]
fn the_last_core_bare_is_the_answer() {
    let (yes, no) = (Some(true), Some(false));
    for (settings, answer) in [
        ([yes, None, None, None], "true\n"),
        ([yes, no, None, None], "false\n"),
        ([yes, None, None, no], "false\n"),
        ([yes, None, no, None], "true\n"),
        ([None, None, no, None], "false\n"),
        ([None, yes, None, None], "false\n"),
        ([no, yes, None, yes], "false\n"),
    ] {
        assert_eq!(is_bare(settings, false), answer, "{settings:?}");
    }
}

#[test]
fn a_linked_work_tree_is_not_bare() {
    for bare in [true, false] {
        for given in [None, Some(true), Some(false)] {
            let settings = [Some(bare), None, None, given];
            assert_eq!(is_bare(settings, true), "false\n", "{settings:?}");
        }
    }
}
