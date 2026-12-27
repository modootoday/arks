//! `worktree prune`, `worktree list` and `gc` look at the age of the record of a missing
//! worktree.
//!
//! Git behaviour: <https://git-scm.com/docs/git-worktree> (`--expire`),
//! <https://git-scm.com/docs/git-gc> (`gc.worktreePruneExpire`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// Exit code, output, messages.
fn run(cwd: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", cwd.join("no-such-file"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .output()
        .expect("spawn arks");
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).trim_end().to_string();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, text, message) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {message}");
    text
}

struct Repo {
    _dir: TempDir,
    main: PathBuf,
}

impl Repo {
    /// The worktree `w` is missing, `v` is there. `days`: the age of the index of `w`.
    fn new(days: u64) -> Self {
        let dir = TempDir::new().unwrap();
        let main = dir.path().join("main");
        fs::create_dir(&main).unwrap();
        ok(&main, &["init", "-q", "-b", "main"]);
        ok(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        ok(&main, &["worktree", "add", "-q", "--detach", "../w"]);
        ok(&main, &["worktree", "add", "-q", "--detach", "../v"]);
        fs::rename(dir.path().join("w"), dir.path().join("away")).unwrap();
        let repo = Self { _dir: dir, main };
        let index = repo.record("w").join("index");
        let index = fs::File::options().write(true).open(index).unwrap();
        let time = SystemTime::now() - Duration::from_secs(days * 86400 + 60);
        index.set_modified(time).unwrap();
        repo
    }

    fn record(&self, name: &str) -> PathBuf {
        self.main.join(".git/worktrees").join(name)
    }

    /// Whether the record of the missing worktree is still there. The other one always is.
    fn stays(&self) -> bool {
        assert!(self.record("v").is_dir());
        self.record("w").is_dir()
    }
}

const MISSING: &str = "Removing worktrees/w: gitdir file points to non-existent location";

#[test]
fn a_record_that_is_not_old_enough_stays() {
    for expire in ["2.days.ago", "2020-01-01", "never", "false"] {
        let repo = Repo::new(1);
        let expire = format!("--expire={expire}");
        let (code, out, err) = run(&repo.main, &["worktree", "prune", "-v", &expire]);
        assert_eq!((code, out + &err), (Some(0), String::new()), "{expire}");
        assert!(repo.stays(), "{expire}");
    }
    let repo = Repo::new(1);
    ok(&repo.main, &["worktree", "prune", "--no-expire"]);
    assert!(repo.stays());
    // The last one counts.
    let args = ["worktree", "prune", "--expire=now", "--expire=2.days.ago"];
    ok(&repo.main, &args);
    assert!(repo.stays());
}

#[test]
fn an_old_record_goes() {
    for expire in [None, Some("now"), Some("all"), Some("12.hours.ago")] {
        let repo = Repo::new(1);
        let expire = expire.map(|time| format!("--expire={time}"));
        let mut args = vec!["worktree", "prune", "-v"];
        args.extend(expire.as_deref());
        let (code, out, err) = run(&repo.main, &args);
        assert_eq!((code, out, err), (Some(0), String::new(), MISSING.into()));
        assert!(!repo.stays(), "{expire:?}");
    }
    // Only the index tells the age: without one the record is old.
    let repo = Repo::new(0);
    fs::remove_file(repo.record("w").join("index")).unwrap();
    ok(&repo.main, &["worktree", "prune", "--expire=2.days.ago"]);
    assert!(!repo.stays());
}

#[test]
fn a_time_that_is_none_is_refused() {
    for expire in ["nonsense", ""] {
        for command in ["prune", "list"] {
            let repo = Repo::new(400);
            let option = format!("--expire={expire}");
            let (code, _, err) = run(&repo.main, &["worktree", command, &option]);
            assert_eq!(code, Some(128), "{command} {expire}");
            assert_eq!(err, format!("fatal: malformed expiration date '{expire}'"));
            assert!(repo.stays(), "{command} {expire}");
        }
    }
}

#[test]
fn records_that_belong_to_no_worktree_go() {
    let repo = Repo::new(0);
    fs::remove_file(repo.record("w").join("gitdir")).unwrap();
    fs::create_dir(repo.record("empty")).unwrap();
    fs::write(repo.record("empty").join("gitdir"), "").unwrap();
    fs::write(repo.record("file"), "x").unwrap();
    // A second record of `v`, and one of the main worktree.
    let v = repo.record("v");
    for name in ["v2", "x"] {
        fs::create_dir(repo.record(name)).unwrap();
        fs::copy(v.join("index"), repo.record(name).join("index")).unwrap();
        fs::copy(v.join("gitdir"), repo.record(name).join("gitdir")).unwrap();
    }
    let main = repo.main.canonicalize().unwrap().display().to_string();
    let main = main.trim_start_matches(r"\\?\").replace('\\', "/");
    fs::write(repo.record("x").join("gitdir"), format!("{main}/.git\n")).unwrap();
    let told = "Removing worktrees/empty: invalid gitdir file\n\
                Removing worktrees/file: not a valid directory\n\
                Removing worktrees/w: gitdir file does not exist\n\
                Removing worktrees/v2: duplicate entry\n\
                Removing worktrees/x: duplicate entry";
    let args = ["worktree", "prune", "-n", "--expire=2.days.ago"];
    let (code, out, err) = run(&repo.main, &args);
    assert_eq!((code, out.as_str(), err.as_str()), (Some(0), "", told));
    assert!(repo.stays() && repo.record("file").is_file());
    let args = ["worktree", "prune", "-v", "--expire=2.days.ago"];
    assert_eq!(run(&repo.main, &args).2, told);
    assert!(!repo.stays());
    let left = fs::read_dir(repo.main.join(".git/worktrees")).unwrap();
    assert_eq!(left.count(), 1);
}

#[test]
fn a_locked_record_stays_and_the_last_one_takes_the_directory_along() {
    let repo = Repo::new(400);
    fs::write(repo.record("w").join("locked"), "").unwrap();
    ok(&repo.main, &["worktree", "prune"]);
    assert!(repo.stays());
    fs::remove_file(repo.record("w").join("locked")).unwrap();
    ok(&repo.main, &["worktree", "remove", "../v"]);
    ok(&repo.main, &["worktree", "prune"]);
    assert!(!repo.main.join(".git/worktrees").exists());
}

#[test]
fn list_names_what_prune_would_delete() {
    let repo = Repo::new(1);
    let marked = |args: &[&str]| {
        let text = ok(&repo.main, &[&["worktree", "list"], args].concat());
        let lines = text.lines().filter(|line| line.contains("prunable"));
        lines.map(str::to_string).collect::<Vec<_>>()
    };
    let short = marked(&[]);
    assert_eq!(short.len(), 1);
    assert!(short[0].ends_with("(detached HEAD) prunable"), "{short:?}");
    let why = "gitdir file points to non-existent location";
    assert_eq!(marked(&["-v"]), [format!("\tprunable: {why}")]);
    assert_eq!(marked(&["--porcelain"]), [format!("prunable {why}")]);
    assert_eq!(marked(&["--expire=2.days.ago"]), [""; 0]);
    assert_eq!(marked(&["--expire=12.hours.ago"]).len(), 1);
    fs::write(repo.record("w").join("locked"), "").unwrap();
    assert_eq!(marked(&["--porcelain"]), [""; 0]);
}

#[test]
fn gc_deletes_the_records_that_are_old() {
    for (days, value, stays) in [
        (80, None, true),
        (100, None, false),
        (100, Some("never"), true),
        (1, Some("now"), false),
        (1, Some("12.hours.ago"), false),
        (1, Some("2.days.ago"), true),
    ] {
        for command in [&["gc", "-q"][..], &["maintenance", "run", "--quiet"]] {
            let repo = Repo::new(days);
            if let Some(value) = value {
                let key = "gc.worktreePruneExpire";
                ok(&repo.main, &["config", key, value]);
            }
            ok(&repo.main, command);
            assert_eq!(repo.stays(), stays, "{days} days, {value:?}, {command:?}");
        }
    }
}

#[test]
fn gc_refuses_a_time_that_is_none() {
    for value in ["nonsense", "", "all", "false"] {
        let repo = Repo::new(400);
        let setting = format!("gc.worktreePruneExpire={value}");
        for command in [&["gc", "-q"][..], &["gc", "--auto"]] {
            let args = [&["-c", setting.as_str()], command].concat();
            let (code, _, err) = run(&repo.main, &args);
            let told = format!(
                "error: Invalid gc.worktreepruneexpire: '{value}'\n\
                 fatal: unable to parse 'gc.worktreepruneexpire' from command-line config"
            );
            assert_eq!((code, err), (Some(128), told));
            assert!(repo.stays());
        }
    }
    let repo = Repo::new(400);
    let args = ["config", "gc.worktreePruneExpire", "nonsense"];
    ok(&repo.main, &args);
    let (code, _, err) = run(&repo.main, &["gc", "-q"]);
    assert_eq!(code, Some(128));
    let place = "fatal: bad config variable 'gc.worktreepruneexpire' in file '.git/config'";
    assert!(err.contains(place), "{err}");
    assert!(repo.stays());
}
