//! `update-index` compares the times of a file in whole seconds: an edit of the same size that
//! has only another fraction of a second is not seen, one of another second is.
//!
//! Git behaviour: git-update-index(1) <https://git-scm.com/docs/git-update-index>, measured with
//! git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

fn arks(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    (out.status.code(), said)
}

/// `a` with this content, last changed at a time long before that of the index.
fn write(dir: &Path, content: &str, milliseconds: u64) {
    fs::write(dir.join("a"), content).unwrap();
    let file = fs::File::options().write(true).open(dir.join("a")).unwrap();
    let time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_000_000_000_000 + milliseconds);
    file.set_modified(time).unwrap();
}

#[test]
fn a_fraction_of_a_second_is_no_change() {
    let refresh: &[&str] = &["update-index", "--refresh"];
    let really: &[&str] = &["update-index", "--really-refresh"];
    let named: &[&str] = &["update-index", "a"];
    // The command, the time of the edit, and what is left: status, words, mark and staged edit.
    let rows = [
        (refresh, 750, 0, "", "h", false),
        (really, 750, 0, "", "h", false),
        (really, 5_250, 1, "a: needs update\n", "H", false),
        (named, 750, 0, "", "H", false),
        (named, 5_250, 0, "", "H", true),
    ];
    for (args, milliseconds, status, words, mark, is_staged) in rows {
        let what = format!("{args:?}, {milliseconds}");
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert_eq!(arks(dir, &["init", "-q"]).0, Some(0));
        // The time of the last change of the file record cannot be set.
        assert_eq!(
            arks(dir, &["config", "core.trustctime", "false"]).0,
            Some(0)
        );
        write(dir, "1\n", 250);
        assert_eq!(arks(dir, &["add", "a"]).0, Some(0));
        if args != named {
            arks(dir, &["update-index", "--assume-unchanged", "a"]);
        }
        let before = arks(dir, &["ls-files", "-s"]).1;
        write(dir, "2\n", milliseconds);
        assert_eq!(arks(dir, args), (Some(status), words.to_string()), "{what}");
        assert_eq!(
            arks(dir, &["ls-files", "-v"]).1,
            format!("{mark} a\n"),
            "{what}"
        );
        assert_eq!(
            arks(dir, &["ls-files", "-s"]).1 != before,
            is_staged,
            "{what}"
        );
    }
}
