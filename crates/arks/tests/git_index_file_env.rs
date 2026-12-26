//! `GIT_INDEX_FILE` names an alternate index (#928).
//!
//! Cite: <https://git-scm.com/docs/git#Documentation/git.txt-GITINDEXFILE>.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str], index: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Index Tester")
        .env("GIT_AUTHOR_EMAIL", "index@example.com")
        .env("GIT_COMMITTER_NAME", "Index Tester")
        .env("GIT_COMMITTER_EMAIL", "index@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_INDEX_FILE");
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    cmd.output().expect("spawn arks")
}

fn ok(cwd: &Path, args: &[&str], index: Option<&str>) -> String {
    let out = arks(cwd, args, index);
    assert!(
        out.status.success(),
        "arks {args:?} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace('\r', "")
}

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    ok(root, &["init", "-q", "."], None);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "a\n").unwrap();
    ok(root, &["add", "a.txt"], None);
    ok(root, &["commit", "-q", "-m", "base"], None);
    fs::write(root.join("b.txt"), "b\n").unwrap();
    dir
}

#[test]
fn staging_goes_to_the_named_index_and_leaves_the_default_alone() {
    let dir = repo();
    let root = dir.path();
    let alt = root.join(".git").join("alt-index");
    let alt_arg = alt.to_string_lossy().into_owned();
    let before = fs::read(root.join(".git").join("index")).unwrap();

    ok(root, &["add", "b.txt"], Some(&alt_arg));

    assert!(alt.is_file(), "the alternate index was not written");
    assert_eq!(ok(root, &["ls-files"], Some(&alt_arg)), "b.txt\n");
    assert_eq!(ok(root, &["ls-files"], None), "a.txt\n");
    assert_eq!(
        fs::read(root.join(".git").join("index")).unwrap(),
        before,
        "the default index changed"
    );
    assert!(!root.join(".git").join("alt-index.lock").exists());
}

#[test]
fn a_relative_name_is_resolved_against_the_work_tree_root() {
    let dir = repo();
    let root = dir.path();

    ok(&root.join("sub"), &["add", "../b.txt"], Some("rel-index"));

    assert!(root.join("rel-index").is_file());
    assert!(!root.join("sub").join("rel-index").exists());
    assert_eq!(ok(root, &["ls-files"], Some("rel-index")), "b.txt\n");
}

#[test]
fn an_empty_value_means_the_default_index() {
    let dir = repo();
    let root = dir.path();

    ok(root, &["add", "b.txt"], Some(""));

    assert_eq!(ok(root, &["ls-files"], None), "a.txt\nb.txt\n");
}

/// The state after `args` of a repository with a submodule `m`, whose recorded commit is not
/// the one that is checked out. All of it is read without the variable.
fn after_with_submodule(program: &str, args: &[&str], index: Option<&str>) -> Vec<String> {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("r");
    let run = |program: &str, cwd: &Path, args: &[&str], index: Option<&str>| {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .envs([
                ("GIT_AUTHOR_NAME", "t"),
                ("GIT_AUTHOR_EMAIL", "t@example.com"),
                ("GIT_AUTHOR_DATE", "1700000000 +0000"),
                ("GIT_COMMITTER_NAME", "t"),
                ("GIT_COMMITTER_EMAIL", "t@example.com"),
                ("GIT_COMMITTER_DATE", "1700000000 +0000"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                (
                    "GIT_CONFIG_GLOBAL",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
                ),
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "protocol.file.allow"),
                ("GIT_CONFIG_VALUE_0", "always"),
                ("ARKS_PERSONALITY", "git"),
            ])
            .env_remove("GIT_INDEX_FILE");
        if let Some(index) = index {
            cmd.env("GIT_INDEX_FILE", index);
        }
        cmd.output().expect("spawn")
    };
    let git = |cwd: &Path, args: &[&str]| {
        let out = run("git", cwd, args, None);
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let source = dir.path().join("s");
    fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q", "-b", "main", "."]);
    for text in ["1\n", "two\n"] {
        fs::write(source.join("f"), text).unwrap();
        git(&source, &["add", "f"]);
        git(&source, &["commit", "-q", "-m", "f"]);
    }
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main", "."]);
    fs::write(root.join("a"), "a\n").unwrap();
    git(&root, &["submodule", "--quiet", "add", "../s", "m"]);
    git(&root, &["add", "a"]);
    git(&root, &["commit", "-q", "-m", "m"]);
    git(&root.join("m"), &["checkout", "-q", "HEAD~"]);

    // A relative name would start at the top of the new work tree for `worktree add`.
    let index = index.map(|name| root.join(name));
    let index = index.as_deref().and_then(Path::to_str);
    let out = run(program, &root, args, index);
    let mut seen = vec![format!("status {:?}", out.status.code())];
    for place in [&root, &root.join("m"), &dir.path().join("new")] {
        if place.join(".git").exists() {
            seen.push(git(place, &["ls-files", "-s"]));
            seen.push(git(place, &["log", "-1", "--format=%H"]));
            seen.push(git(place, &["diff", "HEAD", "--name-only"]));
        }
    }
    let named = root.join(".git/other");
    if named.is_file() {
        let out = run("git", &root, &["ls-files", "-s"], named.to_str());
        seen.push(String::from_utf8(out.stdout).unwrap());
    }
    seen
}

/// The variable names the index of the repository the command was started in or makes, and
/// not that of a submodule (#1494).
#[test]
fn a_submodule_keeps_its_own_index() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    for args in [
        &["submodule", "update"][..],
        &["submodule", "foreach", "-q", "echo x >f; git add f"],
        &["submodule", "deinit", "-f", "m"],
        &["add", "a"],
        &["worktree", "add", "-q", "--detach", "../new"],
        &["clone", "-q", "../s", "../new"],
    ] {
        for index in [None, Some(".git/index"), Some(".git/other")] {
            // Without a copy of the index a submodule command finds no submodule.
            if index == Some(".git/other") && args[0] == "submodule" {
                continue;
            }
            assert_eq!(
                after_with_submodule(env!("CARGO_BIN_EXE_arks"), args, index),
                after_with_submodule("git", args, index),
                "{args:?} with {index:?} (left: arks)"
            );
        }
    }
}
