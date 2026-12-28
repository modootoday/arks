//! The header of a bundle names the object format.
//!
//! Git behaviour: <https://git-scm.com/docs/gitformat-bundle> (`object-format`),
//! <https://git-scm.com/docs/git-bundle> (`--version`).

use std::fs;
use std::path::Path;
use std::process::Command;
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
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).trim().to_string();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, text, message) = run(cwd, args);
    assert_eq!(code, Some(0), "{args:?}: {message}");
    text
}

/// A repository `r` with one file, and its commit.
fn repository(format: &str) -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let r = dir.path().join("r");
    let format = format!("--object-format={format}");
    ok(dir.path(), &["init", "-q", "-b", "main", &format, "r"]);
    fs::write(r.join("f"), "1\n").unwrap();
    ok(&r, &["add", "f"]);
    ok(&r, &["commit", "-q", "-m", "one"]);
    let head = ok(&r, &["rev-parse", "HEAD"]);
    (dir, head)
}

fn create(dir: &Path, options: &[&str]) -> (Option<i32>, String, String) {
    let args = [&["bundle", "create", "-q"], options, &["../b", "main"]].concat();
    run(&dir.join("r"), &args)
}

/// The lines of the header.
fn header(file: &Path) -> Vec<String> {
    let bytes = fs::read(file).unwrap();
    let end = bytes.windows(2).position(|two| two == b"\n\n").unwrap();
    let text = String::from_utf8(bytes[..end].to_vec()).unwrap();
    text.lines().map(str::to_string).collect()
}

#[test]
fn a_bundle_of_a_sha256_repository_says_so() {
    let (dir, head) = repository("sha256");
    let file = dir.path().join("b");
    let refs = format!("{head} refs/heads/main");
    let expected = ["# v3 git bundle", "@object-format=sha256", &refs];
    for options in [&[][..], &["--version=3"], &["--version=-1"]] {
        assert_eq!(create(dir.path(), options).0, Some(0));
        assert_eq!(header(&file), expected, "{options:?}");
    }
    let said = ok(&dir.path().join("r"), &["bundle", "verify", "../b"]);
    assert!(said.contains("hash algorithm: sha256"), "{said}");
    fs::remove_file(&file).unwrap();
    let (code, _, message) = create(dir.path(), &["--version=2"]);
    assert_eq!(code, Some(128));
    let expected = "fatal: cannot write bundle version 2 with algorithm sha256";
    assert_eq!(message, expected);
    assert!(!file.exists());
}

#[test]
fn a_bundle_of_a_sha1_repository_stays_as_it_is() {
    let (dir, head) = repository("sha1");
    assert_eq!(create(dir.path(), &[]).0, Some(0));
    let refs = format!("{head} refs/heads/main");
    let file = dir.path().join("b");
    assert_eq!(header(&file), ["# v2 git bundle", &refs]);
    assert_eq!(create(dir.path(), &["--version=3"]).0, Some(0));
    let expected = ["# v3 git bundle", "@object-format=sha1", &refs];
    assert_eq!(header(&file), expected);
}

#[test]
fn a_clone_of_a_sha256_bundle_is_a_sha256_repository() {
    let (dir, head) = repository("sha256");
    assert_eq!(create(dir.path(), &[]).0, Some(0));
    for (options, name) in [(&[][..], "c"), (&["--bare"], "d"), (&["--mirror"], "e")] {
        let args = [&["clone", "-q"], options, &["b", name]].concat();
        ok(dir.path(), &args);
        let clone = dir.path().join(name);
        let format = ok(&clone, &["config", "extensions.objectFormat"]);
        assert_eq!(format, "sha256", "{name}");
        assert_eq!(ok(&clone, &["rev-parse", "main"]), head, "{name}");
        ok(&clone, &["fsck", "--full"]);
    }
    // And so is a clone of the repository.
    ok(dir.path(), &["clone", "-q", "r", "g"]);
    for name in ["c", "g"] {
        let clone = dir.path().join(name);
        assert_eq!(fs::read_to_string(clone.join("f")).unwrap(), "1\n");
        assert_eq!(ok(&clone, &["status", "--short"]), "", "{name}");
        let format = ok(&clone, &["config", "extensions.objectFormat"]);
        assert_eq!(format, "sha256", "{name}");
    }
}

/// Older versions of arks wrote the header of SHA-1 for every repository.
#[test]
fn a_sha256_bundle_with_the_header_of_sha1_can_still_be_read() {
    let (dir, head) = repository("sha256");
    assert_eq!(create(dir.path(), &[]).0, Some(0));
    let file = dir.path().join("b");
    let bytes = fs::read(&file).unwrap();
    let rest = &bytes["# v3 git bundle\n@object-format=sha256\n".len()..];
    for start in [
        "# v2 git bundle\n",
        "# v3 git bundle\n@object-format=sha1\n",
    ] {
        fs::write(&file, [start.as_bytes(), rest].concat()).unwrap();
        ok(dir.path(), &["clone", "-q", "b", "c"]);
        let clone = dir.path().join("c");
        assert_eq!(ok(&clone, &["rev-parse", "main"]), head);
        fs::remove_dir_all(clone).unwrap();
    }
}

#[test]
fn an_unknown_line_of_the_header_is_refused() {
    let (dir, _) = repository("sha1");
    assert_eq!(create(dir.path(), &["--version=3"]).0, Some(0));
    let file = dir.path().join("b");
    let bytes = fs::read(&file).unwrap();
    let start = "# v3 git bundle\n";
    let rest = &bytes[start.len() + "@object-format=sha1\n".len()..];
    let unknown_format = "error: unrecognized bundle hash algorithm: sha512";
    let unknown_line = "error: unknown capability 'nonsense=1'";
    for (line, message) in [
        ("@object-format=sha512\n", unknown_format),
        ("@nonsense=1\n", unknown_line),
    ] {
        fs::write(&file, [start.as_bytes(), line.as_bytes(), rest].concat()).unwrap();
        for command in ["list-heads", "verify", "unbundle"] {
            let (code, _, said) = run(&dir.path().join("r"), &["bundle", command, "../b"]);
            assert_ne!(code, Some(0), "{command}");
            assert_eq!(said, message, "{command}");
        }
        let (code, _, said) = run(dir.path(), &["clone", "-q", "b", "c"]);
        assert_eq!((code, said.as_str()), (Some(128), message));
        assert!(!dir.path().join("c").exists());
    }
}
