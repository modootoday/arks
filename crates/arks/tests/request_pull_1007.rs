//! End-to-end CLI tests for `request-pull` (#1007): the diffstat detects
//! renames, and the range starts at the real merge base.
//!
//! Git behaviour: git-request-pull(1) <https://git-scm.com/docs/git-request-pull>
//! (the summary is `git diff -M --stat --summary <merge base> <head>`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Pull Tester")
        .env("GIT_AUTHOR_EMAIL", "pull@example.com")
        .env("GIT_COMMITTER_NAME", "Pull Tester")
        .env("GIT_COMMITTER_EMAIL", "pull@example.com")
        // One instant for every commit: dates cannot order the history.
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .env("ARKS_PERSONALITY", "git")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// `base` at the first commit; `main` renames `d/t.txt` to `d/u.txt` (with
/// an edit), deletes `gone`, adds `new.sh`, then edits `a`.
fn repo() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join("d")).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    out(&root, &["config", "core.autocrlf", "false"]);
    let lines = |n: u32| (1..=n).map(|i| format!("{i}\n")).collect::<String>();
    fs::write(root.join("a"), lines(20)).unwrap();
    fs::write(root.join("d/t.txt"), lines(30)).unwrap();
    fs::write(root.join("gone"), "x\n").unwrap();
    out(&root, &["add", "a", "d/t.txt", "gone"]);
    out(&root, &["commit", "-qm", "init"]);
    out(&root, &["branch", "base"]);
    out(&root, &["mv", "d/t.txt", "d/u.txt"]);
    fs::write(root.join("d/u.txt"), lines(30) + "more\n").unwrap();
    out(&root, &["rm", "-q", "gone"]);
    fs::write(root.join("new.sh"), "n\n").unwrap();
    out(&root, &["add", "d/u.txt", "new.sh"]);
    out(&root, &["commit", "-qm", "rename t to u"]);
    fs::write(root.join("a"), lines(20) + "z\n").unwrap();
    out(&root, &["commit", "-qam", "edit a"]);
    (dir, root)
}

/// What follows the rule line of the request.
fn summary(text: &str) -> String {
    let rule = "-".repeat(64);
    let at = text.rfind(&rule).expect("rule line");
    text[at + rule.len()..].trim_start_matches('\n').to_string()
}

#[test]
fn the_diffstat_detects_renames() {
    let (_dir, root) = repo();
    let text = out(&root, &["request-pull", "base", ".", "main"]);
    assert_eq!(
        summary(&text),
        "Pull Tester (2):\n      rename t to u\n      edit a\n\n \
         a                  | 1 +\n \
         d/{t.txt => u.txt} | 1 +\n \
         gone               | 1 -\n \
         new.sh             | 1 +\n \
         4 files changed, 3 insertions(+), 1 deletion(-)\n \
         rename d/{t.txt => u.txt} (94%)\n \
         delete mode 100644 gone\n \
         create mode 100644 new.sh\n"
    );

    // `diff.renames=false` does not switch it off: the command passes `-M`.
    out(&root, &["config", "diff.renames", "false"]);
    let text = out(&root, &["request-pull", "base", ".", "main"]);
    assert!(
        text.contains(" rename d/{t.txt => u.txt} (94%)\n"),
        "{text}"
    );
}

#[test]
fn the_range_starts_at_the_merge_base() {
    let (_dir, root) = repo();
    // Nothing to pull: no shortlog and no diffstat.
    assert_eq!(
        summary(&out(&root, &["request-pull", "main", ".", "main"])),
        ""
    );
    // One commit back: only the last commit.
    assert_eq!(
        summary(&out(&root, &["request-pull", "HEAD~1", ".", "main"])),
        "Pull Tester (1):\n      edit a\n\n a | 1 +\n 1 file changed, 1 insertion(+)\n"
    );
    // A start that has diverged: the range starts where the two met.
    out(&root, &["switch", "-q", "-c", "side", "base"]);
    fs::write(root.join("s"), "s\n").unwrap();
    out(&root, &["add", "s"]);
    out(&root, &["commit", "-qm", "side"]);
    let text = summary(&out(&root, &["request-pull", "side", ".", "main"]));
    assert!(
        text.starts_with("Pull Tester (2):\n      rename t to u\n      edit a\n"),
        "{text}"
    );
    assert!(
        text.contains(" 4 files changed, 3 insertions(+), 1 deletion(-)\n"),
        "{text}"
    );
}
