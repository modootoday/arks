//! Where the relative path of a remote starts: at the top of the work tree for a command that is
//! started inside it, else at the current directory; for `clone` always at the latter.
//!
//! Cite: <https://git-scm.com/docs/git-fetch#_git_urls> (local paths). The page does not say
//! where a relative one starts. Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

fn arks_with(dir: &Path, args: &str, env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .envs(env.iter().copied());
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com");
    }
    let out = command.output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &str) -> String {
    let (code, out, errors) = arks_with(dir, args, &[]);
    assert_eq!(code, Some(0), "{args}: {errors}");
    out
}

/// `../o.git` is another repository for each directory: the only commit of `o.git` is `outer`,
/// that of `r/o.git` is `inner`. The remote `o` of `r` is `../o.git`; `r/sub` is a directory.
fn repositories() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let commit = |name: &str| {
        let work = at.join(name);
        fs::create_dir_all(work.join("sub")).unwrap();
        ok(&work, "init -q -b main");
        fs::write(work.join("sub/file"), name).unwrap();
        ok(&work, "add sub");
        ok(&work, &format!("commit -qm {name}"));
    };
    for name in ["r", "outer", "inner"] {
        commit(name);
    }
    ok(at, "clone -q --bare outer o.git");
    ok(at, "clone -q --bare inner r/o.git");
    ok(&at.join("r"), "remote add o ../o.git");
    dir
}

fn tip(bare: &Path) -> String {
    ok(bare, "rev-parse main")
}

#[test]
fn fetch_and_ls_remote_start_at_the_top() {
    let dir = repositories();
    let work = dir.path().join("r");
    let outer = tip(&dir.path().join("o.git"));
    let inner = tip(&work.join("o.git"));
    for (args, expected) in [
        ("fetch -q o main", &outer),
        ("fetch -q ../o.git main", &outer),
        ("fetch -q ./o.git main", &inner),
        ("fetch -q o.git main", &inner),
        (
            "-c url.../o.insteadOf=short: fetch -q short:.git main",
            &outer,
        ),
    ] {
        for from in [&work, &work.join("sub")] {
            let _ = fs::remove_file(work.join(".git/FETCH_HEAD"));
            ok(from, args);
            assert_eq!(&ok(&work, "rev-parse FETCH_HEAD"), expected, "{args}");
        }
        ok(&work, &format!("-C sub {args}"));
        assert_eq!(&ok(&work, "rev-parse FETCH_HEAD"), expected, "{args}");
    }
    let sub = work.join("sub");
    for (args, expected) in [
        ("ls-remote o main", &outer),
        ("ls-remote ../o.git main", &outer),
        ("ls-remote ./o.git main", &inner),
    ] {
        let listed = ok(&sub, args);
        assert_eq!(listed.split('\t').next(), Some(expected.trim()), "{args}");
    }
    ok(&sub, "remote update");
    assert_eq!(ok(&work, "rev-parse o/main"), outer);
}

#[test]
fn push_from_a_subdirectory_writes_to_the_repository_of_the_top() {
    let dir = repositories();
    let work = dir.path().join("r");
    let (outer, inner) = (dir.path().join("o.git"), work.join("o.git"));
    for (args, target, other) in [
        ("push -q o main:refs/heads/new", &outer, &inner),
        ("push -q ../o.git main:refs/heads/new", &outer, &inner),
        ("push -q ./o.git main:refs/heads/new", &inner, &outer),
        (
            "-c remote.o.pushurl=./o.git push -q o main:refs/heads/new",
            &inner,
            &outer,
        ),
    ] {
        ok(&work.join("sub"), args);
        assert_eq!(ok(target, "rev-parse new"), ok(&work, "rev-parse main"));
        assert_eq!(ok(other, "branch"), "* main\n", "{args}");
        ok(target, "branch -q -D new");
    }
}

#[test]
fn pull_and_archive_start_at_the_top() {
    let dir = repositories();
    let sub = dir.path().join("r/sub");
    let outer = tip(&dir.path().join("o.git"));
    ok(&sub, "archive --remote=../o.git --format=tar -o a.tar main");
    let tar = fs::read(sub.join("a.tar")).unwrap();
    assert!(tar.windows(5).any(|w| w == b"outer"));
    ok(&sub, "reset -q --hard");
    ok(&sub, "fetch -q o main");
    ok(&sub, "reset -q --hard FETCH_HEAD");
    ok(&sub, "pull -q --ff-only ../o.git main");
    assert_eq!(ok(&sub, "rev-parse HEAD"), outer);
}

/// The place of the work tree decides, not the place of the git directory.
#[test]
fn outside_of_the_work_tree_a_path_starts_at_the_current_directory() {
    let dir = repositories();
    let work = dir.path().join("r");
    let sub = work.join("sub");
    let outer = tip(&dir.path().join("o.git"));
    let inner = tip(&work.join("o.git"));
    let fetch = "fetch -q ../o.git main";
    for (from, args, env, expected) in [
        (&sub, "", vec![("GIT_DIR", "../.git")], &inner),
        (&sub, "--git-dir=../.git ", vec![], &inner),
        (&sub, "--git-dir=../.git --work-tree=.. ", vec![], &outer),
        (
            &sub,
            "",
            vec![("GIT_DIR", "../.git"), ("GIT_WORK_TREE", "..")],
            &outer,
        ),
        (&work.join(".git"), "", vec![], &inner),
    ] {
        let _ = fs::remove_file(work.join(".git/FETCH_HEAD"));
        let (code, _, errors) = arks_with(from, &format!("{args}{fetch}"), &env);
        assert_eq!(code, Some(0), "{args}{env:?}: {errors}");
        let fetched = ok(&work, "rev-parse FETCH_HEAD");
        assert_eq!(&fetched, expected, "{args}{env:?}");
    }
    // A bare repository has no top.
    ok(dir.path(), "clone -q --bare r b.git");
    let bare = dir.path().join("b.git");
    ok(dir.path(), "clone -q --bare inner b.git/o.git");
    ok(&bare, "fetch -q ../o.git main");
    assert_eq!(ok(&bare, "rev-parse FETCH_HEAD"), outer);
    ok(&bare.join("refs"), "fetch -q ../o.git main");
    assert_eq!(ok(&bare, "rev-parse FETCH_HEAD"), inner);
}

#[test]
fn a_linked_work_tree_has_its_own_top() {
    let dir = repositories();
    let work = dir.path().join("r");
    ok(&work, "worktree add -q --detach ../more/linked");
    ok(dir.path(), "clone -q --bare inner more/o.git");
    ok(&dir.path().join("more/linked/sub"), "fetch -q o main");
    let fetched = ok(&dir.path().join("more/linked"), "rev-parse FETCH_HEAD");
    assert_eq!(fetched, tip(&work.join("o.git")));
}

#[test]
fn clone_starts_at_the_current_directory() {
    let dir = repositories();
    let sub = dir.path().join("r/sub");
    ok(&sub, "clone -q ../o.git copy");
    let inner = tip(&dir.path().join("r/o.git"));
    assert_eq!(ok(&sub.join("copy"), "rev-parse HEAD"), inner);
}
