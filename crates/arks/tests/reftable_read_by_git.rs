//! git reads what arks writes into the tables of the reftable format, all of it. The format is
//! in git since 2.45, so these tests are ignored: run them with such a git and `--ignored`.
//! Cite: <https://git-scm.com/docs/reftable>.

use std::fmt::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Standard output of a command that ends with 0.
fn run(program: &str, dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-file"));
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "t");
        command.env(format!("GIT_{who}_EMAIL"), "t@example.com");
    }
    let out = command.output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program} {args:?}: {said}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Both list the same refs, `count` of them, and git is content with the repository.
fn both_list(dir: &Path, count: usize) {
    let [arks, git] = [ARKS, "git"].map(|program| run(program, dir, &["for-each-ref"]));
    assert_eq!(git.lines().count(), count);
    assert_eq!(arks, git);
    let checked = run("git", dir, &["fsck"]);
    assert_eq!(checked, "");
    let newest = git.lines().last().unwrap().split('\t').next_back().unwrap();
    run("git", dir, &["rev-parse", "--verify", newest]);
}

/// `git gc --prune=now` deletes the commits of refs that git does not see.
fn all_stays_after_gc(dir: &Path, count: usize) {
    both_list(dir, count);
    run("git", dir, &["gc", "-q", "--prune=now"]);
    both_list(dir, count);
    let format = "--batch-check=%(objecttype)";
    let objects = run("git", dir, &["cat-file", "--batch-all-objects", format]);
    let commits = objects.lines().filter(|kind| *kind == "commit").count();
    assert_eq!(commits, count);
}

#[derive(Clone, Copy, Debug)]
struct Kind {
    format: &'static str,
    object_format: &'static str,
    bare: bool,
    reflogs: bool,
}

/// Every combination, with this format of the refs.
fn kinds(format: &'static str) -> Vec<Kind> {
    let mut kinds = Vec::new();
    for object_format in ["sha1", "sha256"] {
        for (bare, reflogs) in [(true, false), (false, false), (false, true)] {
            kinds.push(Kind {
                format,
                object_format,
                bare,
                reflogs,
            });
        }
    }
    kinds
}

/// A repository made by git with `main` and these refs, each with a commit of its own.
fn made_by_git(kind: Kind, names: &[String]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let r = dir.path();
    let format = format!("--ref-format={}", kind.format);
    let object_format = format!("--object-format={}", kind.object_format);
    let mut args = vec!["init", "-q", "-b", "main", &format, &object_format];
    if kind.bare {
        args.push("--bare");
    }
    run("git", r, &args);
    if !kind.bare && !kind.reflogs {
        run("git", r, &["config", "core.logAllRefUpdates", "false"]);
    }
    let main = "refs/heads/main".to_string();
    let mut lines = String::from("feature done\n");
    for (n, name) in [main].iter().chain(names).enumerate() {
        write!(
            lines,
            "commit {name}\nmark :{}\ncommitter t <t@example.com> {} +0000\ndata <<E\n{name}\nE\n\n",
            n + 1,
            1_700_000_000 + n
        )
        .unwrap();
    }
    lines.push_str("done\n");
    let mut child = Command::new("git")
        .args(["fast-import", "--quiet"])
        .current_dir(r)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", r.join("no-such-file"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), lines.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    dir
}

fn names(below: &str, count: usize, len: usize) -> Vec<String> {
    let name = |n| format!("{below}/{n:03}-{}", "x".repeat(len));
    (0..count).map(name).collect()
}

const TO_REFTABLE: [&str; 4] = ["refs", "migrate", "--ref-format=reftable", "--no-reflog"];

#[test]
#[ignore = "needs git 2.45 or later"]
fn refs_that_arks_migrates() {
    for kind in kinds("files") {
        for count in [51, 53, 64, 65, 201] {
            let dir = made_by_git(kind, &names("refs/heads", count, 50));
            run(ARKS, dir.path(), &TO_REFTABLE);
            all_stays_after_gc(dir.path(), count + 1);
        }
    }
}

#[test]
#[ignore = "needs git 2.45 or later"]
fn many_refs_have_an_index() {
    let kind = kinds("files")[0];
    let names = names("refs/heads", 9000, 40);
    let dir = made_by_git(kind, &names);
    run(ARKS, dir.path(), &TO_REFTABLE);
    for table_of in [ARKS, "git"] {
        for name in [&names[0], &names[4711], &names[8999]] {
            let [arks, git] =
                [ARKS, "git"].map(|p| run(p, dir.path(), &["rev-parse", "--verify", name]));
            assert_eq!(arks, git, "{name} in a table of {table_of}");
        }
        if table_of == ARKS {
            all_stays_after_gc(dir.path(), 9001);
        }
    }
}

/// The levels of the index of the refs in the only table of the repository: none, or the blocks
/// that lead from the one that the footer names down to a block of refs.
fn index_levels(dir: &Path) -> usize {
    let tables = std::fs::read_dir(dir.join("reftable")).unwrap();
    let mut tables = tables
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|end| end == "ref"));
    let table = std::fs::read(tables.next().unwrap()).unwrap();
    assert_eq!(tables.next(), None);
    let position = table.len() - 68 + 24;
    let position = table[position..position + 8].try_into().unwrap();
    let mut at = u64::from_be_bytes(position) as usize;
    let mut levels = 0;
    while at != 0 && table[at] == b'i' {
        levels += 1;
        // The first record: no byte of a key before it, the length of the key, the key, and the
        // position of the block.
        let mut next = at + 4;
        assert_eq!(var_int(&table, &mut next), 0);
        let len = var_int(&table, &mut next) >> 3;
        next += len;
        at = var_int(&table, &mut next);
    }
    levels
}

fn var_int(bytes: &[u8], at: &mut usize) -> usize {
    let mut value = usize::from(bytes[*at] & 0x7f);
    while bytes[*at] & 0x80 != 0 {
        *at += 1;
        value = ((value + 1) << 7) | usize::from(bytes[*at] & 0x7f);
    }
    *at += 1;
    value
}

/// Three long names fill a block of refs, and three a block of the index.
#[test]
#[ignore = "needs git 2.45 or later"]
fn an_index_of_several_levels() {
    let long = vec!["x".repeat(200); 5].join("/");
    let mut seen = std::collections::BTreeSet::new();
    for count in [2, 3, 4, 8, 9, 10, 11, 26, 27, 28, 30, 80, 82, 90] {
        // The even numbers are names that no ref has.
        let name = |n: usize| format!("refs/heads/{n:04}/{long}");
        let names: Vec<_> = (0..count).map(|n| name(2 * n + 1)).collect();
        let dir = made_by_git(kinds("files")[0], &names);
        let r = dir.path();
        run(ARKS, r, &TO_REFTABLE);
        for table_of in [ARKS, "git"] {
            if table_of == "git" {
                run("git", r, &["pack-refs", "--all"]);
            } else {
                seen.insert(index_levels(r));
            }
            both_list(r, count + 1);
            for name in [&names[0], &names[count / 2], &names[count - 1]] {
                let [arks, git] =
                    [ARKS, "git"].map(|p| run(p, r, &["rev-parse", "--verify", name]));
                assert_eq!(arks, git, "{count} refs, table of {table_of}");
            }
            for absent in [name(0), name(count / 2 * 2), name(2 * count)] {
                for program in [ARKS, "git"] {
                    let out = Command::new(program)
                        .args(["show-ref", "--verify", "-q", &absent])
                        .current_dir(r)
                        .env("ARKS_PERSONALITY", "git")
                        .status()
                        .unwrap();
                    assert_eq!(out.code(), Some(1), "{program}, {count} refs of {table_of}");
                }
            }
        }
        run(ARKS, r, &["refs", "verify", "--strict"]);
    }
    assert!((0..=3).all(|levels| seen.contains(&levels)), "{seen:?}");
}

/// The tables of git and of arks are joined by either.
#[test]
#[ignore = "needs git 2.45 or later"]
fn refs_that_arks_adds_and_joins() {
    for kind in kinds("reftable") {
        let dir = made_by_git(kind, &names("refs/heads", 200, 50));
        let r = dir.path();
        for n in 0..5 {
            run(ARKS, r, &["branch", &format!("new{n}"), "main"]);
        }
        both_list(r, 206);
        run(ARKS, r, &["pack-refs", "--all"]);
        both_list(r, 206);
        run("git", r, &["branch", "by-git", "main"]);
        run("git", r, &["pack-refs"]);
        both_list(r, 207);
        run("git", r, &["gc", "-q", "--prune=now"]);
        both_list(r, 207);

        let dir = made_by_git(kind, &[]);
        for name in names("rel", 80, 50) {
            run(ARKS, dir.path(), &["tag", &name, "main"]);
        }
        both_list(dir.path(), 81);
    }
}

/// The first command in a new repository is a fetch of refs with long names.
#[test]
#[ignore = "needs git 2.45 or later"]
fn refs_that_arks_fetches() {
    for kind in kinds("reftable") {
        for count in [51, 53, 64, 65, 200] {
            let up = made_by_git(kind, &names("refs/heads", count, 50));
            let from = up.path().to_str().unwrap();
            for new in [true, false] {
                let dir = made_by_git(kind, &[]);
                let r = dir.path();
                let empty = TempDir::new().unwrap();
                let r = if new {
                    let object_format = format!("--object-format={}", kind.object_format);
                    let mut args = vec!["init", "-q", "--ref-format=reftable", &object_format];
                    if kind.bare {
                        args.push("--bare");
                    }
                    run("git", empty.path(), &args);
                    empty.path()
                } else {
                    r
                };
                let all = "+refs/heads/*:refs/remotes/o/*";
                run(ARKS, r, &["fetch", "-q", "--no-tags", from, all]);
                both_list(r, count + 1 + usize::from(!new));
                run("git", r, &["gc", "-q", "--prune=now"]);
                both_list(r, count + 1 + usize::from(!new));
            }
        }
    }
}

/// Migrated by arks, git works on, and back: with and without a commit of git in between.
#[test]
#[ignore = "needs git 2.45 or later"]
fn the_way_back_to_files() {
    for kind in kinds("files") {
        for commit in [false, true] {
            let dir = made_by_git(kind, &names("refs/heads", 200, 50));
            let r = dir.path();
            run(ARKS, r, &TO_REFTABLE);
            let back = ["refs", "migrate", "--ref-format=files"];
            let mut count = 201;
            if commit {
                let object = run("git", r, &["rev-parse", "main"]);
                let tree = run("git", r, &["rev-parse", "main^{tree}"]);
                let args = [
                    "commit-tree",
                    "-p",
                    object.trim(),
                    "-m",
                    "by git",
                    tree.trim(),
                ];
                let new = run("git", r, &args);
                run("git", r, &["update-ref", "refs/heads/by-git", new.trim()]);
                count += 1;
            }
            if commit && kind.reflogs {
                // git has written a reflog into the tables.
                let out = Command::new(ARKS)
                    .args(back)
                    .current_dir(r)
                    .env("ARKS_PERSONALITY", "git")
                    .output()
                    .unwrap();
                let said = String::from_utf8_lossy(&out.stderr);
                assert_eq!(out.status.code(), Some(128), "{said}");
                assert!(said.contains("would lose 1 reflog, "), "{said}");
                run(ARKS, r, &[&back[..], &["--no-reflog"]].concat());
            } else {
                run(ARKS, r, &back);
            }
            all_stays_after_gc(r, count);
        }
    }
}

/// The reflogs that git has written stay, whoever joins the tables.
#[test]
#[ignore = "needs git 2.45 or later"]
fn reflogs_of_git_stay() {
    for format in ["sha1", "sha256"] {
        let dir = TempDir::new().unwrap();
        let r = dir.path();
        let object_format = format!("--object-format={format}");
        let args = [
            "init",
            "-q",
            "-b",
            "main",
            "--ref-format=reftable",
            &object_format,
        ];
        run("git", r, &args);
        run("git", r, &["config", "maintenance.auto", "false"]);
        let commit = ["commit", "-q", "--allow-empty", "-m"];
        for n in 0..60 {
            let message = format!("commit number {n} {}", "with a long subject ".repeat(n % 7));
            run("git", r, &[&commit[..], &[&message]].concat());
            run("git", r, &["reset", "-q"]);
        }
        let logs = || run("git", r, &["reflog", "--all"]);
        let before = logs();
        assert!(before.lines().count() >= 180, "{before}");
        for n in 0..12 {
            run(ARKS, r, &["branch", &format!("b{n}")]);
            assert_eq!(logs(), before);
        }
        run(ARKS, r, &["pack-refs", "--all"]);
        assert_eq!(logs(), before);
        run(ARKS, r, &["refs", "verify", "--strict"]);
        run("git", r, &[&commit[..], &["after"]].concat());
        run("git", r, &["pack-refs"]);
        assert_eq!(logs().lines().count(), before.lines().count() + 2);
        both_list(r, 13);
    }
}
