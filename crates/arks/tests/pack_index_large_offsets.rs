//! `git index-pack --index-version=2,<limit>` puts every offset above `<limit>` into the
//! 8-byte table of the index, however small it is. arks finds the objects there. `gc` makes
//! the same pack again and gives it its own index, in the place of read-only files that
//! another program may have open.

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn run(program: &str, cwd: &Path, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let args = [
        "cat-file",
        "--batch-all-objects",
        "--batch-check=%(objectname)",
    ];
    run("git", dir, &args).lines().map(Into::into).collect()
}

#[test]
fn small_offsets_in_the_8_byte_table_are_read_and_gc_keeps_the_objects() {
    let arks = env!("CARGO_BIN_EXE_arks");
    for (limit, open) in [(12, false), (12, true), (600, false), (600, true)] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        run("git", dir, &["init", "-q", "-b", "main"]);
        for n in 1..6 {
            let text: String = (n..40).map(|line| format!("{line}\n")).collect();
            std::fs::write(dir.join("file"), text).unwrap();
            run("git", dir, &["add", "file"]);
            run("git", dir, &["commit", "-qm", "change"]);
        }
        run("git", dir, &["repack", "-adq"]);
        let pack = std::fs::read_dir(dir.join(".git/objects/pack"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "pack"))
            .unwrap();
        for beside in ["idx", "rev"] {
            let _ = std::fs::remove_file(pack.with_extension(beside));
        }
        let version = format!("--index-version=2,{limit}");
        run(
            "git",
            dir,
            &["index-pack", &version, pack.to_str().unwrap()],
        );
        let before = names(dir);
        assert_eq!(before.len(), 15);
        for name in &before {
            for what in ["-t", "-p"] {
                let args = ["cat-file", what, name];
                assert_eq!(run(arks, dir, &args), run("git", dir, &args), "{limit}");
            }
        }
        let held = open
            .then(|| ["pack", "idx"].map(|e| std::fs::File::open(pack.with_extension(e)).unwrap()));
        run(arks, dir, &["gc", "--prune=now"]);
        drop(held);
        assert_eq!(names(dir), before, "{limit}, open: {open}");
        run("git", dir, &["fsck", "--full", "--strict"]);
        for name in &before {
            let args = ["cat-file", "-p", name];
            assert_eq!(run(arks, dir, &args), run("git", dir, &args), "{limit}");
        }
    }
}
