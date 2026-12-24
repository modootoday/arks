//! `fetch --prune` and `remote prune` leave symbolic refs alone, as git does:
//! `refs/remotes/<remote>/HEAD` has no branch of its own in the remote repository.

use std::path::Path;
use std::process::Command;

fn run(program: &str, dir: &Path, args: &[&str]) -> String {
    let (status, text) = run_any(program, dir, args);
    assert_eq!(status, Some(0), "{program} {args:?}: {text}");
    text
}

fn run_any(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    let text = String::from_utf8_lossy(&text).into_owned();
    (out.status.code(), text)
}

/// What a command leaves and tells. `run` has seen the status 0.
#[derive(Debug, PartialEq)]
struct Pruned {
    /// The refs under `refs/remotes`, and the content of `origin/HEAD`.
    refs: String,
    /// Is there a reflog of `origin/HEAD`?
    log: bool,
    /// The lines that name `origin/HEAD`.
    told: String,
}

fn prune(program: &str, head: &str, args: &[&str]) -> Pruned {
    let tmp = tempfile::TempDir::new().unwrap();
    let (up, here) = (tmp.path().join("up"), tmp.path().join("here"));
    std::fs::create_dir_all(&up).unwrap();
    std::fs::create_dir_all(&here).unwrap();
    run("git", &up, &["init", "-q", "-b", "main"]);
    run("git", &up, &["commit", "-q", "--allow-empty", "-m", "c"]);
    run("git", &up, &["branch", "gone"]);
    run("git", &here, &["init", "-q", "-b", "main"]);
    run("git", &here, &["config", "core.logAllRefUpdates", "always"]);
    run("git", &here, &["remote", "add", "origin", "../up"]);
    run(
        "git",
        &here,
        &["config", "remote.origin.followRemoteHEAD", "never"],
    );
    run("git", &here, &["fetch", "-q"]);
    let origin_head = "refs/remotes/origin/HEAD";
    if head == "ordinary" {
        run(
            "git",
            &here,
            &[
                "update-ref",
                "--no-deref",
                "-m",
                "x",
                origin_head,
                "refs/remotes/origin/main",
            ],
        );
    } else {
        run(
            "git",
            &here,
            &["symbolic-ref", "-m", "x", origin_head, head],
        );
    }
    run("git", &up, &["branch", "-D", "gone"]);
    let told = run(program, &here, args);
    // The refs can be listed, also when `origin/HEAD` points to nothing now.
    for again in [&["fetch", "-q", "--prune"][..], &["gc", "-q"]] {
        if !args.contains(&"--dry-run") {
            run(program, &here, again);
        }
    }
    let refs = run(
        program,
        &here,
        &[
            "for-each-ref",
            "--format=%(refname) %(symref)",
            "refs/remotes",
        ],
    );
    let link = std::fs::read_to_string(here.join(".git").join(origin_head)).unwrap_or_default();
    let log = here.join(".git/logs").join(origin_head).exists();
    let told = told.lines().filter(|line| line.contains("origin/HEAD"));
    Pruned {
        refs: refs + &link,
        log,
        told: told.collect::<Vec<_>>().join("\n"),
    }
}

#[test]
fn origin_head_is_pruned_only_when_it_is_no_symbolic_ref() {
    let arks = env!("CARGO_BIN_EXE_arks");
    let stays = "refs/remotes/origin/main";
    let gone = "refs/remotes/origin/gone";
    let has =
        "refs/remotes/origin/HEAD has become dangling after refs/remotes/origin/gone was deleted";
    let will =
        "refs/remotes/origin/HEAD will become dangling after refs/remotes/origin/gone is deleted";
    let deleted = " - [deleted]         (none)     -> origin/HEAD";
    let fetch = &["fetch", "--prune"][..];
    let fetch_dry = &["fetch", "--prune", "--dry-run"][..];
    let remote = &["remote", "prune", "origin"][..];
    let remote_dry = &["remote", "prune", "--dry-run", "origin"][..];
    // The command, where `origin/HEAD` points to, what is told of it, is its reflog there?
    for (args, head, told, log) in [
        (fetch, stays, String::new(), true),
        (fetch, gone, format!("   {has}"), true),
        (fetch, "ordinary", deleted.into(), false),
        (fetch_dry, stays, String::new(), true),
        (fetch_dry, gone, format!("   {will}"), true),
        (fetch_dry, "ordinary", deleted.into(), true),
        (remote, stays, String::new(), true),
        (remote, gone, format!(" {has}"), true),
        (remote, "ordinary", " * [pruned] origin/HEAD".into(), false),
        (remote_dry, stays, String::new(), true),
        (remote_dry, gone, format!(" {will}"), true),
        (
            remote_dry,
            "ordinary",
            " * [would prune] origin/HEAD".into(),
            true,
        ),
    ] {
        let ours = prune(arks, head, args);
        assert_eq!((&ours.told, ours.log), (&told, log), "{args:?} {head}");
        let mut git = prune("git", head, args);
        // Before 2.56 git did not name the deleted ref: "(<name> has become dangling)" from
        // `fetch`, "<name> has become dangling!" from `remote prune`.
        if git.told.contains("dangling") && !git.told.contains(" after ") {
            let first = told.split(" after ").next().unwrap().trim();
            assert!(git.told.contains(first), "{args:?} {head}: {git:?}");
            git.told = told;
        }
        assert_eq!(ours, git, "{args:?} {head}");
    }
}

#[test]
fn fsck_names_each_symbolic_ref_to_nothing_and_goes_on() {
    let arks = env!("CARGO_BIN_EXE_arks");
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path();
    run("git", dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a"), "a\n").unwrap();
    run("git", dir, &["add", "a"]);
    run("git", dir, &["commit", "-q", "-m", "c"]);
    let blob = run("git", dir, &["rev-parse", "main:a"]);
    let to_nothing = |name: &str| {
        let line = format!("error: {name}: invalid sha1 pointer {}\n", "0".repeat(40));
        run("git", dir, &["symbolic-ref", name, "refs/heads/gone"]);
        line
    };
    let mut told = to_nothing("refs/remotes/origin/HEAD");
    let as_git = |args: &[&str], status: i32, told: &str| {
        let ours = run_any(arks, dir, args);
        assert_eq!(ours, (Some(status), told.to_owned()), "{args:?}");
        assert_eq!(ours, run_any("git", dir, args), "{args:?}");
    };
    as_git(&["fsck"], 2, &told);
    told.insert_str(0, &to_nothing("refs/heads/alias"));
    as_git(&["fsck"], 2, &told);
    // With an object as the start the refs are not read.
    as_git(&["fsck", "main"], 0, "");
    let (first, rest) = blob.trim().split_at(2);
    std::fs::remove_file(dir.join(".git/objects").join(first).join(rest)).unwrap();
    // The output comes before the errors here.
    as_git(&["fsck"], 2, &format!("missing blob {blob}{told}"));
}

#[test]
fn remote_remove_leaves_a_symbolic_ref_to_nothing() {
    let remove = |program: &str, target: &str| {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path();
        run("git", dir, &["init", "-q", "-b", "main"]);
        run("git", dir, &["commit", "-q", "--allow-empty", "-m", "c"]);
        run("git", dir, &["config", "core.logAllRefUpdates", "always"]);
        run("git", dir, &["remote", "add", "origin", "../up"]);
        let (main, head) = ("refs/remotes/origin/main", "refs/remotes/origin/HEAD");
        run("git", dir, &["update-ref", main, "main"]);
        // The first one writes the reflog.
        for target in [main, target] {
            run("git", dir, &["symbolic-ref", "-m", "x", head, target]);
        }
        run(program, dir, &["remote", "remove", "origin"]);
        let there = |name: &str| dir.join(".git").join(name).exists();
        let logs = [main, head].map(|name| there(&format!("logs/{name}")));
        ([main, head].map(there), logs)
    };
    let arks = env!("CARGO_BIN_EXE_arks");
    for (target, left) in [("main", false), ("gone", true)] {
        let target = format!("refs/remotes/origin/{target}");
        let ours = remove(arks, &target);
        assert_eq!(ours, ([false, left], [false, left]), "{target}");
        assert_eq!(ours, remove("git", &target), "{target}");
    }
}
