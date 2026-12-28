//! Two `config` commands at the same time (#1015): each takes the lock before it reads the
//! file, so an exit of 0 means that the value is there and stays there.

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Barrier;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn arks(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("none"))
        .env("ARKS_PERSONALITY", "git")
        .output()
        .unwrap()
}

#[test]
fn two_config_commands_at_the_same_time_lose_no_value() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    assert!(arks(root, &["init", "-q"]).status.success());
    for round in 0..40 {
        let start = Barrier::new(2);
        let keys = [format!("probe.a{round}"), format!("probe.b{round}")];
        std::thread::scope(|scope| {
            for key in &keys {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    // The other command has the file. How a system says so differs, so every
                    // failure means "again"; the values below are what counts.
                    let begin = Instant::now();
                    loop {
                        let out = arks(root, &["config", key, "v"]);
                        if out.status.success() {
                            break;
                        }
                        let why = String::from_utf8_lossy(&out.stderr);
                        assert!(begin.elapsed() < Duration::from_secs(60), "{key}: {why}");
                    }
                });
            }
        });
        for key in &keys {
            let out = arks(root, &["config", "--get-all", key]);
            assert_eq!(String::from_utf8_lossy(&out.stdout), "v\n", "{key}");
        }
    }
    assert!(!root.join(".git/config.lock").exists());
}
