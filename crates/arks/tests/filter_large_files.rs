//! `filter.<name>.smudge` and `.clean` on files larger than the pipes between
//! arks and the filter, and filters that fail.
//!
//! Git behaviour: gitattributes(5), "filter"
//! <https://git-scm.com/docs/gitattributes#_filter>.
#![cfg(unix)]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Larger than two full pipes and the buffers of the filter.
const LARGE: usize = 2 * 1024 * 1024;

/// Exit status, stdout and stderr. A command that hangs is ended and fails
/// the test, so that it does not block the whole run.
fn run(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arks");
    let read = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    let end = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > end {
            let _ = child.kill();
            panic!("{args:?} did not end within 60 seconds");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    (
        status.code(),
        stdout.join().unwrap(),
        stderr.join().unwrap(),
    )
}

fn ok(root: &Path, args: &[&str]) -> String {
    let (code, stdout, stderr) = run(root, args);
    assert_eq!(code, Some(0), "{args:?}: {stderr}");
    stdout
}

/// `a.txt` with `text`, committed before `*.txt` got a filter.
fn repo(text: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    ok(&root, &["init", "-q", "-b", "main"]);
    ok(&root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join(".gitattributes"), "*.txt filter=f\n").unwrap();
    fs::write(root.join("a.txt"), text).unwrap();
    ok(&root, &["add", "."]);
    ok(&root, &["commit", "-qm", "one"]);
    (dir, root)
}

fn large(line: &str) -> String {
    line.repeat(LARGE / line.len())
}

#[test]
fn a_large_file_passes_the_smudge_filter() {
    let (dir, root) = repo(&large("some text\n"));
    ok(&root, &["config", "filter.f.smudge", "tr a-z A-Z"]);
    fs::remove_file(root.join("a.txt")).unwrap();
    ok(&root, &["restore", "a.txt"]);
    let want = large("SOME TEXT\n");
    assert!(fs::read_to_string(root.join("a.txt")).unwrap() == want);

    let filter = "filter.f.smudge=tr a-z A-Z";
    ok(dir.path(), &["clone", "-q", "-c", filter, "r", "copy"]);
    assert!(fs::read_to_string(dir.path().join("copy/a.txt")).unwrap() == want);
}

#[test]
fn a_large_file_passes_the_clean_filter() {
    let (_dir, root) = repo("x\n");
    ok(&root, &["config", "filter.f.clean", "tr A-Z a-z"]);
    fs::write(root.join("b.txt"), large("SOME TEXT\n")).unwrap();
    ok(&root, &["add", "b.txt"]);
    assert!(ok(&root, &["show", ":b.txt"]) == large("some text\n"));
}

/// The exit status decides, not whether the filter read everything. A pipe
/// that the filter closed must not end arks either.
#[test]
fn arks_goes_on_when_a_filter_stops_reading_early() {
    let (_dir, root) = repo(&large("some text\n"));
    ok(&root, &["config", "filter.f.smudge", "head -c 4"]);
    ok(&root, &["config", "filter.f.clean", "head -c 4"]);
    fs::remove_file(root.join("a.txt")).unwrap();
    ok(&root, &["restore", "a.txt"]);
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "some");
    fs::write(root.join("b.txt"), large("other text\n")).unwrap();
    ok(&root, &["add", "b.txt"]);
    assert_eq!(ok(&root, &["show", ":b.txt"]), "othe");
}

/// A filter may close its output and go on reading, and may leave a program
/// behind that holds the output for a while.
#[test]
fn a_filter_may_close_its_output_before_its_input() {
    let (dir, root) = repo("x\n");
    let script = |name: &str, text: &str| {
        fs::write(dir.path().join(name), text).unwrap();
        format!("sh {}", dir.path().join(name).display())
    };
    fs::write(root.join("b.txt"), large("other text\n")).unwrap();
    for (name, text, want) in [
        (
            "early.sh",
            "printf x; exec >&-; cat >/dev/null\n",
            "x".to_string(),
        ),
        ("back.sh", "sleep 1 & cat\n", large("other text\n")),
    ] {
        ok(&root, &["config", "filter.f.clean", &script(name, text)]);
        ok(&root, &["add", "b.txt"]);
        assert!(ok(&root, &["show", ":b.txt"]) == want, "{name}");
        ok(&root, &["rm", "-q", "-f", "--cached", "b.txt"]);
    }
}

#[test]
fn a_failing_smudge_filter_leaves_the_content_unless_it_is_required() {
    let (dir, root) = repo("hello\n");
    let script = |name: &str, text: &str| {
        fs::write(dir.path().join(name), text).unwrap();
        format!("sh {}", dir.path().join(name).display())
    };
    let failing = [
        script("exit.sh", "cat >/dev/null; echo partial; exit 3\n"),
        script("kill.sh", "cat >/dev/null; kill -9 $$\n"),
        "no-such-program".to_string(),
    ];
    let file = root.join("a.txt");
    for cmd in &failing {
        ok(&root, &["config", "filter.f.smudge", cmd]);
        ok(&root, &["config", "filter.f.required", "false"]);
        let _ = fs::remove_file(&file);
        let (code, _, stderr) = run(&root, &["restore", "a.txt"]);
        assert_eq!(code, Some(0), "{cmd}: {stderr}");
        assert!(stderr.contains("external filter"), "{cmd}: {stderr}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "hello\n", "{cmd}");

        ok(&root, &["config", "filter.f.required", "true"]);
        fs::remove_file(&file).unwrap();
        let (code, _, stderr) = run(&root, &["restore", "a.txt"]);
        assert_ne!(code, Some(0), "{cmd}");
        assert!(
            stderr.contains("a.txt: smudge filter f failed"),
            "{cmd}: {stderr}"
        );
        assert!(!file.exists(), "{cmd}");
    }

    // No output is a result like any other.
    ok(&root, &["config", "filter.f.smudge", "true"]);
    ok(&root, &["restore", "a.txt"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "");
}

/// Not yet as in Git, which reports the failure and adds the unfiltered file.
#[test]
fn a_failing_clean_filter_stops_add() {
    let (_dir, root) = repo("hello\n");
    fs::write(root.join("b.txt"), "other\n").unwrap();
    for cmd in ["false", "no-such-program"] {
        ok(&root, &["config", "filter.f.clean", cmd]);
        let (code, _, stderr) = run(&root, &["add", "b.txt"]);
        assert_eq!(code, Some(1), "{cmd}: {stderr}");
        assert!(stderr.contains("clean"), "{cmd}: {stderr}");
        assert_eq!(ok(&root, &["ls-files", "b.txt"]), "", "{cmd}");
    }
}
