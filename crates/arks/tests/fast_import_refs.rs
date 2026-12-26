//! `fast-import`: what a name in the stream stands for and which refs are written when.
//! Every expected value is what git 2.43.0 and 2.56.1 give for the same commands.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

struct Out {
    code: i32,
    out: String,
    err: String,
}

fn arks(dir: &Path, args: &[&str], stdin: &str) -> Out {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    Out {
        code: o.status.code().unwrap(),
        out: String::from_utf8_lossy(&o.stdout).trim_end().to_string(),
        err: String::from_utf8_lossy(&o.stderr).trim_end().to_string(),
    }
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let o = arks(dir, args, "");
    assert_eq!(o.code, 0, "{args:?}: {}", o.err);
    o.out
}

fn import(dir: &Path, stream: &str) -> Out {
    arks(dir, &["fast-import", "--quiet"], stream)
}

/// The commit a revision names, or nothing.
fn at(dir: &Path, rev: &str) -> String {
    arks(dir, &["rev-parse", "-q", "--verify", rev], "").out
}

fn head(dir: &Path) -> String {
    let text = std::fs::read_to_string(dir.join(".git/HEAD")).unwrap();
    text.trim_end().to_string()
}

fn subjects(dir: &Path, rev: &str) -> String {
    ok(dir, &["log", "--format=%s", rev]).replace('\n', " ")
}

fn commit(name: &str, subject: &str, from: &str) -> String {
    let from = if from.is_empty() {
        String::new()
    } else {
        format!("from {from}\n")
    };
    format!(
        "commit {name}\ncommitter A <a@example.com> 1700000001 +0000\ndata {}\n{subject}\n{from}\
         M 100644 inline {subject}\ndata 1\nx\n",
        subject.len()
    )
}

/// `main` with the commits `one` and `two`, `old` on the first.
fn repo() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    ok(d, &["init", "-q", "-b", "main"]);
    for subject in ["one", "two"] {
        ok(d, &["commit", "-q", "--allow-empty", "-m", subject]);
    }
    ok(d, &["branch", "old", "HEAD~1"]);
    t
}

#[test]
fn commit_head_goes_to_the_branch_head_is_on() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    ok(d, &["init", "-q", "-b", "main"]);
    let stream = commit("HEAD", "first", "") + &commit("HEAD", "second", "");
    let o = import(d, &stream);
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    assert_eq!(head(d), "ref: refs/heads/main");
    assert_eq!(subjects(d, "refs/heads/main"), "second first");
    assert_eq!(ok(d, &["ls-tree", "--name-only", "main"]), "first\nsecond");

    for (from, new) in [("HEAD^0", "third"), ("refs/heads/main^0", "fourth")] {
        let o = import(d, &commit("HEAD", new, from));
        assert_eq!((o.code, o.err.as_str()), (0, ""), "{from}");
    }
    assert_eq!(head(d), "ref: refs/heads/main");
    assert_eq!(subjects(d, "main"), "fourth third second first");
    for name in ["HEAD", "main"] {
        let log = ok(d, &["reflog", "show", "--format=%gs", name]);
        assert_eq!(log, "fast-import\nfast-import\nfast-import", "{name}");
    }
}

#[test]
fn a_detached_head_is_moved_itself() {
    let t = repo();
    let d = t.path();
    let main = at(d, "main");
    ok(d, &["checkout", "-q", "--detach", "old"]);
    let o = import(d, &commit("HEAD", "x", "HEAD^0"));
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    assert_eq!(head(d), at(d, "HEAD"));
    assert_eq!(subjects(d, "HEAD"), "x one");
    assert_eq!(at(d, "main"), main);
}

#[test]
fn a_ref_that_would_lose_commits_stays_without_force() {
    let t = repo();
    let d = t.path();
    let main = at(d, "main");
    let streams = [
        ("refs/heads/main", commit("refs/heads/main", "x", "main~1")),
        ("refs/heads/main", commit("refs/heads/main", "x", "")),
        ("HEAD", commit("HEAD", "x", "")),
        ("HEAD", "reset HEAD\nfrom HEAD~1\n\n".to_string()),
    ];
    for (name, stream) in &streams {
        let o = import(
            d,
            &(stream.clone() + &commit("refs/heads/new", "y", "main")),
        );
        assert_eq!(o.code, 1, "{stream}");
        let start = format!("warning: Not updating {name} (new tip ");
        assert!(o.err.starts_with(&start), "{}", o.err);
        let end = format!(" does not contain {main})");
        assert!(o.err.ends_with(&end), "{}", o.err);
        assert_eq!(
            (at(d, "main"), head(d).as_str()),
            (main.clone(), "ref: refs/heads/main")
        );
        // The other branch of the stream is written all the same.
        assert_eq!(subjects(d, "refs/heads/new"), "y two one");
        ok(d, &["update-ref", "-d", "refs/heads/new"]);
    }

    let forced = arks(d, &["fast-import", "--force"], &streams[0].1);
    assert_eq!(forced.code, 0, "{}", forced.err);
    assert_eq!(subjects(d, "main"), "x one");
    let o = import(d, &format!("feature force\n{}", commit("HEAD", "z", "")));
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    assert_eq!(
        (subjects(d, "main").as_str(), head(d).as_str()),
        ("z", "ref: refs/heads/main")
    );
}

#[test]
fn an_error_in_the_stream_writes_no_ref() {
    let t = repo();
    let d = t.path();
    let main = at(d, "main");
    let good = commit("HEAD", "x", "HEAD^0") + &commit("refs/heads/new", "y", "");
    let tag = "tag v1\nfrom main\ntagger A <a@example.com> 1700000002 +0000\ndata 1\nt\n";
    for (bad, says) in [
        (
            commit("refs/heads/b", "z", "nope"),
            "Invalid ref name or SHA1 expression: nope",
        ),
        (
            commit("refs/heads/b", "z", "main^{tree}"),
            "Not a valid commit: ",
        ),
        (commit("refs/heads/b", "z", ":7"), "mark :7 not declared"),
        (
            commit("HEAD", "z", "HEAD"),
            "Can't create a branch from itself: HEAD",
        ),
        (
            commit("refs/heads/a..b", "z", ""),
            "Branch name doesn't conform to GIT standards: ",
        ),
        ("feature done\n".to_string(), "stream ends early"),
        ("nonsense\n".to_string(), "Unsupported command: nonsense"),
    ] {
        let o = import(d, &format!("{good}{tag}{bad}"));
        assert_eq!(o.code, 128, "{bad}: {}", o.err);
        assert!(o.err.starts_with(&format!("fatal: {says}")), "{}", o.err);
        let refs = [
            at(d, "main"),
            at(d, "refs/heads/new"),
            at(d, "refs/tags/v1"),
        ];
        assert_eq!(refs, [main.as_str(), "", ""], "{bad}");
    }

    // What stood before a checkpoint is written.
    let o = import(
        d,
        &format!("{good}checkpoint\n\n{tag}reset refs/heads/b\nfrom nope\n"),
    );
    assert_eq!(o.code, 128, "{}", o.err);
    assert_eq!(
        (subjects(d, "main").as_str(), at(d, "refs/tags/v1").as_str()),
        ("x two one", "")
    );
    assert_eq!(subjects(d, "refs/heads/new"), "y");
}

#[test]
fn names_of_the_stream_and_revisions_of_the_repository() {
    let t = repo();
    let d = t.path();
    let two = at(d, "main");
    let merge =
        commit("refs/heads/m", "m", "").replace("M 100644", "merge main\nmerge old\nM 100644");
    let stream = commit("refs/heads/main", "x", "main")
        // A name the stream has used, the ref as it is outside, and a short id.
        + &commit("refs/heads/a", "a", "refs/heads/main")
        + &commit("refs/heads/b", "b", "refs/heads/main^0")
        + &commit("refs/heads/c", "c", &two[..8])
        + &merge
        + "reset refs/heads/r\nfrom main~1\n\nreset refs/heads/none\n\n"
        + &format!("reset refs/heads/old\nfrom {}\n\n", "0".repeat(40))
        + "tag v1\nfrom refs/heads/a\ntagger A <a@example.com> 1700000002 +0000\ndata 1\nt\n";
    let o = import(d, &stream);
    assert_eq!((o.code, o.err.as_str()), (0, ""));
    assert_eq!(subjects(d, "refs/heads/a"), "a x two one");
    assert_eq!(subjects(d, "refs/heads/b"), "b two one");
    assert_eq!(subjects(d, "refs/heads/c"), "c two one");
    assert_eq!(at(d, "refs/heads/m^1"), two);
    assert_eq!(at(d, "refs/heads/m^2"), at(d, "refs/heads/r"));
    assert_eq!(ok(d, &["ls-tree", "--name-only", "refs/heads/m"]), "m");
    assert_eq!(at(d, "v1^{commit}"), at(d, "refs/heads/a"));
    let names = ok(
        d,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    );
    assert_eq!(names, "a\nb\nc\nm\nmain\nr");
}

#[test]
fn tags_are_written_together_or_not_at_all() {
    let t = repo();
    let d = t.path();
    ok(d, &["tag", "v1"]);
    let tag = |name: &str| {
        format!("tag {name}\nfrom main\ntagger A <a@example.com> 1700000002 +0000\ndata 1\nt\n")
    };
    for (bad, why) in [("v1/x", "'refs/tags/v1' exists"), ("a..b", "bad name")] {
        let o = import(d, &(tag("ok") + &tag(bad)));
        assert_eq!(o.code, 1, "{}", o.err);
        assert!(o.err.contains(why), "{}", o.err);
        assert_eq!(ok(d, &["tag"]), "v1");
    }
    let o = import(d, &tag("ok"));
    assert_eq!((o.code, ok(d, &["tag"]).as_str()), (0, "ok\nv1"));
}
