//! Dates in free text against stock git: `--since`, commit dates and `@{<date>}`, in three
//! time zones. Skipped when `git` is not on PATH.

use std::path::Path;
use std::process::Command;

const ZONES: [&str; 3] = ["UTC0", "EST5EDT,M3.2.0,M11.1.0", "KST-9"];

const TEXTS: [&str; 50] = [
    "now",
    "yesterday",
    "noon",
    "midnight",
    "tea",
    "never",
    "10:30",
    "10am",
    "10:30 pm",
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
    "1500000000 pm +0900",
    "1500000000 june 2015",
    "2 days ago 1500000000",
    "60 years ago",
    "50000000 hours ago",
    "4102444800 seconds ago",
    "4294967297 fridays ago",
    "4294967298 am",
    "4294967369 june 4",
    "9000000000000000000 years ago",
    "9223372036854775807 months ago",
    "99999999999999999999 weeks ago",
];

/// Texts that git 2.43 reads in another way than later versions, which arks follows: it does
/// not know `today`, and may go back a day too much for a time of day.
const LATER_TEXTS: [&str; 18] = [
    "today",
    "10:30 today",
    "today last month",
    "june 5 today",
    "yesterday noon",
    "noon yesterday",
    "tea yesterday",
    "tea today",
    "noon 2 days ago",
    "2 days ago noon",
    "last month tea",
    "tea last month",
    "last friday at noon",
    "2023-11-10 noon",
    "noon june 5",
    "tea 5",
    "noon tea",
    "yesterday yesterday",
];

/// The texts to ask on this system. The others name times for which its C library has no date
/// or another one than elsewhere; git passes on what the library says.
fn texts() -> impl Iterator<Item = &'static str> {
    let other: &[&str] = if cfg!(windows) {
        &["60 years ago", "9000000000000000000 years ago"]
    } else if cfg!(target_os = "macos") {
        &["50000000 hours ago"]
    } else {
        &[]
    };
    TEXTS.into_iter().filter(|text| !other.contains(text))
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

/// The texts that git reads as later versions than 2.43 do.
fn later_texts(dir: &Path) -> &'static [&'static str] {
    let ask = |text: &str| run("git", dir, ZONES[0], None, &["rev-parse", text]);
    if ask("--since=today") == ask("--since=midnight") {
        &LATER_TEXTS
    } else {
        &[]
    }
}

/// What differs when both programs answer. The clock may go on between them, so they get three
/// turns.
fn difference(dir: &Path, zone: &str, date: Option<&str>, args: &[&str]) -> Option<String> {
    let both = || {
        let arks = run(env!("CARGO_BIN_EXE_arks"), dir, zone, date, args);
        (arks, run("git", dir, zone, date, args))
    };
    if (0..3).any(|_| {
        let (arks, git) = both();
        arks == git
    }) {
        return None;
    }
    let (arks, git) = both();
    (arks != git).then(|| format!("{zone} {date:?} {args:?}: arks {arks:?}, git {git:?}"))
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
    let mut wrong = Vec::new();
    for zone in ZONES {
        for text in texts().chain(later_texts(dir.path()).iter().copied()) {
            let since = format!("--since={text}");
            wrong.extend(difference(dir.path(), zone, None, &["rev-parse", &since]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_commit_date_is_whole_and_has_the_zone_of_the_system() {
    let Some(dir) = repository() else { return };
    let args = ["var", "GIT_COMMITTER_IDENT"];
    let mut wrong = Vec::new();
    for zone in ZONES {
        wrong.extend(difference(dir.path(), zone, None, &args));
        for text in texts().chain(later_texts(dir.path()).iter().copied()) {
            wrong.extend(difference(dir.path(), zone, Some(text), &args));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_expiry_date_is_read_as_git_does() {
    let Some(dir) = repository() else { return };
    let mut wrong = Vec::new();
    let others = ["false", "all", "day", "monday"];
    let later = later_texts(dir.path()).iter().copied();
    for text in texts().chain(later).chain(others) {
        let args = [
            "config",
            "--type=expiry-date",
            "--default",
            text,
            "--get",
            "a.b",
        ];
        wrong.extend(difference(dir.path(), ZONES[1], None, &args));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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
