//! Stock git does no maintenance in the background of the tests that this can disturb.
//!
//! git 2.56.1 goes on with `git maintenance run --auto --detach` after `commit` and others have
//! ended. It meets the next step of a test: `.git/objects/maintenance.lock` vanishes while a
//! repository is copied, and a half-made `.git/worktrees/<name>` is taken away.
//! Such tests give stock git `tests/stock-git.config` as its global configuration.

use std::path::Path;
use std::process::Command;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");

/// git ignores a global file that is missing, without a word: only this test notices it.
#[test]
fn stock_git_reads_that_maintenance_is_off() {
    assert!(
        Path::new(CONFIG).is_file(),
        "{CONFIG} is missing: put it back, git ignores a missing file silently"
    );
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("SKIP: no stock git");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(dir.path()).args(args);
        command.env("GIT_CONFIG_NOSYSTEM", "1");
        command.env("GIT_CONFIG_GLOBAL", CONFIG);
        command.output().unwrap()
    };
    assert!(git(&["init", "-q"]).status.success());
    let auto = git(&["config", "--type=bool", "maintenance.auto"]);
    assert_eq!(String::from_utf8_lossy(&auto.stdout), "false\n");
}
