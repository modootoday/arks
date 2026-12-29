//! `sandbox commit` of a workspace with a directory commits the files of the directory, also
//! after `ws exec` has worked in it, and `sandbox promote` deletes no edit that is not committed.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn arks(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command.current_dir(dir).args(args).env("HOME", dir);
    for (name, value) in [
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_CONFIG_GLOBAL", ""),
        ("ARKS_ACTOR", "t"),
        ("GIT_AUTHOR_NAME", "n"),
        ("GIT_AUTHOR_EMAIL", "n@example.invalid"),
        ("GIT_COMMITTER_NAME", "n"),
        ("GIT_COMMITTER_EMAIL", "n@example.invalid"),
    ] {
        command.env(name, value);
    }
    command
}

/// The words of a command that ends with 1.
fn refused(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
    String::from_utf8(out.stderr).unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = arks(dir, args).output().unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {:?} {error}", out.status);
    String::from_utf8(out.stdout).unwrap()
}

/// `in/f`, `out/f` and `g` are committed.
fn repository(dir: &Path) {
    fs::create_dir(dir).unwrap();
    ok(dir, &["init", "-q", "-b", "main"]);
    for (key, value) in [("maintenance.auto", "false"), ("core.autocrlf", "false")] {
        ok(dir, &["config", key, value]);
    }
    for name in ["in", "out"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("f"), "1\n").unwrap();
    }
    fs::write(dir.join("g"), "1\n").unwrap();
    ok(dir, &["add", "."]);
    ok(dir, &["commit", "-q", "-m", "one"]);
}

/// The workspace `w` in a directory. `ws exec` has committed `g` in it.
fn workspace(repo: &Path) -> PathBuf {
    let tree = repo.with_extension("w");
    let place = tree.to_str().unwrap();
    ok(repo, &["ws", "spawn", "w", "--cow", "--dir", place]);
    let write = ["ws", "exec", "w", "--write", "g", "--content", "2\n"];
    ok(repo, &[&write[..], &["--commit", "-m", "x"]].concat());
    tree
}

const FILES: [&str; 4] = ["ls-tree", "-r", "--name-only", "HEAD"];

#[test]
fn an_edit_in_the_directory_is_in_the_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    // Not committed: a write and a deletion by `ws exec`, one by `sandbox write`, and edits.
    ok(
        &repo,
        &["ws", "exec", "w", "--write", "h", "--content", "h"],
    );
    ok(&repo, &["ws", "exec", "w", "--delete", "out/f"]);
    ok(&repo, &["sandbox", "write", "w", "s", "--content", "s"]);
    assert_eq!(fs::read_to_string(tree.join("s")).unwrap(), "s");
    fs::write(tree.join("g"), "3\n").unwrap();
    fs::remove_file(tree.join("in/f")).unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["log", "-3", "--format=%s"]), "y\nx\none\n");
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &FILES), "g\nh\ns\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");

    // `ws exec` goes on from there, and drops nothing of it.
    let write = ["ws", "exec", "w", "--write", "h", "--content", "i"];
    ok(&repo, &[&write[..], &["--commit", "-m", "z"]].concat());
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &["show", "HEAD:h"]), "i");
}

#[test]
fn a_commit_and_a_branch_of_the_directory_are_kept() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    ok(&tree, &["switch", "-q", "-c", "topic"]);
    ok(&tree, &["commit", "-q", "--allow-empty", "-m", "by hand"]);
    fs::write(tree.join("g"), "3\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let subjects = ok(&repo, &["log", "-3", "--format=%s", "topic"]);
    assert_eq!(subjects, "y\nby hand\nx\n");
    assert_eq!(ok(&tree, &["branch", "--show-current"]), "topic\n");
    assert_eq!(ok(&repo, &["log", "-1", "--format=%s", "main"]), "one\n");
}

#[test]
fn a_file_outside_of_a_sparse_checkout_is_not_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["sparse-checkout", "set", "--cone", "in"]);
    let tree = workspace(&repo);
    assert!(!tree.join("out").exists());
    fs::write(tree.join("in/f"), "3\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:in/f"]), "3\n");
    assert_eq!(ok(&tree, &FILES), "g\nin/f\nout/f\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
    assert!(!tree.join("out").exists());
}

/// The repository of [`repository`] with files that `.gitignore` names. `kept.log` and
/// `build/kept` are tracked.
fn repository_with_ignored_files(dir: &Path) {
    repository(dir);
    fs::create_dir(dir.join("build")).unwrap();
    for name in ["kept.log", "build/kept"] {
        fs::write(dir.join(name), "1\n").unwrap();
    }
    fs::write(dir.join(".gitignore"), "*.log\n!all.log\nbuild/\n").unwrap();
    fs::write(dir.join("in/.gitignore"), "*.tmp\n").unwrap();
    ok(dir, &["add", "."]);
    ok(dir, &["add", "-f", "kept.log", "build/kept"]);
    ok(dir, &["commit", "-q", "-m", "two"]);
}

#[test]
fn ignored_files_stay_out_of_the_commit() {
    for after_exec in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("a");
        repository_with_ignored_files(&repo);
        let tree = tmp.path().join("a.w");
        let place = tree.to_str().unwrap();
        ok(&repo, &["ws", "spawn", "w", "--cow", "--dir", place]);
        if after_exec {
            let write = ["ws", "exec", "w", "--write", "g", "--content", "2\n"];
            ok(&repo, &write);
        }
        fs::create_dir(tree.join("in/build")).unwrap();
        let left_out = ["a.log", "in/a.log", "in/a.tmp", "build/new", "in/build/f"];
        let taken = ["all.log", "a.tmp", "kept.log", "build/kept"];
        for name in left_out.iter().chain(&taken) {
            fs::write(tree.join(name), "3\n").unwrap();
        }
        ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
        let files = ".gitignore\na.tmp\nall.log\nbuild/kept\ng\nin/.gitignore\nin/f\nkept.log\n\
                     out/f\n";
        assert_eq!(ok(&tree, &FILES), files, "{after_exec}");
        for name in ["kept.log", "build/kept"] {
            assert_eq!(ok(&tree, &["show", &format!("HEAD:{name}")]), "3\n");
        }
        assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
        for name in left_out {
            assert!(tree.join(name).exists(), "{name}");
        }
        ok(&repo, &["sandbox", "promote", "w"]);
        assert_eq!(ok(&repo, &FILES), files, "{after_exec}");
    }
}

/// Such a file is not deleted without a word either.
#[test]
fn an_ignored_file_that_was_named_is_not_dropped() {
    for over_mcp in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("a");
        repository_with_ignored_files(&repo);
        let tree = tmp.path().join("a.w");
        let place = tree.to_str().unwrap();
        ok(&repo, &["ws", "spawn", "w", "--cow", "--dir", place]);
        let name = serde_json::json!({ "name": "w" });
        if over_mcp {
            let write = serde_json::json!({ "name": "w", "path": "a.log", "content": "1\n" });
            let reply = tool(&repo, "arks_sandbox_write", write);
            assert_eq!(reply["result"]["isError"], false, "{reply}");
            fs::write(tree.join("a.log"), "2\n").unwrap();
            let reply = tool(&repo, "arks_sandbox_promote", name.clone());
            assert_eq!(reply["result"]["isError"], true, "{reply}");
            assert!(reply.to_string().contains("a.log"), "{reply}");
        } else {
            let write = ["sandbox", "write", "w", "a.log", "--content", "2\n"];
            ok(&repo, &write);
            for command in [["sandbox", "promote", "w"], ["ws", "remove", "w"]] {
                let error = refused(&repo, &command);
                assert!(error.contains("\n  a.log"), "{error}");
            }
        }
        assert_eq!(fs::read_to_string(tree.join("a.log")).unwrap(), "2\n");
        ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
        assert_eq!(ok(&tree, &["show", "HEAD:a.log"]), "2\n");
        if over_mcp {
            let reply = tool(&repo, "arks_sandbox_promote", name);
            assert_eq!(reply["result"]["isError"], false, "{reply}");
        } else {
            ok(&repo, &["sandbox", "promote", "w"]);
        }
        assert_eq!(ok(&repo, &["show", "HEAD:a.log"]), "2\n");
        assert!(!tree.exists());
    }
}

/// `--force` deletes it, and one that was deleted in the directory holds nothing up.
#[test]
fn an_ignored_file_goes_with_force() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository_with_ignored_files(&repo);
    for id in ["v", "w", "x"] {
        let tree = tmp.path().join(id);
        let place = tree.to_str().unwrap();
        ok(&repo, &["ws", "spawn", id, "--cow", "--dir", place]);
        let write = ["sandbox", "write", id, "a.log", "--content", "2\n"];
        ok(&repo, &write);
    }
    fs::remove_file(tmp.path().join("x").join("a.log")).unwrap();
    ok(&repo, &["ws", "remove", "x"]);
    ok(&repo, &["ws", "remove", "v", "--force"]);
    ok(&repo, &["sandbox", "promote", "w", "--force"]);
    let named = ["ls-tree", "--name-only", "HEAD", "a.log"];
    assert_eq!(ok(&repo, &named), "");
}

/// `rm --cached` takes an ignored file out of the commit and leaves it in the directory.
#[test]
fn an_ignored_file_that_is_no_longer_tracked_leaves_the_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository_with_ignored_files(&repo);
    let tree = workspace(&repo);
    ok(&tree, &["rm", "-q", "--cached", "kept.log"]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let named = ["ls-tree", "--name-only", "HEAD", "kept.log", "g"];
    assert_eq!(ok(&tree, &named), "g\n");
    assert!(tree.join("kept.log").exists());
}

/// With `core.autocrlf` the commit has the line ends that `add` stores.
#[test]
fn line_ends_are_stored_as_add_stores_them() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    fs::write(repo.join("crlf"), "1\r\n").unwrap();
    ok(&repo, &["add", "crlf"]);
    ok(&repo, &["commit", "-q", "-m", "two"]);
    ok(&repo, &["config", "core.autocrlf", "true"]);
    let tree = workspace(&repo);
    for name in ["g", "new", "crlf"] {
        fs::write(tree.join(name), "3\r\n4\r\n").unwrap();
    }
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n4\n");
    assert_eq!(ok(&tree, &["show", "HEAD:new"]), "3\n4\n");
    // A file that was committed with CR LF keeps it.
    assert_eq!(ok(&tree, &["show", "HEAD:crlf"]), "3\r\n4\r\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
}

/// As with `add -f`: a file that was named is committed.
#[test]
fn an_ignored_file_that_was_named_is_in_the_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository_with_ignored_files(&repo);
    let tree = tmp.path().join("a.w");
    let place = tree.to_str().unwrap();
    ok(&repo, &["ws", "spawn", "w", "--cow", "--dir", place]);
    let write = ["sandbox", "write", "w", "a.log", "--content", "1\n"];
    ok(&repo, &write);
    fs::write(tree.join("b.log"), "1\n").unwrap();
    fs::write(tree.join("c.log"), "1\n").unwrap();
    ok(&tree, &["add", "-f", "b.log"]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let named = ["ls-tree", "--name-only", "HEAD", "a.log", "b.log", "c.log"];
    assert_eq!(ok(&tree, &named), "a.log\nb.log\n");
    let write = ["ws", "exec", "w", "--write", "d.log", "--content", "1\n"];
    ok(&repo, &write);
    ok(&repo, &["sandbox", "commit", "w", "-m", "z"]);
    assert_eq!(ok(&tree, &["show", "HEAD:d.log"]), "1\n");
    assert_eq!(ok(&tree, &named), "a.log\nb.log\n");
}

/// A workspace without a directory commits what was written into it.
#[test]
fn a_workspace_in_memory_commits_its_own_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["ws", "spawn", "m", "--in-memory"]);
    ok(
        &repo,
        &["ws", "exec", "m", "--write", "g", "--content", "2\n"],
    );
    ok(&repo, &["sandbox", "write", "m", "s", "--content", "s"]);
    ok(&repo, &["sandbox", "commit", "m", "-m", "y"]);
    let list = ok(&repo, &["ws", "list", "--json"]);
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let text = list.to_string();
    let at = text.find("\"current_commit_oid\":\"").unwrap() + 22;
    let commit = &text[at..at + 40];
    assert_eq!(ok(&repo, &["show", &format!("{commit}:g")]), "2\n");
    assert_eq!(ok(&repo, &["show", &format!("{commit}:s")]), "s");
}

#[test]
fn promote_keeps_a_directory_with_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    let main = ["log", "-1", "--format=%s", "main"];
    fs::write(tree.join("g"), "3\n").unwrap();
    fs::write(tree.join("new"), "n\n").unwrap();
    let error = refused(&repo, &["sandbox", "promote", "w"]);
    for part in ["sandbox commit w", "--force", "\n  g\n  new"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "3\n");
    assert!(tree.join("new").exists());
    assert_eq!(ok(&repo, &main), "one\n");

    // A commit made in the directory by hand is not deleted either.
    ok(&tree, &["add", "."]);
    ok(&tree, &["commit", "-q", "-m", "by hand"]);
    let error = refused(&repo, &["sandbox", "promote", "w"]);
    assert!(error.contains("would not be promoted"), "{error}");
    assert!(tree.join("new").exists());
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    ok(&repo, &["sandbox", "promote", "w"]);
    assert_eq!(ok(&repo, &["show", "main:g"]), "3\n");
    assert!(repo.join("new").exists());
    assert!(!tree.exists());
}

#[test]
fn promote_with_force_deletes_the_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    fs::write(tree.join("g"), "3\n").unwrap();
    ok(&repo, &["sandbox", "promote", "w", "--force"]);
    assert_eq!(ok(&repo, &["show", "main:g"]), "2\n");
    assert!(!tree.exists());
}

/// Give the workspace `w` the record of 2.2.5 after `sandbox write`: `edits` are in the overlay
/// alone.
fn overlay_of_2_2_5(repo: &Path, edits: serde_json::Value) {
    ok(repo, &["ws", "exec", "w", "--read", "g"]);
    let place = repo.join(".git/arks/kinetic/workspaces/w.json");
    let text = fs::read_to_string(&place).unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&text).unwrap();
    let memory = record["in_memory"].as_object_mut().unwrap();
    memory.remove("on_disk").unwrap();
    memory["overlay"] = edits;
    fs::write(&place, serde_json::to_string_pretty(&record).unwrap()).unwrap();
}

fn put(text: &str) -> serde_json::Value {
    serde_json::json!({ "Put": { "mode": "100644", "bytes": text.as_bytes() } })
}

#[test]
fn edits_in_the_overlay_alone_are_written_and_committed() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    let edits = serde_json::json!({ "g": put("3\n"), "d/new": put("n\n"), "out/f": "Delete" });
    overlay_of_2_2_5(&repo, edits);
    fs::write(tree.join("in/f"), "4\n").unwrap();
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "3\n");
    assert_eq!(ok(&tree, &["show", "HEAD:in/f"]), "4\n");
    assert_eq!(ok(&tree, &FILES), "d/new\ng\nin/f\n");
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "3\n");
    assert_eq!(ok(&tree, &["status", "--porcelain"]), "");
}

#[test]
fn an_edit_in_the_overlay_alone_does_not_replace_one_in_the_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    let edits = serde_json::json!({ "g": put("3\n"), "new": put("n\n") });
    overlay_of_2_2_5(&repo, edits);
    let error = refused(&repo, &["sandbox", "promote", "w"]);
    assert!(error.contains("\n  g"), "{error}");
    fs::write(tree.join("g"), "4\n").unwrap();
    let error = refused(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert!(error.contains("\n  g\n"), "{error}");
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "4\n");
    assert!(!tree.join("new").exists());
    assert_eq!(ok(&tree, &["log", "-1", "--format=%s"]), "x\n");

    // The way on that the error names.
    assert_eq!(ok(&repo, &["ws", "exec", "w", "--read", "g"]), "3\n");
    ok(&repo, &["sandbox", "write", "w", "g", "--content", "5\n"]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["show", "HEAD:g"]), "5\n");
    assert_eq!(ok(&tree, &["show", "HEAD:new"]), "n\n");
}

/// 2.2.5 made the commit from the overlay, and the directory stayed behind.
#[test]
fn a_commit_that_is_not_in_the_directory_is_not_dropped() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    overlay_of_2_2_5(&repo, serde_json::json!({}));
    fs::write(tree.join("new"), "n\n").unwrap();
    ok(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
    let error = refused(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let commit = error.split_whitespace().last().unwrap();
    assert!(error.contains("merge it there first"), "{error}");
    ok(&tree, &["merge", "-q", commit]);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    assert_eq!(ok(&tree, &["log", "-3", "--format=%s"]), "y\nx\none\n");
    assert_eq!(ok(&tree, &["show", "HEAD:new"]), "n\n");
}

/// Call a tool of `arks mcp serve` and give its reply.
fn tool(repo: &Path, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": name, "arguments": arguments },
    });
    let mut server = arks(repo, &["mcp", "serve", "--stdio", "--allow-write"]);
    server.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = server.spawn().unwrap();
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    serde_json::from_str(text.lines().next().unwrap()).unwrap()
}

#[test]
fn promote_over_mcp_keeps_what_was_written_last() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    let write = serde_json::json!({ "name": "w", "path": "g", "content": "3\n" });
    let reply = tool(&repo, "arks_sandbox_write", write);
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let promote = serde_json::json!({ "name": "w" });
    let reply = tool(&repo, "arks_sandbox_promote", promote.clone());
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"].to_string();
    assert!(text.contains("sandbox commit w"), "{text}");
    assert!(!text.contains("--force"), "{text}");
    assert_eq!(fs::read_to_string(tree.join("g")).unwrap(), "3\n");

    ok(&repo, &["sandbox", "commit", "w", "-m", "z"]);
    let reply = tool(&repo, "arks_sandbox_promote", promote);
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(fs::read_to_string(repo.join("g")).unwrap(), "3\n");
    assert!(!tree.exists());
}

/// An edit of `ws exec` that was taken back in the directory is not promoted.
#[test]
fn promote_over_mcp_does_not_bring_back_an_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    let tree = workspace(&repo);
    for name in ["g", "h"] {
        let write = ["ws", "exec", "w", "--write", name, "--content", "4\n"];
        ok(&repo, &write);
    }
    ok(&tree, &["checkout", "-q", "--", "g"]);
    fs::remove_file(tree.join("h")).unwrap();
    let name = serde_json::json!({ "name": "w" });
    let reply = tool(&repo, "arks_sandbox_promote", name);
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(ok(&repo, &["show", "HEAD:g"]), "2\n");
    assert_eq!(ok(&repo, &FILES), "g\nin/f\nout/f\n");
}

/// The same without a directory. Over MCP the promotion commits what was written.
#[test]
fn promote_keeps_what_is_not_committed_in_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    for id in ["m", "n"] {
        ok(&repo, &["ws", "spawn", id, "--in-memory"]);
        ok(&repo, &["sandbox", "write", id, id, "--content", "1\n"]);
        ok(&repo, &["ws", "exec", id, "--delete", "g"]);
    }
    let error = refused(&repo, &["sandbox", "promote", "m"]);
    for part in ["sandbox commit m", "--force", "\n  g\n  m"] {
        assert!(error.contains(part), "{part}: {error}");
    }
    assert_eq!(ok(&repo, &["ws", "exec", "m", "--read", "m"]), "1\n");
    ok(&repo, &["sandbox", "commit", "m", "-m", "y"]);
    ok(&repo, &["sandbox", "promote", "m"]);
    assert_eq!(ok(&repo, &FILES), "in/f\nm\nout/f\n");

    let promote = serde_json::json!({ "name": "n", "onto": "other" });
    let reply = tool(&repo, "arks_sandbox_promote", promote);
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(ok(&repo, &["show", "other:n"]), "1\n");

    ok(&repo, &["ws", "spawn", "o", "--in-memory"]);
    ok(&repo, &["sandbox", "write", "o", "o", "--content", "1\n"]);
    ok(&repo, &["sandbox", "promote", "o", "--force"]);
    assert!(!repo.join("o").exists());
}

#[test]
fn remove_keeps_what_is_not_committed_in_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["ws", "spawn", "m", "--in-memory"]);
    ok(&repo, &["sandbox", "write", "m", "h", "--content", "1\n"]);
    for keep in [&[][..], &["--keep-files"]] {
        let error = refused(&repo, &[&["ws", "remove", "m"], keep].concat());
        for part in ["sandbox commit m", "--force", "\n  h"] {
            assert!(error.contains(part), "{part}: {error}");
        }
    }
    assert_eq!(ok(&repo, &["ws", "exec", "m", "--read", "h"]), "1\n");
    ok(&repo, &["sandbox", "commit", "m", "-m", "y"]);
    ok(&repo, &["ws", "remove", "m"]);

    ok(&repo, &["ws", "spawn", "m", "--in-memory"]);
    ok(&repo, &["sandbox", "write", "m", "h", "--content", "1\n"]);
    ok(&repo, &["ws", "remove", "m", "--force"]);

    // Beside a directory, what 2.2.5 left in the overlay alone.
    let tree = workspace(&repo);
    overlay_of_2_2_5(&repo, serde_json::json!({ "h": put("1\n") }));
    let error = refused(&repo, &["ws", "remove", "w"]);
    assert!(error.contains("\n  h"), "{error}");
    assert!(tree.join("g").exists());
    ok(&repo, &["sandbox", "commit", "w", "-m", "y"]);
    ok(&repo, &["ws", "remove", "w"]);
    assert!(!tree.exists());
}

#[test]
fn fork_does_not_replace_a_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("a");
    repository(&repo);
    ok(&repo, &["ws", "spawn", "s-01", "--in-memory"]);
    ok(
        &repo,
        &["sandbox", "write", "s-01", "h", "--content", "1\n"],
    );
    let fork = ["sandbox", "fork", "--prefix", "s", "--count"];
    let is_free = || !ok(&repo, &["ws", "list"]).contains("s-00");
    for how in ["--in-memory", "--cow"] {
        let error = refused(&repo, &[&fork[..], &["2", how]].concat());
        assert!(error.contains("`s-01` already exists"), "{error}");
        // Not even the first one is made, whose name is free.
        assert!(is_free(), "{how}");
    }
    let spawn = serde_json::json!({ "name": "s-01" });
    let reply = tool(&repo, "arks_sandbox_spawn", spawn);
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(ok(&repo, &["ws", "exec", "s-01", "--read", "h"]), "1\n");

    // A directory with files in it, in the place that is taken without `--dir` and with it.
    let taken = tmp.path().join(".arks-workspaces/a/s-00-wt");
    fs::create_dir_all(&taken).unwrap();
    fs::write(taken.join("g"), "mine\n").unwrap();
    for place in [&[][..], &["--dir", taken.to_str().unwrap()]] {
        let error = refused(&repo, &[&fork[..], &["1", "--cow"], place].concat());
        assert!(error.contains("not empty"), "{error}");
        assert_eq!(fs::read_to_string(taken.join("g")).unwrap(), "mine\n");
        assert!(is_free());
    }

    ok(&repo, &["sandbox", "discard", "--all"]);
    ok(&repo, &["ws", "remove", "s-01", "--force"]);
    ok(&repo, &[&fork[..], &["2", "--in-memory"]].concat());
}
