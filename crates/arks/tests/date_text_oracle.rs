//! Dates in free text against stock git: `--since`, commit dates and `@{<date>}`, in three
//! time zones. Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::Command;

const ZONES: [&str; 3] = ["UTC0", "EST5EDT,M3.2.0,M11.1.0", "KST-9"];

const TEXTS: [&str; 40] = [
    "now",
    "yesterday",
    "noon",
    "midnight",
    "tea",
    "never",
    "10:30",
    "10am",
    "10:30 pm",
    "yesterday noon",
    "yesterday 10:30",
    "last friday",
    "last friday at 5pm",
    "2 fridays ago",
    "last week",
    "last month",
    "last year",
    "2.days.ago",
    "two days ago",
    "1 day 2 hours ago",
    "2 years 3 months ago",
    "5",
    "2015",
    "june",
    "june 5",
    "5 june 2020",
    "june 5th, 2020",
    "2023-11-10",
    "2023-11-10 noon",
    "10.11.2023",
    "11/10/2023",
    "25/12/2022",
    "bogus",
    "2023-11-10 10:30",
    "2023-07-10 10:30 +0900",
    "2023-07-10T10:30:00Z",
    "Fri, 10 Nov 2023 10:30:00 +0900",
    "Fri Nov 10 10:30:00 2023",
    "20231110T103000",
    "1500000000",
];

/// The texts to ask for. Later versions than git 2.43 take `noon` behind a date for another day.
fn texts() -> impl Iterator<Item = &'static str> {
    let out = Command::new("git").arg("--version").output().unwrap();
    let all = out.stdout.starts_with(b"git version 2.43.");
    (TEXTS.into_iter()).filter(move |text| all || !text.ends_with(" noon"))
}

/// The output of `program`, or `None` when it failed.
fn run(program: &str, dir: &Path, zone: &str, date: Option<&str>, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("TZ", zone)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "a")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "c")
        .env("GIT_COMMITTER_EMAIL", "c@example.com");
    if let Some(date) = date {
        command.env("GIT_COMMITTER_DATE", date);
    }
    let out = command.output().unwrap();
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap())
}

/// Both programs answer the same. The clock may go on between them, so they get three turns.
fn same_as_git(dir: &Path, zone: &str, date: Option<&str>, args: &[&str]) {
    let both = || {
        let arks = run(env!("CARGO_BIN_EXE_arks"), dir, zone, date, args);
        (arks, run("git", dir, zone, date, args))
    };
    let (arks, git) = (0..3)
        .map(|_| both())
        .find(|(arks, git)| arks == git)
        .unwrap_or_else(both);
    assert_eq!(
        arks, git,
        "{zone} {date:?} {args:?} (left: arks, right: git)"
    );
}

fn repository() -> Option<tempfile::TempDir> {
    let git = Command::new("git").arg("--version").output();
    git.ok().filter(|out| out.status.success())?;
    let dir = tempfile::tempdir().unwrap();
    run("git", dir.path(), "UTC0", None, &["init", "-q"])?;
    Some(dir)
}

#[test]
fn since_reads_a_date_as_git_does() {
    let Some(dir) = repository() else { return };
    for zone in ZONES {
        for text in texts() {
            let since = format!("--since={text}");
            same_as_git(dir.path(), zone, None, &["rev-parse", &since]);
        }
    }
}

#[test]
fn a_commit_date_is_whole_and_has_the_zone_of_the_system() {
    let Some(dir) = repository() else { return };
    for zone in ZONES {
        same_as_git(dir.path(), zone, None, &["var", "GIT_COMMITTER_IDENT"]);
        for text in texts() {
            let args = ["var", "GIT_COMMITTER_IDENT"];
            same_as_git(dir.path(), zone, Some(text), &args);
        }
    }
}

#[test]
fn an_expiry_date_is_read_as_git_does() {
    let Some(dir) = repository() else { return };
    for text in texts().chain(["false", "all", "day", "monday"]) {
        let args = [
            "config",
            "--type=expiry-date",
            "--default",
            text,
            "--get",
            "a.b",
        ];
        same_as_git(dir.path(), ZONES[1], None, &args);
    }
}

/// `never` and dates before March 1973 are no date for a commit, and `never` names no entry of
/// a reflog.
#[test]
fn a_date_that_git_refuses_is_refused() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let zone = ZONES[0];
    run("git", dir, zone, None, &["init", "-q", "-b", "main"]).unwrap();
    let commit = ["commit", "-q", "--allow-empty", "-m", "x"];
    run("git", dir, zone, None, &commit).unwrap();
    for program in ["git", env!("CARGO_BIN_EXE_arks")] {
        for text in ["never", "1970-01-02", "60 years ago", "bogus"] {
            let date = format!("--date={text}");
            let args = [&commit[..], &[&date]].concat();
            assert_eq!(
                run(program, dir, zone, None, &args),
                None,
                "{program} {args:?}"
            );
        }
        for selector in ["HEAD@{never}", "main@{never}", "@{never}"] {
            for args in [&["rev-parse", selector][..], &["log", "-g", selector]] {
                assert_eq!(
                    run(program, dir, zone, None, args),
                    None,
                    "{program} {args:?}"
                );
            }
        }
    }
}
