//! `of_both_sides` gives the answer that the ids of all commits give.

use super::{of_both_sides, of_commit};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

fn git(root: &Path, args: &[&str], input: &str) -> String {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("no-config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{args:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// Numbers in the same order in each run.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % end
    }
}

/// Two names that are the same without their spaces are among them.
const PATHS: [&str; 6] = ["a", "b c", "bc", "d/e", "f", "g"];

/// One change of the tree: content, mode, link, binary content, submodule, deletion or rename.
fn change(n: &mut Numbers, files: &mut HashMap<&'static str, (String, usize)>, text: &mut String) {
    let path = PATHS[n.below(PATHS.len())];
    if n.below(6) == 0 && files.remove(path).is_some() {
        let _ = writeln!(text, "D {path}");
        return;
    }
    if n.below(8) == 0
        && let Some(file) = files.remove(path)
    {
        let to = PATHS[n.below(PATHS.len())];
        let _ = writeln!(text, "D {path}");
        let _ = writeln!(text, "M {} {} {to}", file.0, name(file.1));
        files.insert(to, file);
        return;
    }
    let which = n.below(4);
    let (mode, content) = match (n.below(8), files.get(path)) {
        (0, _) => ("120000", 3),
        (1, _) => ("160000", 10 + which),
        (2 | 3, Some((mode, content))) if *content < 10 => {
            let other = if mode == "100644" { "100755" } else { "100644" };
            (other, *content)
        }
        (4, _) => ("100755", which),
        _ => ("100644", which),
    };
    let _ = writeln!(text, "M {mode} {} {path}", name(content));
    files.insert(path, (mode.to_string(), content));
}

/// The four contents are blobs, the submodules have commits that are not there.
fn name(content: usize) -> String {
    if content < 10 {
        format!(":{}", content + 1)
    } else {
        format!("{content}").repeat(20)
    }
}

/// `count` commits on `branch`. Each seventh is empty; the first has no parent when `root`.
fn branch(n: &mut Numbers, branch: &str, root: bool, count: usize, text: &mut String) {
    let mut files = HashMap::new();
    for i in 0..count {
        let mark = if branch == "base" { "mark :90\n" } else { "" };
        let _ = writeln!(
            text,
            "commit refs/heads/{branch}\n{mark}committer T <t@example.com> 1700000000 +0000\ndata 1\nx"
        );
        if i == 0 && !root {
            let _ = writeln!(text, "from :90");
        }
        if i == 0 {
            let _ = writeln!(text, "deleteall");
        }
        if i % 7 != 3 {
            for _ in 0..=n.below(2) {
                change(n, &mut files, text);
            }
        }
    }
}

#[test]
fn commits_with_other_paths_have_other_ids() {
    let mut equal = 0;
    for seed in 0..6 {
        let dir = tempfile::TempDir::new().unwrap();
        git(dir.path(), &["init", "-q", "-b", "none"], "");
        let mut n = Numbers(seed);
        let mut text = String::new();
        for (mark, content) in ["1\n2\n3\n", "1\n2 \n3\n", "z\0\n", "f"].iter().enumerate() {
            let size = content.len();
            let _ = writeln!(text, "blob\nmark :{}\ndata {size}\n{content}", mark + 1);
        }
        branch(&mut n, "base", true, 1, &mut text);
        branch(&mut n, "left", false, 60, &mut text);
        branch(&mut n, "right", seed % 2 == 0, 60, &mut text);
        git(dir.path(), &["fast-import", "--quiet", "--force"], &text);

        let repo = Repository::discover(dir.path()).unwrap();
        let side = |branch: &str| -> Vec<Oid> {
            let list = git(dir.path(), &["rev-list", branch], "");
            list.lines().map(|l| Oid::from_hex(l).unwrap()).collect()
        };
        let (left, right) = (side("left"), side("right"));
        let id = |oid: &Oid| {
            let commit = crate::cmd::log_format::read_commit(&repo, oid).unwrap();
            of_commit(&repo, &commit).unwrap().unwrap()
        };
        let some = of_both_sides(&repo, &left, &right).unwrap();
        for (side, against) in [(&left, &right), (&right, &left)] {
            let all: HashSet<String> = against.iter().map(id).collect();
            let few: HashSet<&String> = against.iter().filter_map(|c| some.get(c)).collect();
            for c in side {
                let there = some.get(c).is_some_and(|id| few.contains(id));
                assert_eq!(there, all.contains(&id(c)), "seed {seed}: {}", c.to_hex());
                equal += usize::from(there);
            }
        }
    }
    assert!(
        equal > 50,
        "the histories have too few equal changes: {equal}"
    );
}
