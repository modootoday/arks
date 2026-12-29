//! `arks remote` changes only the lines of a configuration file that its change is about, and
//! finds them wherever git finds them. Every row runs with stock Git too, on a copy of its own.
//! Cite: <https://git-scm.com/docs/git-remote>, <https://git-scm.com/docs/git-config#_syntax>.

use std::fs;

use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");
const O: &str = "[remote \"o\"]\n\turl = u1\n\tfetch = +refs/heads/*:refs/remotes/o/*\n";

struct Repo {
    dir: TempDir,
}

/// What a command leaves: exit code, output, messages, the two files, the refs.
type Left = (i32, String, String, Vec<u8>, Vec<u8>, String);

impl Repo {
    fn new(config: &[u8], refs: &[&str]) -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::write(repo.dir.path().join("global"), "").unwrap();
        repo.git(&["init", "-q", "-b", "main", "."]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        for name in refs {
            match name.split_once(" -> ") {
                Some((name, target)) => repo.git(&["symbolic-ref", name, target]),
                None => repo.git(&["update-ref", name, "HEAD"]),
            }
        }
        let core = b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n";
        fs::write(repo.config(), [&core[..], config].concat()).unwrap();
        repo
    }

    fn config(&self) -> std::path::PathBuf {
        self.dir.path().join(".git/config")
    }

    fn global(&self) -> std::path::PathBuf {
        self.dir.path().join("global")
    }

    fn command(&self, program: &str, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(program);
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR"] {
            command.env_remove(name);
        }
        command
            .args(args)
            .current_dir(self.dir.path())
            .env("ARKS_PERSONALITY", "git")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.global())
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) {
        let out = self.command("git", args);
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn refs(&self) -> String {
        let format = "--format=%(refname) %(symref)";
        let out = self.command("git", &["for-each-ref", format]);
        String::from_utf8(out.stdout).unwrap()
    }

    fn after(&self, program: &str, args: &[&str]) -> Left {
        let out = self.command(program, args);
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            fs::read(self.config()).unwrap(),
            fs::read(self.global()).unwrap(),
            self.refs(),
        )
    }
}

const REFS: &[&str] = &[
    "refs/remotes/o/main",
    "refs/remotes/o/HEAD -> refs/remotes/o/main",
    "refs/remotes/w/x",
];

/// Runs `args`, words with a space between them, with both programs.
fn as_git(config: &[u8], args: &str) {
    let args: Vec<&str> = args.split(' ').collect();
    let git = Repo::new(config, REFS).after("git", &args);
    let arks = Repo::new(config, REFS).after(ARKS, &args);
    let shown = String::from_utf8_lossy(config);
    let text = |left: &Left| String::from_utf8_lossy(&left.3).into_owned();
    assert_eq!(text(&arks), text(&git), "{args:?} with\n{shown}");
    assert_eq!(arks, git, "{args:?} with\n{shown}");
}

const CHANGES: &[&str] = &[
    "remote add n z",
    "remote set-url o z",
    "remote set-url --add o z",
    "remote set-url --push o z",
    "remote set-branches o a b",
    "remote set-branches --add o a",
    "remote rename o q",
    "remote remove o",
];

#[test]
fn a_change_leaves_all_other_lines_as_they_are() {
    let shapes = [
        // A value over two lines.
        "[remote \"o\"]\n\turl = u\\\n1\n\tfetch = +refs/heads/*:\\\nrefs/remotes/o/*\n[a]\n\tb = \"x ; y\" \n",
        // An entry in the line of its header.
        "[remote \"o\"] url = u1\n\tfetch = +refs/heads/*:refs/remotes/o/*\n[branch \"side\"] remote = o\n",
        // Comments behind the last entry.
        "# top\n[remote \"o\"] # head\n\t; in\n\turl = u1 # after\n\tfetch = +refs/heads/*:refs/remotes/o/*\n\t# last\n\n# far\n[a]\n\tb = c\n",
        // An entry that is no part of the change between two that are.
        "[branch \"m\"]\n\tremote = o\n\tmerge = refs/heads/m\n\trebase = true\n[remote \"o\"]\n\turl = u1\n\tprune\n\tfetch = +refs/heads/*:refs/remotes/o/*\n\ttagOpt = --no-tags\n",
        "[remote.o]\n\turl = u1\n\tfetch = +refs/heads/*:refs/remotes/o/*\n",
        "[remote \"o\"]\r\n\turl = u1\r\n\tfetch = +refs/heads/*:refs/remotes/o/*\r\n[a]\r\n\tb = c\r\n",
        // No line end at the end.
        "[remote \"o\"]\n\turl = u1\n\tfetch = +refs/heads/*:refs/remotes/o/*",
        // The section twice.
        "[remote \"o\"]\n\turl = u1\n[a]\n\tb = c\n[remote \"o\"]\n\tfetch = +refs/heads/*:refs/remotes/o/*\n",
    ];
    for shape in shapes {
        for args in CHANGES {
            as_git(shape.as_bytes(), args);
        }
    }
}

#[test]
fn bytes_that_are_no_utf8_stay() {
    let config = [O.as_bytes(), b"# caf\xe9\n[a]\n\tb = \xb1\xe8\n"].concat();
    for args in CHANGES {
        as_git(&config, args);
    }
}

#[test]
fn one_of_several_urls_is_changed_by_a_pattern() {
    let two = "[remote \"o\"]\n\turl = u1\n\turl = u2\n\tpushurl = p1\n\tpushurl = p2\n";
    for args in [
        "remote set-url o z",
        "remote set-url o z u1",
        "remote set-url o z u.",
        "remote set-url o z u(2|3)+$",
        "remote set-url o z U1",
        "remote set-url o z [",
        "remote set-url o z !u1",
        "remote set-url --push o z p1",
        "remote set-url --push o z p",
        "remote set-url --delete o 1$",
        "remote set-url --delete o u",
        "remote set-url --delete o !u1",
        "remote set-url --delete o [",
        "remote set-url --delete o nothere",
        "remote set-url --delete --push o p.",
    ] {
        as_git(two.as_bytes(), args);
    }
}

#[test]
fn settings_that_name_the_remote_follow_it() {
    let default = format!("[remote]\n\tpushDefault = o\n{O}");
    let push = format!("{O}[branch \"m\"]\n\tremote = w\n\tpushRemote = o\n\trebase = true\n");
    let two = format!("{O}[branch \"m\"]\n\tremote = w\n\tremote = o\n");
    let two_merges = format!(
        "{O}[branch \"m\"]\n\tremote = o\n\tmerge = refs/heads/a\n\tmerge = refs/heads/b\n"
    );
    for config in [default, push, two, two_merges] {
        for args in ["remote rename o q", "remote remove o"] {
            as_git(config.as_bytes(), args);
        }
    }
}

#[test]
fn a_remote_without_a_url_is_a_remote() {
    for config in [
        "[remote \"o\"]\n\tfetch = +refs/heads/*:refs/remotes/o/*\n",
        "[remote \"o\"]\n\tpushurl = p1\n",
        "[remote \"o\"]\n\tprune = true\n",
    ] {
        for args in CHANGES.iter().chain(&[
            "remote",
            "remote -v",
            "remote add o z",
            "remote get-url o",
            "remote get-url --push --all o",
        ]) {
            as_git(config.as_bytes(), args);
        }
    }
}

#[test]
fn only_a_remote_of_the_repository_is_changed() {
    for args in CHANGES
        .iter()
        .chain(&["remote", "remote -v", "remote add o z"])
    {
        let left = ["git", ARKS].map(|program| {
            let repo = Repo::new(b"", REFS);
            fs::write(repo.global(), O).unwrap();
            let words: Vec<&str> = args.split(' ').collect();
            repo.after(program, &words)
        });
        assert_eq!(left[1], left[0], "{args}");
    }
}

#[test]
fn urls_are_shown_as_they_are_used() {
    let instead = format!("{O}[url \"zz/\"]\n\tinsteadOf = u\n");
    let push = format!("{O}[url \"zz/\"]\n\tpushInsteadOf = u\n");
    let filter = format!("{O}\tpartialCloneFilter = blob:none\n");
    let nested = format!("[remote \"o/a\"]\n\turl = u2\n{O}");
    for config in [instead, push, filter, nested] {
        for args in [
            "remote",
            "remote -v",
            "remote get-url o",
            "remote get-url --push o",
        ] {
            as_git(config.as_bytes(), args);
        }
    }
}

#[test]
fn a_mirror_and_other_refspecs() {
    let mirror = "[remote \"o\"]\n\turl = u1\n\tfetch = +refs/*:refs/*\n\tmirror = true\n";
    let special = format!(
        "{O}\tfetch = ^refs/heads/no\n\tfetch = +refs/heads/a:refs/remotes/o/a\n\tfetch = refs/tags/*:refs/x/*\n"
    );
    let shared =
        format!("{O}[remote \"w\"]\n\turl = w\n\tfetch = +refs/heads/main:refs/remotes/o/main\n");
    for config in [mirror, &special, &shared] {
        for args in CHANGES {
            as_git(config.as_bytes(), args);
        }
    }
}

#[test]
fn the_case_of_the_section_counts() {
    let config = O.replace("remote", "REMOTE");
    for args in ["remote rename o q", "remote remove o"] {
        as_git(config.as_bytes(), args);
    }
}

/// As git 2.56.1. 2.43.0 takes these names.
#[test]
fn a_name_within_another_remote_is_refused() {
    let config = format!("{O}[remote \"a/b\"]\n\turl = u\n");
    for (name, why) in [
        ("o/b", "'o/b' is a subset of existing remote 'o'"),
        ("a", "'a' is a superset of existing remote 'a/b'"),
    ] {
        let repo = Repo::new(config.as_bytes(), &[]);
        let before = fs::read(repo.config()).unwrap();
        let (code, _, err, after, ..) = repo.after(ARKS, &["remote", "add", name, "z"]);
        assert_eq!((code, err), (128, format!("fatal: remote name {why}\n")));
        assert_eq!(after, before);
    }
    let repo = Repo::new(config.as_bytes(), &[]);
    assert_eq!(repo.after(ARKS, &["remote", "add", "ob", "z"]).0, 0);
}

/// As git 2.56.1: the section has the new name then, the refs and all other settings the old one.
/// 2.43.0 writes over the ref.
#[test]
fn rename_keeps_a_ref_that_is_in_the_way() {
    let there = "refs/remotes/w/main': reference already exists";
    let above =
        "refs/remotes/w/HEAD': 'refs/remotes/w' exists; cannot create 'refs/remotes/w/HEAD'";
    let link = "refs/remotes/w/HEAD': dangling symref already exists";
    for (in_the_way, why) in [
        ("refs/remotes/w/main", there),
        ("refs/remotes/w", above),
        ("refs/remotes/w/HEAD -> refs/remotes/w/none", link),
    ] {
        let refs = [REFS[0], REFS[1], in_the_way];
        let repo = Repo::new(
            format!("{O}[branch \"m\"]\n\tremote = o\n").as_bytes(),
            &refs,
        );
        let before = repo.refs();
        let (code, _, err, config, _, after) = repo.after(ARKS, &["remote", "rename", "o", "w"]);
        assert_eq!(code, 128, "{err}");
        let start = "error: renaming remote references failed: cannot lock ref '";
        assert!(err.starts_with(&format!("{start}{why}\n")), "{err}");
        assert_eq!(after, before);
        let config = String::from_utf8(config).unwrap();
        let section = O.replace("\"o\"", "\"w\"");
        assert!(
            config.ends_with(&format!("{section}[branch \"m\"]\n\tremote = o\n")),
            "{config}"
        );
    }
}

/// As git 2.56.1: all refs of the remote stay, and its section with them. The branches do not
/// follow it any more. 2.43.0 keeps the section too, and deletes the refs that are not locked.
#[test]
fn remove_keeps_the_section_when_a_ref_is_locked() {
    let own = "refs/remotes/o/main";
    let head = "refs/remotes/o/HEAD";
    for (packed, lock) in [
        (false, own),
        (true, own),
        (false, head),
        (false, "packed-refs"),
        (true, "packed-refs"),
    ] {
        let config = format!("{O}[branch \"m\"]\n\tremote = o\n\tmerge = refs/heads/m\n");
        let repo = Repo::new(config.as_bytes(), &[REFS[0], "refs/remotes/o/a", REFS[1]]);
        if packed {
            repo.git(&["pack-refs", "--all"]);
        }
        let path = repo.dir.path().join(format!(".git/{lock}.lock"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        let before = repo.refs();
        let (code, out, err, config, _, after) = repo.after(ARKS, &["remote", "remove", "o"]);
        assert_eq!((code, out.as_str()), (1, ""), "{lock}: {err}");
        assert!(
            err.starts_with("error: could not delete references: "),
            "{err}"
        );
        let named = err.replace('\\', "/");
        assert!(
            named.contains(&format!("{lock}.lock': File exists")),
            "{err}"
        );
        assert_eq!(after, before, "{lock}");
        let config = String::from_utf8(config).unwrap();
        assert!(config.ends_with(O), "{lock}: {config}");

        // The same command does the rest when the lock is gone.
        fs::remove_file(&path).unwrap();
        let (code, _, err, config, _, after) = repo.after(ARKS, &["remote", "remove", "o"]);
        assert_eq!((code, err.as_str()), (0, ""), "{lock}");
        assert_eq!(after, "refs/heads/main \n", "{lock}");
        assert!(!String::from_utf8(config).unwrap().contains("[remote"));
    }
}

/// The branches that stay are named also when a ref cannot go, and git 2.56.1 names a ref that
/// is the only one.
#[test]
fn remove_names_the_branches_that_stay() {
    let both = "[remote \"o\"]\n\turl = u\n\tfetch = +refs/heads/*:refs/remotes/o/*\n\
                \tfetch = +refs/heads/*:refs/heads/*\n";
    let note = "Note: A branch outside the refs/remotes/ hierarchy was not removed;\n\
                to delete it, use:\n  git branch -d main\n";
    as_git(both.as_bytes(), "remote remove o");
    let repo = Repo::new(both.as_bytes(), &[REFS[0]]);
    let lock = repo.dir.path().join(".git/refs/remotes/o/main.lock");
    fs::write(lock, "").unwrap();
    let (code, _, err, ..) = repo.after(ARKS, &["remote", "remove", "o"]);
    assert_eq!(code, 1, "{err}");
    let start = "error: could not delete reference refs/remotes/o/main: cannot lock ref ";
    assert!(err.starts_with(start) && err.ends_with(note), "{err}");
}

/// More refs than a process may have files open, loose and packed.
#[cfg(unix)]
#[test]
fn a_remote_with_many_refs_is_removed() {
    for packed in [false, true] {
        let repo = Repo::new(O.as_bytes(), &[]);
        let refs = "h=$(git rev-parse HEAD) && i=0 && while [ $i -lt 400 ]; do \
                    echo \"create refs/remotes/o/b$i $h\"; i=$((i+1)); done | git update-ref --stdin";
        let out = repo.command("sh", &["-ec", refs]);
        assert!(out.status.success(), "{out:?}");
        if packed {
            repo.git(&["pack-refs", "--all"]);
        }
        let remove = "ulimit -n 100; exec \"$0\" remote remove o";
        let out = repo.command("sh", &["-ec", remove, ARKS]);
        assert!(out.status.success(), "packed {packed}: {out:?}");
        assert_eq!(repo.refs(), "refs/heads/main \n", "packed {packed}");
    }
}
