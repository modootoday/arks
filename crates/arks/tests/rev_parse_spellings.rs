//! gitrevisions spellings resolved by the shared resolver (#973):
//! `:/<text>`, `<rev>^{/<text>}`, `<refname>@{<date>}` and the `<refname>`
//! lookup order, in `rev-parse`, `show`, `log` and `diff` alike.
//!
//! Every test asserts fixed expectations; `matches_stock_git` additionally
//! compares with stock `git` on the same repository when one is installed
//! and skips cleanly when not.
//! Cite: <https://git-scm.com/docs/gitrevisions#_specifying_revisions>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const T1: &str = "2026-01-01T00:00:00Z";
const T2: &str = "2026-06-01T00:00:00Z";

fn with_env(mut cmd: Command, cwd: &Path, date: Option<&str>) -> Output {
    cmd.current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Rev Tester")
        .env("GIT_AUTHOR_EMAIL", "rev@example.com")
        .env("GIT_COMMITTER_NAME", "Rev Tester")
        .env("GIT_COMMITTER_EMAIL", "rev@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("TZ", "UTC")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_AUTHOR_DATE")
        .env_remove("GIT_COMMITTER_DATE");
    if let Some(date) = date {
        cmd.env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
    }
    cmd.output().expect("spawn")
}

fn arks(cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args);
    with_env(cmd, cwd, None)
}

fn git(cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new("git");
    cmd.args(args);
    with_env(cmd, cwd, None)
}

fn ok_at(cwd: &Path, date: Option<&str>, args: &[&str]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args);
    let out = with_env(cmd, cwd, date);
    assert!(
        out.status.success(),
        "arks {args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    ok_at(cwd, None, args)
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

/// Commits of the fixture, by role.
struct Fixture {
    dir: TempDir,
    /// `feat: init`, 2026-01-01, root of `main` and `side`.
    init: String,
    /// `fix: two` with a body, 2026-06-01, on `main`.
    two: String,
    /// `fix: side work (x)`, 2026-06-01, tip of `side`, tagged `v1`.
    side: String,
    /// `docs: latest`, committed now, tip of `main` and `HEAD`.
    latest: String,
}

fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let commit = |date: Option<&str>, file: &str, body: &str, msg: &[&str]| {
        if let Some(parent) = root.join(file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(root.join(file), body).unwrap();
        ok(root, &["add", file]);
        let mut args = vec!["commit", "-q"];
        for paragraph in msg {
            args.extend(["-m", paragraph]);
        }
        ok_at(root, date, &args);
        ok(root, &["rev-parse", "HEAD"])
    };

    ok(root, &["init", "-q", "-b", "main", "."]);
    let init = commit(Some(T1), "src/a.txt", "a\n", &["feat: init"]);
    ok(root, &["branch", "side"]);
    let two = commit(
        Some(T2),
        "src/a.txt",
        "a\nb\n",
        &["fix: two", "body line with nasty bug"],
    );
    ok_at(root, Some(T2), &["checkout", "-q", "side"]);
    let side = commit(Some(T2), "c.txt", "c\n", &["fix: side work (x)"]);
    ok_at(root, Some(T2), &["tag", "-a", "v1", "-m", "tag one"]);
    ok_at(root, Some(T2), &["checkout", "-q", "main"]);
    let latest = commit(None, "d.txt", "d\n", &["docs: latest"]);

    ok(root, &["update-ref", "refs/remotes/origin/main", &two]);
    ok(
        root,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    // A tag and a branch of one name: the tag is found first.
    ok(root, &["branch", "dup", &init]);
    ok(root, &["tag", "dup", &two]);

    Fixture {
        dir,
        init,
        two,
        side,
        latest,
    }
}

impl Fixture {
    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn rev(&self, spelling: &str) -> String {
        ok(self.root(), &["rev-parse", spelling])
    }

    fn unresolved(&self, spelling: &str) {
        let out = arks(self.root(), &["rev-parse", "--verify", "-q", spelling]);
        assert!(
            !out.status.success(),
            "{spelling} must not resolve, got {}",
            stdout(&out)
        );
    }
}

#[test]
fn message_search_from_any_ref() {
    let f = fixture();
    assert_eq!(f.rev(":/nasty"), f.two, "body text is searched");
    assert_eq!(f.rev(":/fix: two"), f.two, "text runs to the end");
    assert_eq!(f.rev(":/side work"), f.side, "reachable from another ref");
    assert_eq!(f.rev(":/^docs"), f.latest);
    assert_eq!(f.rev(":/feat"), f.init);
    assert_eq!(f.rev(":/two..body"), f.two, "`.` crosses the blank line");
    assert_eq!(f.rev(":/si+de wo{1,2}rk|zzz"), f.side, "extended syntax");
    assert_eq!(f.rev(":/!-fix|docs"), f.init, "negative form");
    f.unresolved(":/^body");
    f.unresolved(":/two$");
    f.unresolved(":/FIX");
    f.unresolved(":/!!nope");
    f.unresolved(":/!reserved");
    f.unresolved(":/nomatch-zzz");
}

#[test]
fn message_search_from_one_revision() {
    let f = fixture();
    assert_eq!(f.rev("HEAD^{/init}"), f.init);
    assert_eq!(f.rev("HEAD^{/fix}"), f.two, "side is not reachable");
    assert_eq!(f.rev("side^{/fix}"), f.side);
    assert_eq!(f.rev("v1^{/init}"), f.init, "tag peels to its commit");
    assert_eq!(f.rev("HEAD^{/}"), f.latest, "empty text is the commit");
    assert_eq!(f.rev("HEAD^{/!-docs}"), f.two);
    assert_eq!(f.rev("HEAD^{/fix}~1"), f.init);
    assert_eq!(f.rev("HEAD^{/docs}^{/init}"), f.init);
    assert_eq!(
        f.rev("HEAD^{/fix}^{tree}"),
        f.rev(&format!("{}^{{tree}}", f.two))
    );
    assert_eq!(
        f.rev("HEAD^{/fix: two}:src/a.txt"),
        f.rev(&format!("{}:src/a.txt", f.two)),
        "a colon inside the braces is text"
    );
    f.unresolved("HEAD^{/nomatch-zzz}");
    f.unresolved("HEAD^{/side work}");
    f.unresolved("HEAD^{/a}b}");
}

#[test]
fn reflog_by_date() {
    let f = fixture();
    assert_eq!(f.rev("main@{now}"), f.latest);
    assert_eq!(f.rev("HEAD@{now}"), f.latest);
    assert_eq!(f.rev("@{now}"), f.latest);
    assert_eq!(f.rev("main@{yesterday}"), f.two);
    assert_eq!(f.rev("main@{2 days ago}"), f.two);
    assert_eq!(f.rev("main@{2.days.ago}"), f.two);
    assert_eq!(f.rev("heads/main@{yesterday}"), f.two);
    assert_eq!(f.rev("main@{2026-03-01 00:00:00 +0000}"), f.init);
    assert_eq!(f.rev("main@{2026-03-01T00:00:00Z}"), f.init);
    assert_eq!(f.rev("main@{2026-06-01 00:00:00 +0000}"), f.two);
    assert_eq!(f.rev("main@{1767225600}"), f.init, "Unix timestamp");
    assert_eq!(f.rev("main@{yesterday}~1"), f.init);
    // Entry indexes keep their meaning.
    assert_eq!(f.rev("main@{0}"), f.latest);
    assert_eq!(f.rev("main@{1}"), f.two);
    f.unresolved("main@{garbage-zzz}");
    f.unresolved("nosuch@{now}");
}

#[test]
fn date_before_the_first_entry_warns_and_uses_the_oldest() {
    let f = fixture();
    for (spelling, shown) in [
        ("main@{2025-01-01 00:00:00 +0000}", "main"),
        ("@{2025-01-01 00:00:00 +0000}", "main"),
        ("heads/main@{2025-01-01 00:00:00 +0000}", "heads/main"),
    ] {
        let out = arks(f.root(), &["rev-parse", spelling]);
        assert!(out.status.success(), "{spelling}: {}", stderr(&out));
        assert_eq!(stdout(&out), f.init, "{spelling}");
        assert_eq!(
            stderr(&out),
            format!("warning: log for '{shown}' only goes back to Thu, 1 Jan 2026 00:00:00 +0000"),
            "{spelling}"
        );
    }
    // `--verify --quiet` resolves the same value without the diagnostic.
    let quiet = arks(
        f.root(),
        &[
            "rev-parse",
            "--verify",
            "-q",
            "main@{2025-01-01 00:00:00 +0000}",
        ],
    );
    assert_eq!(stdout(&quiet), f.init);
    assert_eq!(stderr(&quiet), "");
}

#[test]
fn refname_lookup_order() {
    let f = fixture();
    assert_eq!(f.rev("heads/side"), f.side);
    assert_eq!(f.rev("heads/main"), f.latest);
    assert_eq!(f.rev("remotes/origin/main"), f.two);
    assert_eq!(f.rev("origin/main"), f.two);
    assert_eq!(f.rev("origin"), f.two, "refs/remotes/origin/HEAD");
    assert_eq!(f.rev("tags/v1^{}"), f.side);
    assert_eq!(f.rev("dup"), f.two, "refs/tags before refs/heads");
    assert_eq!(f.rev("heads/dup"), f.init);
    assert_eq!(f.rev("tags/dup"), f.two);
    f.unresolved("heads/nosuch");
}

#[test]
fn spellings_reach_show_log_and_diff() {
    let f = fixture();
    let root = f.root();
    assert_eq!(
        ok(root, &["show", ":/nasty", "--no-patch", "--format=%s"]),
        "fix: two"
    );
    assert_eq!(
        ok(root, &["log", "-1", "--format=%s", "heads/side"]),
        "fix: side work (x)"
    );
    assert_eq!(
        ok(root, &["log", "-1", "--format=%s", "HEAD^{/init}"]),
        "feat: init"
    );
    assert_eq!(
        ok(root, &["show", "--no-patch", "--format=%s", "main@{now}"]),
        "docs: latest"
    );
    assert_eq!(
        ok(root, &["log", "--format=%s", ":/feat..heads/side"]),
        "fix: side work (x)"
    );
    assert_eq!(ok(root, &["cat-file", "-t", "HEAD^{/init}"]), "commit");
    let stat = ok(root, &["diff", "--stat", "HEAD^{/init}", ":/nasty"]);
    assert!(stat.contains("src/a.txt"), "{stat}");
}

#[test]
fn earlier_spellings_keep_resolving() {
    let f = fixture();
    assert_eq!(f.rev("@"), f.latest);
    assert_eq!(f.rev("HEAD~1"), f.two);
    assert_eq!(f.rev("HEAD^"), f.two);
    assert_eq!(f.rev("side~1^0"), f.init);
    assert_eq!(f.rev("main^{commit}"), f.latest);
    assert_eq!(f.rev("refs/heads/side"), f.side);
    assert_eq!(f.rev("@{-1}"), f.side);
    assert_eq!(f.rev("v1^{}"), f.side);
    assert_ne!(f.rev("v1"), f.side, "annotated tag object");
    assert_eq!(f.rev(&f.two[..12]), f.two, "abbreviated id");
    let blob = f.rev("HEAD:src/a.txt");
    assert_eq!(f.rev(":src/a.txt"), blob);
    assert_eq!(f.rev(":0:src/a.txt"), blob);
    assert_eq!(ok(f.root(), &["cat-file", "-t", "HEAD:./src"]), "tree");
    let range = f.rev("main...side");
    assert!(
        range.contains(&f.side) && range.contains(&f.latest),
        "{range}"
    );
    f.unresolved("nosuch");
}

/// Spellings compared with stock Git: same stdout and same success.
const ORACLE: &[&str] = &[
    // :/<text>
    ":/fix",
    ":/fix: two",
    ":/nasty",
    ":/^fix",
    ":/^docs",
    ":/^body",
    ":/two$",
    ":/two..body",
    ":/!-fix",
    ":/!-fix|docs",
    ":/!!nope",
    ":/!reserved",
    ":/f.x",
    ":/fi*x: t",
    ":/fi+x: t",
    ":/side|zzz",
    ":/f(i)x: two",
    ":/\\(x\\)",
    ":/wo{1,2}rk",
    ":/FIX",
    ":/nomatch-zzz",
    // <rev>^{/<text>}
    "HEAD^{/init}",
    "HEAD^{/fix}",
    "side^{/fix}",
    "v1^{/init}",
    "side^{/init}^{tree}",
    "HEAD^{/fix}~1",
    "HEAD^{/docs}^{/init}",
    "HEAD^{/fix: two}:src/a.txt",
    "HEAD^{/}",
    "HEAD^{/!-docs}",
    "HEAD^{/nomatch-zzz}",
    "HEAD^{/a}b}",
    // <refname>@{<date>}
    "HEAD@{now}",
    "main@{now}",
    "@{now}",
    "@@{now}",
    "main@{yesterday}",
    "main@{2 days ago}",
    "main@{2.days.ago}",
    "main@{1.minute.ago}",
    "heads/main@{yesterday}",
    "side@{now}",
    "main@{2026-03-01 00:00:00 +0000}",
    "main@{2026-03-01T00:00:00Z}",
    "main@{2026-06-01 00:00:00 +0000}",
    "main@{2025-01-01 00:00:00 +0000}",
    "main@{2099-01-01 00:00:00 +0000}",
    "main@{1767225600}",
    "main@{yesterday}~1",
    "main@{garbage-zzz}",
    "nosuch@{now}",
    // <refname> lookup order
    "heads/side",
    "heads/main",
    "tags/v1",
    "remotes/origin/main",
    "origin",
    "origin/main",
    "dup",
    "heads/dup",
    "tags/dup",
    "heads/nosuch",
    // Spellings that resolved before this change.
    "refs/heads/side",
    "main@{0}",
    "main@{1}",
    "HEAD@{1}",
    "@{-1}",
    "side~1^0",
    "main^{commit}",
    "main^{tree}",
    ":src/a.txt",
    ":0:src/a.txt",
    "HEAD:./src",
    "HEAD:src/a.txt",
    "@",
    "HEAD~1",
    "HEAD^",
    "main...side",
    "v1",
    "v1^{}",
    "v1^{tag}",
    "nosuch",
];

#[test]
fn matches_stock_git() {
    let has_git = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_git {
        eprintln!("skip: stock git not available");
        return;
    }
    let f = fixture();
    let root = f.root();
    let mut diffs = Vec::new();
    for spelling in ORACLE {
        let theirs = git(root, &["rev-parse", spelling]);
        let ours = arks(root, &["rev-parse", spelling]);
        if stdout(&theirs) != stdout(&ours) || theirs.status.success() != ours.status.success() {
            diffs.push(format!(
                "{spelling}: git={:?} ({:?}) arks={:?} ({:?})",
                stdout(&theirs),
                theirs.status.code(),
                stdout(&ours),
                ours.status.code()
            ));
        }
    }
    assert!(diffs.is_empty(), "differs from git:\n{}", diffs.join("\n"));

    // The before-first-entry diagnostic, byte for byte.
    for spelling in [
        "main@{2025-01-01 00:00:00 +0000}",
        "@{2025-01-01 00:00:00 +0000}",
        "heads/main@{2025-01-01 00:00:00 +0000}",
        "HEAD@{2025-01-01 00:00:00 +0000}",
    ] {
        let theirs = git(root, &["rev-parse", spelling]);
        let ours = arks(root, &["rev-parse", spelling]);
        assert_eq!(stderr(&theirs), stderr(&ours), "{spelling}");
        assert_eq!(theirs.status.code(), ours.status.code(), "{spelling}");
    }
}
