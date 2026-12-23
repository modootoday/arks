//! `reflog expire`, `reflog delete` and `gc` against stock git: which entries stay, by age,
//! by reachability and by the limits in the configuration.
//! Cite: <https://git-scm.com/docs/git-reflog>, <https://git-scm.com/docs/git-config>
//! (`gc.reflogExpire`, `gc.<pattern>.reflogExpire`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const LOGS: [&str; 5] = [
    "HEAD",
    "refs/heads/main",
    "refs/heads/side",
    "refs/heads/gone",
    "refs/stash",
];

fn run(program: &str, cwd: &Path, args: &[&str], input: &str) -> (i32, String, String) {
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("HOME", cwd.join("no-home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_AUTHOR_DATE", "1600000000 +0000")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_DATE", "1600000000 +0000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (
        out.status.code().unwrap_or(-1),
        text(&out.stdout),
        text(&out.stderr),
    )
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let (code, out, err) = run("git", cwd, args, "");
    assert_eq!(code, 0, "git {args:?}: {err}");
    out.trim().to_string()
}

fn have_git() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

/// c1 - c2 - c3 is `main`, c1 - s2 is `side`, and c2 - l3 has no ref.
struct Repo {
    _dir: TempDir,
    root: PathBuf,
    ids: Vec<(&'static str, String)>,
}

impl Repo {
    fn new(config: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("r");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        let (_, tree, _) = run("git", &root, &["mktree"], "");
        let mut ids: Vec<(&'static str, String)> = vec![("zero", "0".repeat(40))];
        ids.push(("missing", "7".repeat(40)));
        for (name, parent) in [
            ("c1", ""),
            ("c2", "c1"),
            ("c3", "c2"),
            ("s2", "c1"),
            ("l3", "c2"),
        ] {
            let parent = ids.iter().find(|(n, _)| *n == parent).map(|(_, id)| id);
            let mut args = vec!["commit-tree", tree.trim(), "-m", name];
            args.extend(parent.iter().flat_map(|id| ["-p", id.as_str()]));
            let id = git(&root, &args);
            ids.push((name, id));
        }
        let repo = Self {
            _dir: dir,
            root,
            ids,
        };
        for (name, at) in [
            ("refs/heads/main", "c3"),
            ("refs/heads/side", "s2"),
            ("refs/stash", "c3"),
        ] {
            git(&repo.root, &["update-ref", name, repo.id(at)]);
        }
        let _ = fs::remove_dir_all(repo.root.join(".git/logs"));
        let path = repo.root.join(".git/config");
        let text = fs::read_to_string(&path).unwrap() + config;
        fs::write(path, text).unwrap();
        repo
    }

    fn id(&self, name: &str) -> &str {
        &self.ids.iter().find(|(n, _)| *n == name).unwrap().1
    }

    /// The same entries for every log: `(old, new, days ago)`.
    fn with_logs(self, now: u64) -> Self {
        let mut text = String::new();
        for (old, new, days) in [
            ("c1", "c2", 400),
            ("zero", "c1", 95),
            ("c1", "c2", 60),
            ("c2", "l3", 60),
            ("missing", "c2", 60),
            ("l3", "c2", 35),
            ("c2", "s2", 35),
            ("c1", "l3", 10),
            ("l3", "c3", 1),
        ] {
            let time = now - days * 86_400 - 3600;
            let (a, b) = (self.id(old), self.id(new));
            text += &format!(
                "{a} {b} t <t@example.invalid> {time} +0000\t{old} to {new}, {days} days\n"
            );
            if days == 400 {
                text += "not a reflog line\n";
            }
        }
        for name in LOGS {
            let path = self.root.join(".git/logs").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, &text).unwrap();
        }
        self
    }

    /// Every log after the command, and every ref.
    fn state(&self) -> Vec<String> {
        let logs = LOGS.map(|name| {
            let text = fs::read_to_string(self.root.join(".git/logs").join(name));
            format!("{name}\n{}", text.unwrap_or_else(|_| "no file".into()))
        });
        let mut state = logs.to_vec();
        state.push(git(&self.root, &["for-each-ref"]));
        state
    }
}

/// The errors of a command, each up to the line number of a configuration file. git 2.56.1
/// has other words for a ref without a log.
fn errors(text: &str) -> Vec<String> {
    let old_words = |line: &str| {
        let name = line.strip_prefix("error: reflog could not be found: '")?;
        Some(format!(
            "error: {} points nowhere!",
            name.strip_suffix('\'')?
        ))
    };
    text.lines()
        .filter(|line| !line.starts_with("warning: "))
        .map(|line| line.split(" at line ").next().unwrap_or(line))
        .map(|line| old_words(line).unwrap_or_else(|| line.to_string()))
        .collect()
}

/// The limits that the documentation gives where nothing is set. `git reflog expire` 2.56.1
/// uses the two the other way round, so git gets them written out and arks does not.
const DOCUMENTED: &str = "[gc]\nreflogExpire = 90.days\nreflogExpireUnreachable = 30.days\n";

/// Run the command with both programs, compare all that is left, and return the exit code
/// and whether anything changed.
fn same_as_git(config: &str, args: &[&str]) -> (i32, bool) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut results = Vec::new();
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        let documented = if program == "git" { DOCUMENTED } else { "" };
        let repo = Repo::new(&format!("{documented}{config}")).with_logs(now);
        let before = repo.state();
        let (mut code, out, mut err) = run(program, &repo.root, args, "");
        // git 2.56.1 goes on with the other work of `gc` here, before that it stopped.
        if program == "git" && err.contains("error: failed to run reflog") {
            assert_eq!(code, 0, "{err}");
            code = 128;
            err = err.replace("error: failed to run", "fatal: failed to run");
        }
        let mut lines: Vec<String> = out.lines().map(str::to_string).collect();
        if args.contains(&"--all") {
            lines.sort(); // git goes through the logs in the order of the directory
        }
        let state = repo.state();
        let changed = state != before;
        results.push((code, lines, errors(&err), state, changed));
    }
    let [git, arks] = &results[..] else {
        unreachable!()
    };
    assert_eq!(arks, git, "{args:?} with {config:?}");
    (git.0, git.4)
}

#[test]
fn entries_go_by_age_and_reachability_as_in_git() {
    if !have_git() {
        return;
    }
    let all = ["reflog", "expire", "--verbose", "--all"];
    for options in [
        &[][..],
        &["--expire=now"],
        &["--expire=never"],
        &["--expire-unreachable=now"],
        &["--expire=now", "--expire-unreachable=never"],
        &["--expire=never", "--expire-unreachable=now"],
        &["--expire=70.days.ago", "--expire-unreachable=45.days"],
        &["--rewrite"],
        &["--updateref", "--expire=never", "--expire-unreachable=now"],
        &["--dry-run"],
    ] {
        assert_eq!(same_as_git("", &[&all[..], options].concat()).0, 0);
    }
    for (names, code) in [
        (&["main", "HEAD"][..], 0),
        (&["gone", "main"], 255),
        (&["--dry-run", "main"], 0),
        (&["refs/heads/none"], 255),
    ] {
        let args = [&["reflog", "expire", "--verbose"], names].concat();
        assert_eq!(same_as_git("", &args).0, code, "{names:?}");
    }
}

#[test]
fn delete_does_not_touch_the_log_of_a_ref_that_is_gone() {
    if !have_git() {
        return;
    }
    let delete =
        |args: &[&str]| same_as_git("", &[&["reflog", "delete", "--verbose"], args].concat());
    assert_eq!(delete(&["main@{1}"]), (0, true));
    assert_eq!(delete(&["--dry-run", "main@{1}"]), (0, false));
    assert_eq!(delete(&["gone@{0}"]), (255, false));
    assert_eq!(delete(&["gone@{0}", "main@{0}"]), (255, true));
}

const NEVER: &str = "reflogExpire = never\nreflogExpireUnreachable = never\n";
const NOW: &str = "reflogExpire = now\nreflogExpireUnreachable = now\n";

#[test]
fn limits_of_a_pattern_count_for_the_refs_it_matches() {
    if !have_git() {
        return;
    }
    let heads = "[gc \"refs/heads/*\"]\n";
    let main = "[gc \"refs/heads/main\"]\n";
    let configs = [
        format!("{heads}{NEVER}"),
        format!("[gc]\n{NOW}{heads}{NEVER}"),
        // The first pattern in the file decides, not the narrower one.
        format!("{heads}{NEVER}{main}{NOW}"),
        format!("{main}{NOW}{heads}{NEVER}"),
        // A key that the first pattern does not have is "never".
        format!("{heads}reflogExpire = 90.days.ago\n"),
        format!("{heads}reflogExpireUnreachable = 45.days\n"),
        format!("{main}reflogExpire = now\n{heads}reflogExpireUnreachable = now\n"),
        // The last value of one key counts.
        format!("{heads}{NEVER}{heads}reflogExpire = now\n"),
        // `*` matches a slash as well, and nothing but the full name matches.
        format!("[gc \"refs*\"]\n{NOW}"),
        format!("[gc \"main\"]\n{NOW}"),
        format!("[gc \"HEAD\"]\n{NOW}"),
        format!("[gc \"REFS/heads/*\"]\n{NOW}"),
        // The stash keeps its entries unless a pattern names it.
        format!("[gc]\n{NOW}"),
        "[gc \"refs/stash\"]\nreflogExpire = now\n".to_string(),
    ];
    for config in &configs {
        for args in [
            &["reflog", "expire", "--all"][..],
            &["reflog", "expire", "--all", "--expire=70.days.ago"],
            &["gc", "-q"],
        ] {
            assert_eq!(same_as_git(config, args).0, 0);
        }
    }
    let config = format!("[gc]\n{NEVER}{heads}{NOW}");
    assert_eq!(same_as_git(&config, &["gc", "-q"]), (0, false));
}

#[test]
fn a_limit_that_cannot_be_read_stops_before_anything_changes() {
    if !have_git() {
        return;
    }
    for key in [
        "[gc]\nreflogExpire",
        "[gc]\nreflogExpireUnreachable",
        "[gc \"refs/heads/*\"]\nreflogExpire",
        "[gc \"refs/none\"]\nreflogExpireUnreachable",
    ] {
        for value in [" = junk words", " =", ""] {
            let config = format!("{key}{value}\n");
            for args in [
                &["reflog", "expire", "--all"][..],
                &["reflog", "expire", "--expire=now", "main"],
                &["gc", "-q", "--prune=now"],
            ] {
                assert_eq!(same_as_git(&config, args), (128, false));
            }
        }
    }
}

#[test]
fn messages_may_be_in_any_encoding() {
    if !have_git() {
        return;
    }
    for args in [
        &["reflog", "expire", "--expire=70.days.ago", "--all"][..],
        &["reflog", "delete", "main@{0}"],
        &["gc", "-q"],
        &["rev-parse", "main@{1}"],
    ] {
        let mut results = Vec::new();
        for program in ["git", env!("CARGO_BIN_EXE_arks")] {
            let repo = Repo::new("");
            let log = repo.root.join(".git/logs/refs/heads/main");
            fs::create_dir_all(log.parent().unwrap()).unwrap();
            let mut bytes = Vec::new();
            for (old, new, time) in [
                ("zero", "c1", 1_600_000_000),
                ("c1", "c2", 4_000_000_000_u64),
            ] {
                let (old, new) = (repo.id(old), repo.id(new));
                let who = "J\u{f6}rg <j@example.invalid>".chars().map(|c| c as u8);
                bytes.extend(format!("{old} {new} ").bytes());
                bytes.extend(who);
                bytes.extend(format!(" {time} +0000\tcaf").bytes());
                bytes.extend(b"\xe9\r\n");
            }
            fs::write(&log, bytes).unwrap();
            let (code, out, _) = run(program, &repo.root, args, "");
            results.push((code, out, fs::read(&log).unwrap()));
        }
        assert_eq!(results[1], results[0], "{args:?}");
    }
}
