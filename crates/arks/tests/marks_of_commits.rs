//! The mark of a commit: `%m`, the sign in front of the id, the one in `--graph`, and the
//! columns of `rev-list --count`.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats> (`%m`) and
//! <https://git-scm.com/docs/git-rev-list> (`--left-right`, `--cherry-mark`, `--left-only`,
//! `--boundary`, `--count`). Every row was measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// `t1` is on both sides, `m` on `main` and `t2` on `topic`; all of them come from `base`.
fn repository() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    ok(at, "init -q -b main", 0);
    let commit = |name: &str, time: u32| {
        fs::write(at.join(name), name).unwrap();
        ok(at, "add .", time);
        ok(at, &format!("commit -qm {name}"), time);
    };
    commit("base", 1);
    ok(at, "checkout -q -b topic", 1);
    commit("t1", 2);
    commit("t2", 5);
    ok(at, "checkout -q main", 5);
    commit("m", 3);
    ok(at, "cherry-pick topic~1", 4);
    dir
}

fn ok(dir: &Path, args: &str, time: u32) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
    command
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"));
    for who in ["AUTHOR", "COMMITTER"] {
        command
            .env(format!("GIT_{who}_NAME"), "A")
            .env(format!("GIT_{who}_EMAIL"), "a@example.com")
            .env(
                format!("GIT_{who}_DATE"),
                format!("{} +0000", 1_000_000_000 + time),
            );
    }
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// The lines of a command, without the spaces at their ends.
fn lines(dir: &Path, args: &str) -> Vec<String> {
    let out = ok(dir, args, 9);
    out.lines().map(|line| line.trim_end().into()).collect()
}

#[test]
fn a_format_has_the_mark_where_it_says_so() {
    let dir = repository();
    for (args, want) in [
        ("main...topic", &["> t2", "< t1", "< m", "> t1"][..]),
        (
            "--left-right main...topic",
            &["> t2", "< t1", "< m", "> t1"],
        ),
        (
            "--cherry-mark main...topic",
            &["> t2", "= t1", "< m", "= t1"],
        ),
        (
            "--left-right --cherry-mark main...topic",
            &["> t2", "= t1", "< m", "= t1"],
        ),
        ("--left-only main...topic", &["< t1", "< m"]),
        ("--boundary main..topic", &["> t2", "> t1", "- base"]),
        ("main", &["> t1", "> m", "> base"]),
    ] {
        for command in ["log", "log --graph"] {
            let got = lines(dir.path(), &format!("{command} --format=%m_%s {args}"));
            // `--graph` has other lines too, and its own signs in front.
            let got: Vec<_> = got
                .iter()
                .filter_map(|line| line.split_once('_'))
                .map(|(mark, name)| format!("{} {name}", mark.chars().last().unwrap()))
                .collect();
            let (mut got, mut want) = (got, want.to_vec());
            if command != "log" {
                got.sort();
                want.sort_unstable();
            }
            assert_eq!(got, want, "{command} {args}");
        }
    }
    assert_eq!(lines(dir.path(), "show -s --format=%m%s"), [">t1"]);
    assert_eq!(
        lines(dir.path(), "shortlog --format=%m%s topic~1..topic")[1],
        "      >t2"
    );
}

#[test]
fn the_mark_stands_before_the_id_and_in_the_graph() {
    let dir = repository();
    let signs = |args: &str| -> String {
        let all = lines(dir.path(), args);
        all.iter()
            .map(|line| line.chars().next().unwrap())
            .map(|sign| if sign.is_ascii_hexdigit() { '.' } else { sign })
            .collect()
    };
    for (options, before_the_id, in_the_graph) in [
        ("main...topic", "....", None),
        ("--left-right main...topic", "><<>", Some(['>', '<'])),
        ("--cherry-mark main...topic", "+=+=", Some(['*', '='])),
        (
            "--left-right --cherry-mark main...topic",
            ">=<=",
            Some(['>', '=']),
        ),
        ("--cherry-mark main..topic", "++", Some(['*', '*'])),
        ("--left-right main..topic", ">>", Some(['>', '>'])),
        ("--boundary main..topic", "..-", Some(['*', '*'])),
        ("--left-only main..topic", "", None),
    ] {
        assert_eq!(
            signs(&format!("rev-list {options}")),
            before_the_id,
            "{options}"
        );
        assert_eq!(
            signs(&format!("log --oneline {options}")),
            before_the_id,
            "{options}"
        );
        let Some([first, _]) = in_the_graph else {
            continue;
        };
        let graph = lines(dir.path(), &format!("log --oneline --graph {options}"));
        assert!(graph[0].starts_with(first), "{options}: {graph:?}");
        // The sign is in the lane, and not once more before the id.
        let id = graph[0].split(' ').nth(1).unwrap();
        assert!(id.starts_with(|c: char| c.is_ascii_hexdigit()), "{graph:?}");
    }
    let graph = lines(dir.path(), "log --oneline --graph --boundary main..topic");
    assert!(graph[2].starts_with("o "), "{graph:?}");
}

#[test]
fn a_count_has_a_column_for_each_mark() {
    let dir = repository();
    for (options, want) in [
        ("main...topic", "4"),
        ("--left-right main...topic", "2\t2"),
        ("--cherry-mark main...topic", "2\t2"),
        ("--left-right --cherry-mark main...topic", "1\t1\t2"),
        ("--left-right main..topic", "0\t2"),
        // The commit of the boundary counts on the left.
        ("--left-right --boundary main...topic", "3\t2"),
        ("--left-right --cherry-mark main..topic", "0\t2\t0"),
        ("--cherry-mark main..topic", "2\t0"),
    ] {
        assert_eq!(
            ok(dir.path(), &format!("rev-list --count {options}"), 9),
            format!("{want}\n"),
            "{options}"
        );
    }
}

#[test]
fn the_option_cherry_leaves_merges_out() {
    let dir = repository();
    ok(dir.path(), "checkout -q -b merged", 6);
    ok(dir.path(), "merge -q -m merge topic", 6);
    let got = lines(dir.path(), "log --cherry --format=%s main...merged");
    assert_eq!(got, ["t2", "t1"]);
    assert_eq!(
        ok(dir.path(), "rev-list --count --cherry main...merged", 9),
        "2\t0\n"
    );
}

/// The commits that `-n` leaves out count as boundary commits when a shown one has them as its
/// parent (#1941).
#[test]
fn a_number_of_commits_has_its_boundary() {
    let dir = repository();
    for (args, want) in [
        ("-1 --boundary main", &["> t1", "- m"][..]),
        ("-2 --boundary main", &["> t1", "> m", "- base"]),
        ("-3 --boundary main", &["> t1", "> m", "> base"]),
        ("--skip=1 -1 --boundary main", &["> m", "- base"]),
        ("-1 --boundary topic..main", &["> t1", "- m"]),
        (
            "-2 --boundary main...topic",
            &["> t2", "< t1", "- m", "- t1"],
        ),
        ("-1 --boundary --reverse main", &["- m", "> t1"]),
        ("-1 main", &["> t1"]),
    ] {
        let got = ok(dir.path(), &format!("log --format=%m_%s {args}"), 9);
        let got = got.replace('_', " ");
        assert_eq!(got.lines().collect::<Vec<_>>(), want, "{args}");
    }
    let count = "rev-list --count -1 --boundary main";
    assert_eq!(lines(dir.path(), count), ["2"]);
}

/// Every parent that is not shown is one, whatever leaves it out; the last one found is first.
#[test]
fn a_filter_and_a_path_have_a_boundary() {
    let dir = repository();
    for (args, want) in [
        ("--boundary main -- m", &["> m", "- base"][..]),
        ("--boundary --grep=1 main", &["> t1", "- m"]),
        ("--boundary --reverse --grep=1 main", &["- m", "> t1"]),
        (
            "--boundary --since=2001-09-09T01:46:44Z main",
            &["> t1", "- m"],
        ),
        (
            "--boundary --topo-order main...topic",
            &["> t2", "> t1", "< t1", "< m", "- base"],
        ),
        (
            "--boundary main...topic",
            &["> t2", "< t1", "< m", "> t1", "- base"],
        ),
    ] {
        let got = ok(dir.path(), &format!("log --format=%m_%s {args}"), 9);
        let got = got.replace('_', " ");
        assert_eq!(got.lines().collect::<Vec<_>>(), want, "{args}");
    }
    let count = "rev-list --count --left-right --boundary main~1...main";
    assert_eq!(lines(dir.path(), count), ["1\t1"]);
}
