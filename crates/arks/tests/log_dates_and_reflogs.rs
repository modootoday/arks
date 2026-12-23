//! Date formats in `log`, `show`, `rev-list` and `reflog`, and `log -g`, against stock git.
//! Cite: <https://git-scm.com/docs/git-log> (`--date`, `--relative-date`, `%ar`, `-g`),
//! <https://git-scm.com/docs/git-reflog>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

const DAY: u64 = 86_400;

fn run(program: &str, root: &Path, zone: &str, date: &str, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(root)
        .env("ARKS_PERSONALITY", "git")
        .env("LC_ALL", "C")
        .env("TZ", zone)
        .env("HOME", root.join("no-home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "A U Thor")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_NAME", "C O Mitter")
        .env("GIT_COMMITTER_EMAIL", "committer@example.invalid")
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (
        out.status.code().unwrap_or(-1),
        text(&out.stdout),
        text(&out.stderr),
    )
}

struct Repo {
    _dir: TempDir,
    root: PathBuf,
}

impl Repo {
    /// Commits of many ages on `main` and `side`, a reset, and a tag. `None` without git.
    fn new() -> Option<Self> {
        Command::new("git").arg("--version").output().ok()?;
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("r");
        fs::create_dir(&root).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now = now.as_secs();
        let git = |ago: u64, zone: &str, args: &[&str]| {
            let date = format!("{} {zone}", now - ago);
            let (code, _, err) = run("git", &root, "UTC", &date, args);
            assert_eq!(code, 0, "{args:?}: {err}");
        };
        git(0, "+0000", &["init", "-q", "-b", "main"]);
        // Every age is 20 minutes away from the next word.
        for (days, minutes, zone) in [
            (700, 20, "+0900"),
            (200, 20, "-0330"),
            (30, 20, "+0000"),
            (4, 20, "+0900"),
            (1, 140, "+0000"),
            (0, 320, "+0900"),
        ] {
            fs::write(root.join("f"), format!("{days}\n")).unwrap();
            git(0, zone, &["add", "f"]);
            let message = format!("day {days}\n\nmore");
            let ago = days * DAY + minutes * 60;
            git(ago, zone, &["commit", "-q", "-m", &message]);
        }
        git(200 * 60, "+0000", &["branch", "side", "HEAD~2"]);
        git(140 * 60, "+0100", &["reset", "-q", "--hard", "HEAD~1"]);
        git(0, "+0000", &["update-ref", "refs/tags/v", "HEAD~3"]);
        Some(Self { _dir: dir, root })
    }

    /// The same output and exit code from both programs. Later versions than git 2.43 show UTC
    /// as `Z` in strict ISO dates, and some run `whatchanged` only with an option of its own.
    fn same(&self, zone: &str, args: &[&str]) -> (i32, String) {
        let ask = |program, args: &[&str]| run(program, &self.root, zone, "", args);
        let mut git = ask("git", args);
        let mut arks = ask(env!("CARGO_BIN_EXE_arks"), args);
        if !ask("git", &["--version"])
            .1
            .starts_with("git version 2.43.")
        {
            if git.0 == 128 && args[0] == "whatchanged" {
                git = ask("git", &[args, &["--i-still-use-this"]].concat());
            }
            arks.1 = arks.1.replace("+00:00", "Z");
        }
        assert_eq!((&arks.0, &arks.1), (&git.0, &git.1), "{args:?}: {}", arks.2);
        (git.0, git.1)
    }
}

#[test]
fn every_date_format_is_that_of_git() {
    let Some(repo) = Repo::new() else { return };
    let formats = [
        "relative",
        "human",
        "default",
        "iso",
        "iso-strict",
        "rfc",
        "short",
        "raw",
        "unix",
        "format:%Y %b %z [%Z]",
        "local",
        "auto:relative",
    ];
    let mut dates: Vec<String> = formats.iter().map(|f| format!("--date={f}")).collect();
    dates.extend(formats[..9].iter().map(|f| format!("--date={f}-local")));
    dates.push("--date=format-local:%H:%M %z".into());
    dates.push("--relative-date".into());
    // Local zones come from the system on Unix.
    let zones: &[&str] = if cfg!(unix) {
        &["UTC", "XYZ-3:30", "EST5EDT"]
    } else {
        &["UTC"]
    };
    for date in &dates {
        for zone in zones {
            repo.same(zone, &["log", date, "--format=%ad|%cd"]);
        }
        for args in [
            &["log", date, "-3"][..],
            &["log", date, "-1", "--format=fuller"],
            &["show", "-s", date],
            &["rev-list", "-2", "--format=%ad", date, "HEAD"],
            &["rev-list", "-2", "--pretty=medium", date, "HEAD"],
            &["reflog", date],
            &["log", "-g", date, "--format=%gd|%gD"],
        ] {
            assert_eq!(repo.same("UTC", args).0, 0);
        }
    }
    repo.same("UTC", &["log", "--format=%ar|%cr|%ah|%ch"]);
    repo.same("UTC", &["-c", "log.date=relative", "log", "-2"]);
    repo.same("UTC", &["-c", "log.date=relative", "reflog"]);
    for bad in ["normal", "", "format", "local-local"] {
        let option = format!("--date={bad}");
        let config = format!("log.date={bad}");
        assert_eq!(repo.same("UTC", &["log", &option]).0, 128);
        assert_eq!(repo.same("UTC", &["-c", &config, "log"]).0, 128);
    }
}

#[test]
fn reflogs_are_shown_as_git_shows_them() {
    let Some(repo) = Repo::new() else { return };
    for args in [
        &["reflog"][..],
        &["reflog", "show", "main", "side"],
        &["reflog", "refs/heads/main", "-2"],
        &["reflog", "--all"],
        &["reflog", "--branches"],
        &["reflog", "main@{2}"],
        &["reflog", "main@{3.days.ago}"],
        &["reflog", "@{1}"],
        &["reflog", "--date=iso", "main@{1}", "side"],
        &["reflog", "--grep-reflog=reset"],
        &["reflog", "--since=2.days.ago", "--no-abbrev-commit"],
        &["reflog", "--stat", "-2", "--skip=1"],
        &["reflog", "--", "f"],
        &["reflog", "v"],
        &["log", "-g"],
        &["log", "-g", "--format=%gd|%gD|%gs|%gn|%ge|%gx"],
        &["log", "-g", "--format=raw", "side"],
        &["log", "-1", "--format=[%gd%gs]"],
        &["rev-list", "-g", "main"],
        &["rev-list", "-g", "--format=%gd", "main"],
        &["whatchanged", "-g", "-2"],
    ] {
        assert_eq!(repo.same("UTC", args).0, 0, "{args:?}");
    }
    for args in [
        &["reflog", "main@{99}"][..],
        &["log", "-g", "--reverse"],
        &["log", "-g", "--graph"],
        &["log", "-g", "main..side"],
        &["log", "--grep-reflog=x"],
    ] {
        assert_eq!(repo.same("UTC", args).0, 128, "{args:?}");
    }
}
