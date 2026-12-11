//! End-to-end CLI tests: files a lane cannot carry are named, not left out
//! silently (#987).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Paths a lane cannot carry).
//!
//! The file names used here (tab, newline, backslash) cannot exist on Windows,
//! so the end-to-end test is Unix-only.

#[test]
fn message_names_the_paths_and_is_absent_without_any() {
    assert!(arks_kinetic::unsupported_paths_message(&[]).is_none());
    let msg =
        arks_kinetic::unsupported_paths_message(&["odd/tab\tdir/t.txt".into(), "odd/b\\s".into()])
            .expect("message");
    assert!(
        msg.starts_with("2 path(s) cannot be carried by a lane"),
        "{msg}"
    );
    assert!(msg.contains(r#""odd/tab\tdir/t.txt""#), "{msg}");
    assert!(msg.contains(r#""odd/b\\s""#), "{msg}");
}

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::path::Path;
    use std::process::{Command, Output};
    use tempfile::TempDir;

    fn run_arks(cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_arks"))
            .args(args)
            .current_dir(cwd)
            .env("GIT_AUTHOR_NAME", "Path Tester")
            .env("GIT_AUTHOR_EMAIL", "path@example.com")
            .env("GIT_COMMITTER_NAME", "Path Tester")
            .env("GIT_COMMITTER_EMAIL", "path@example.com")
            .env("ARKS_ACTOR", "path-tester")
            .env("ARKS_PERSONALITY", "arks")
            .output()
            .expect("spawn arks")
    }

    fn ok(out: &Output, ctx: &str) -> String {
        assert!(
            out.status.success(),
            "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    #[test]
    fn lane_status_and_commit_name_files_they_leave_out() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("ws");
        fs::create_dir_all(root.join("pkg-a")).unwrap();
        ok(&run_arks(&root, &["init", "-b", "main"]), "init");
        fs::write(root.join("pkg-a/x"), "1\n2\n3\n").unwrap();
        fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
        ok(&run_arks(&root, &["add", "pkg-a/x", ".gitignore"]), "add");
        ok(&run_arks(&root, &["commit", "-m", "init"]), "commit");
        ok(&run_arks(&root, &["kinetic", "enable"]), "enable");
        ok(&run_arks(&root, &["lane", "create", "la"]), "lane create");
        ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", "odd", "--lane", "la", "--holder", "a", "--ttl",
                    "600",
                ],
            ),
            "lease",
        );

        fs::create_dir_all(root.join("odd/tab\tdir")).unwrap();
        fs::create_dir_all(root.join("ignored")).unwrap();
        fs::write(root.join("odd/plain.txt"), "1\n").unwrap();
        fs::write(root.join("odd/tab\tdir/t.txt"), "2\n").unwrap();
        fs::write(root.join("odd/back\\slash.txt"), "3\n").unwrap();
        fs::write(root.join("odd/nl\nname.txt"), "4\n").unwrap();
        fs::write(root.join("ignored/back\\slash.txt"), "5\n").unwrap();

        let status = ok(&run_arks(&root, &["lane", "status", "la"]), "lane status");
        assert!(
            status.contains("3 path(s) cannot be carried by a lane"),
            "{status}"
        );
        for needle in [
            r#"odd/tab\tdir/t.txt"#,
            r#"odd/back\\slash.txt"#,
            r#"odd/nl\nname.txt"#,
        ] {
            assert!(status.contains(needle), "missing {needle} in:\n{status}");
        }
        assert!(
            !status.contains("ignored/"),
            "ignored files are not reported:\n{status}"
        );

        let json: serde_json::Value =
            serde_json::from_slice(&run_arks(&root, &["lane", "status", "la", "--json"]).stdout)
                .unwrap();
        assert_eq!(
            json["unsupported_paths"].as_array().unwrap().len(),
            3,
            "{json}"
        );

        let commit = ok(
            &run_arks(&root, &["lane", "commit", "la", "-m", "la: odd names"]),
            "lane commit",
        );
        assert!(
            commit.contains("3 path(s) cannot be carried by a lane"),
            "{commit}"
        );
        let tree = ok(
            &run_arks(
                &root,
                &[
                    "ls-tree",
                    "-r",
                    "--name-only",
                    "refs/arks/lanes/la",
                    "--",
                    "odd",
                ],
            ),
            "ls-tree",
        );
        assert_eq!(tree.trim(), "odd/plain.txt");
        assert!(
            root.join("odd/back\\slash.txt").is_file(),
            "the file stays on disk"
        );
    }
}
