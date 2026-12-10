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
