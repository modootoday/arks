//! `fetch --prune` and `remote prune` leave symbolic refs alone, as git does:
//! `refs/remotes/<remote>/HEAD` has no branch of its own in the remote repository.

use std::path::Path;
use std::process::Command;

fn run(program: &str, dir: &Path, args: &[&str]) -> String {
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
    assert!(out.status.success(), "{program} {args:?}: {text}");
    text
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
