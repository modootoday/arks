//! The index entry of a file that a command writes has the size, the times and the number of the
//! file: stock git compares them all, and `reset --keep` refuses a file that does not fit.
//! Cite: <https://git-scm.com/docs/gitformat-index>, <https://git-scm.com/docs/git-reset>.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn output(program: &str, dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
    }
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = output("git", dir, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

/// `main` changes `c` and `d/k` in its last commit, `side` changes `c` in another line, and is in
/// `../mail` too. `clash` changes the line that `main` changes.
fn repo(outer: &Path) -> PathBuf {
    let dir = outer.join("r");
    fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["config", "maintenance.auto", "false"]);
    let put = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
    let commit = || {
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "-m", "c"]);
    };
    let text = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n{last}\n");
    fs::create_dir(dir.join("d")).unwrap();
    put("c", &text("1", "9"));
    put("d/k", "one\n");
    put("same", "same\n");
    put("mode", "mode\n");
    #[cfg(unix)]
    std::os::unix::fs::symlink("same", dir.join("link")).unwrap();
    commit();
    git(&dir, &["checkout", "-q", "-b", "side"]);
    put("c", &text("1", "side"));
    commit();
    let mail = git(&dir, &["format-patch", "--stdout", "-1"]);
    fs::write(outer.join("mail"), mail).unwrap();
    git(&dir, &["checkout", "-q", "-b", "clash", "main"]);
    put("c", &text("clash", "9"));
    commit();
    git(&dir, &["checkout", "-q", "main"]);
    put("c", &text("main", "9"));
    put("d/k", "two\n");
    commit();
    dir
}

#[test]
fn stock_git_takes_a_written_file_as_unchanged() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    // What comes before, and the command.
    let rows: [(&str, &[&str]); 8] = [
        ("", &["reset", "-q", "--hard", "HEAD"]),
        ("edit", &["stash", "-q"]),
        ("", &["am", "-q", "../mail"]),
        ("", &["am", "-q", "-3", "../mail"]),
        ("rebase", &["rebase", "--abort"]),
        ("", &["checkout", "-q", "-f", "side"]),
        ("copy", &["clone", "-q", ".", "../copy"]),
        (
            "copy",
            &["worktree", "add", "-q", "--detach", "../copy", "side"],
        ),
    ];
    for (i, (before, args)) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let outer = outer.path().join(format!("{name}{i}"));
            let mut dir = repo(&outer);
            if *before == "edit" {
                fs::write(dir.join("c"), "edit\n").unwrap();
            } else if *before == "rebase" {
                let stopped = output("git", &dir, &["rebase", "clash"]);
                assert_eq!(stopped.status.code(), Some(1));
            }
            let out = output(program, &dir, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            if *before == "copy" {
                dir = outer.join("copy");
            }
            let named = git(&dir, &["diff-files", "--name-only"]);
            let keep = output("git", &dir, &["reset", "-q", "--keep", "HEAD^"]);
            let status = git(&dir, &["status", "--porcelain"]);
            (named, keep.status.code(), status)
        });
        assert_eq!(got, expected, "{args:?}");
        assert_eq!(got, (String::new(), Some(0), String::new()), "{args:?}");
    }
}

/// `checkout` and `restore` with a path write the file, or the link, and its record.
#[test]
fn a_restored_file_has_its_record() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let rows: [&[&str]; 6] = [
        &["checkout", "-q", "side", "--", "c"],
        &["checkout", "-q", "--", "c"],
        &["restore", "c"],
        &["restore", "-s", "side", "--staged", "--worktree", "c"],
        &["checkout", "-q", "side", "--", "."],
        &["restore", "."],
    ];
    for (i, args) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = repo(&outer.path().join(format!("{name}{i}")));
            fs::write(dir.join("c"), "edit\n").unwrap();
            #[cfg(unix)]
            if args.contains(&".") {
                fs::remove_file(dir.join("link")).unwrap();
                std::os::unix::fs::symlink("mode", dir.join("link")).unwrap();
            }
            let out = output(program, &dir, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            let named = git(&dir, &["diff-files", "--name-only"]);
            (named, git(&dir, &["status", "--porcelain"]))
        });
        assert_eq!(got, expected, "{args:?}");
        assert_eq!(got.0, "", "{args:?}");
    }
}

/// `restore -s <commit>` writes another content than the index has, and the entry keeps its record.
/// With the old content and the old time put back, the file is unedited again.
#[test]
fn an_entry_keeps_its_record_beside_another_content() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let rows: [&[&str]; 6] = [
        &["read-tree", "-m", "-u", "HEAD", "side"],
        &["read-tree", "-m", "-u", "side"],
        &["apply", "--index", "../change"],
        &["apply", "--3way", "../change"],
        &["reset", "-q", "--keep", "side"],
        &["reset", "-q", "--merge", "side"],
    ];
    for (i, args) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let outer = outer.path().join(format!("{name}{i}"));
            let dir = repo(&outer);
            let change = git(&dir, &["diff", "main", "side", "--", "c"]);
            fs::write(outer.join("change"), change).unwrap();
            // The number and the change time of the file are other ones.
            git(&dir, &["config", "core.checkStat", "minimal"]);
            git(&dir, &["config", "core.trustctime", "false"]);
            let content = fs::read(dir.join("c")).unwrap();
            let set_time = || {
                let file = fs::File::options().append(true).open(dir.join("c"));
                file.unwrap().set_modified(old).unwrap();
            };
            set_time();
            git(&dir, &["update-index", "--refresh"]);
            let out = output(program, &dir, &["restore", "-s", "side", "c"]);
            assert!(out.status.success(), "{program}: {out:?}");
            let restored = records(&dir);
            fs::write(dir.join("c"), content).unwrap();
            set_time();
            let out = output(program, &dir, args);
            assert_eq!(out.status.code(), Some(0), "{program} {args:?}: {out:?}");
            (restored, fs::read(dir.join("c")).unwrap())
        });
        assert_eq!(got, expected, "{args:?}");
    }
}

/// `reset` without a path writes no file. An unedited file stays known as such.
/// By default the number of the file and its change time count too: the old content and its time do
/// not make the file the one of the entry again, also in the same second.
#[cfg(unix)]
#[test]
fn a_restored_file_is_a_new_one() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let rows: [&[&str]; 9] = [
        &["read-tree", "-m", "-u", "HEAD", "side"],
        &["read-tree", "-m", "-u", "side"],
        &["apply", "--index", "../change"],
        &["apply", "--3way", "../change"],
        &["reset", "-q", "--keep", "side"],
        &["reset", "-q", "--merge", "side"],
        &["checkout-index", "c"],
        &["checkout-index", "-u", "-a"],
        &["diff-index", "--quiet", "HEAD"],
    ];
    for (i, args) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let outer = outer.path().join(format!("{name}{i}"));
            let dir = repo(&outer);
            let change = git(&dir, &["diff", "main", "side", "--", "c"]);
            fs::write(outer.join("change"), change).unwrap();
            let content = fs::read(dir.join("c")).unwrap();
            let set_time = || {
                let file = fs::File::options().append(true).open(dir.join("c"));
                file.unwrap().set_modified(old).unwrap();
            };
            set_time();
            git(&dir, &["update-index", "--refresh"]);
            // As long as it is open, no other file gets its number.
            let before = fs::File::open(dir.join("c")).unwrap();
            let out = output(program, &dir, &["restore", "-s", "side", "c"]);
            assert!(out.status.success(), "{program}: {out:?}");
            fs::write(dir.join("c"), &content).unwrap();
            set_time();
            let out = output(program, &dir, args);
            drop(before);
            assert_ne!(out.status.code(), Some(0), "{program} {args:?}: {out:?}");
            assert_eq!(fs::read(dir.join("c")).unwrap(), content, "{program}");
            (out.status.code(), records(&dir))
        });
        assert_eq!(got, expected, "{args:?}");
    }
}

#[test]
fn a_mixed_reset_keeps_the_records() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
        let dir = repo(&outer.path().join(name));
        let out = output(program, &dir, &["reset", "-q", "HEAD^"]);
        assert!(out.status.success(), "{program}: {out:?}");
        git(&dir, &["diff-files", "--name-only"])
    });
    assert_eq!(got, expected);
    assert_eq!(got, "c\nd/k\n");
}

/// The entries of the index with the size and whether there is a time, and what `diff-files` names.
fn records(dir: &Path) -> String {
    let listed = git(dir, &["ls-files", "--debug"]);
    let mut out = String::new();
    for line in listed.lines() {
        let field = |name: &str| line.trim_start().strip_prefix(name).map(str::trim_start);
        if let Some(time) = field("mtime:") {
            out.push_str(if time == "0:0" { " no time" } else { " time" });
        } else if let Some(rest) = field("size:") {
            out.push_str(&format!(" {}", rest.split_whitespace().next().unwrap()));
        } else if !line.starts_with(' ') {
            out.push_str(&format!("\n{line}"));
        }
    }
    out + "\n" + &git(dir, &["diff-files", "--name-only"])
}

/// A `reset` that writes no file keeps the record of each entry that stays, and records the other
/// files that have the content of their entry. All others have no record.
#[test]
fn a_reset_records_the_files_that_fit() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let text = |first: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n9\n");
    // The content of `c`, whether it is staged, and the command. `main` is the content of `HEAD`,
    // `1` the one of the commit before.
    let rows: [(&str, bool, &[&str]); 15] = [
        ("main", false, &["reset", "-q"]),
        ("main", false, &["reset", "-q", "--", "c"]),
        ("main", false, &["reset", "-q", "HEAD^", "--", "."]),
        ("main", false, &["reset", "-q", "--no-refresh"]),
        ("edit", false, &["reset", "-q", "--", "c"]),
        ("edit", true, &["reset", "-q", "--", "c"]),
        ("edit", true, &["reset", "-q"]),
        ("1", false, &["reset", "-q", "HEAD^"]),
        ("1", false, &["reset", "-q", "HEAD^", "--", "c"]),
        ("1", false, &["reset", "-q", "--no-refresh", "HEAD^"]),
        ("1", true, &["reset", "-q", "-N", "HEAD^"]),
        ("edit", true, &["restore", "--staged", "c"]),
        ("edit", true, &["restore", "--staged", "."]),
        ("1", false, &["restore", "--staged", "-s", "HEAD^", "c"]),
        ("main", false, &["restore", "--staged", "c"]),
    ];
    for (i, (content, is_staged, args)) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = repo(&outer.path().join(format!("{name}{i}")));
            fs::write(dir.join("new"), "new\n").unwrap();
            git(&dir, &["add", "new"]);
            fs::write(dir.join("c"), text(content)).unwrap();
            if *is_staged {
                git(&dir, &["add", "c"]);
            }
            // `same` is touched, so its record does not fit.
            for path in ["c", "same"] {
                let path = dir.join(path);
                let file = fs::File::options().append(true).open(path).unwrap();
                file.set_modified(old).unwrap();
            }
            let out = output(program, &dir, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            records(&dir)
        });
        assert_eq!(got, expected, "{content}, {args:?}");
    }
}

/// `reset --hard` and what goes back to a commit like it write no file that has the content
/// already: a build would start from the beginning. An edit and another executable bit are taken
/// back.
#[test]
fn an_unedited_file_is_not_written_again() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    let rows: [&[&str]; 4] = [
        &["reset", "-q", "--hard"],
        &["reset", "-q", "--hard", "HEAD^"],
        &["stash", "-q"],
        &["rebase", "--abort"],
    ];
    for (i, args) in rows.iter().enumerate() {
        let [expected, got] = [("git", "g"), (ARKS, "a")].map(|(program, name)| {
            let dir = repo(&outer.path().join(format!("{name}{i}")));
            if args[0] == "rebase" {
                let stopped = output("git", &dir, &["rebase", "clash"]);
                assert_eq!(stopped.status.code(), Some(1));
            }
            let same = dir.join("same");
            let file = fs::File::options().append(true).open(&same).unwrap();
            file.set_modified(old).unwrap();
            drop(file);
            git(&dir, &["update-index", "-q", "--unmerged", "--refresh"]);
            if args[0] != "rebase" {
                fs::write(dir.join("c"), "edit\n").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(dir.join("mode"), fs::Permissions::from_mode(0o755))
                        .unwrap();
                }
            }
            let out = output(program, &dir, args);
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            let time = fs::metadata(&same).unwrap().modified().unwrap();
            (time == old, git(&dir, &["status", "--porcelain"]))
        });
        assert_eq!(got, expected, "{args:?}");
        assert_eq!(got, (true, String::new()), "{args:?}");
    }
}

/// A stopped merge or pick can be given up after a file that it wrote was put back.
#[test]
fn a_restored_file_does_not_stop_an_abort() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let rows: [(&str, &[&str]); 4] = [
        ("merge", &["checkout", "-q", "--", "same"]),
        ("merge", &["restore", "same"]),
        ("cherry-pick", &["checkout", "-q", "--", "same"]),
        ("cherry-pick", &["restore", "same"]),
    ];
    for (i, (how, put_back)) in rows.iter().enumerate() {
        for (program, name) in [("git", "g"), (ARKS, "a")] {
            let case = format!("{program}: {how}, {put_back:?}");
            let dir = repo(&outer.path().join(format!("{name}{i}")));
            // `c` stops the command, and `same` is taken from the other side.
            git(&dir, &["checkout", "-q", "clash"]);
            fs::write(dir.join("same"), "clash\n").unwrap();
            git(&dir, &["commit", "-q", "--amend", "-a", "-m", "clash"]);
            git(&dir, &["checkout", "-q", "main"]);
            let stopped = output(program, &dir, &[how, "clash"]);
            assert_eq!(stopped.status.code(), Some(1), "{case}: {stopped:?}");
            fs::remove_file(dir.join("same")).unwrap();
            let out = output(program, &dir, put_back);
            assert!(out.status.success(), "{case}: {out:?}");
            assert_eq!(fs::read(dir.join("same")).unwrap(), b"clash\n", "{case}");
            let out = output(program, &dir, &[how, "--abort"]);
            assert_eq!(out.status.code(), Some(0), "{case}: {out:?}");
            assert_eq!(fs::read(dir.join("same")).unwrap(), b"same\n", "{case}");
            assert_eq!(git(&dir, &["status", "--porcelain"]), "", "{case}");
        }
    }
}

/// Without a record, a file that the way back has to write counts as edited. Then nothing changes,
/// and what is staged beside it stays.
#[test]
fn an_abort_over_a_file_without_a_record_keeps_what_is_staged() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    for (program, name) in [("git", "g"), (ARKS, "a")] {
        let dir = repo(&outer.path().join(name));
        // The first commit changes `mode`, and the second one stops in `c`.
        git(&dir, &["checkout", "-q", "-b", "topic", "HEAD^"]);
        for (path, text) in [("mode", "topic\n"), ("c", "topic\n")] {
            fs::write(dir.join(path), text).unwrap();
            git(&dir, &["commit", "-q", "-a", "-m", path]);
        }
        git(&dir, &["checkout", "-q", "main"]);
        let stopped = output(program, &dir, &["cherry-pick", "main..topic"]);
        assert_eq!(stopped.status.code(), Some(1), "{program}: {stopped:?}");
        git(&dir, &["read-tree", "HEAD"]);
        fs::write(dir.join("d/k"), "staged\n").unwrap();
        git(&dir, &["add", "d/k"]);
        let out = output(program, &dir, &["cherry-pick", "--abort"]);
        assert_eq!(out.status.code(), Some(128), "{program}: {out:?}");
        let staged = git(&dir, &["show", ":d/k"]);
        assert_eq!(staged, "staged\n", "{program}");
        assert_eq!(fs::read(dir.join("d/k")).unwrap(), b"staged\n", "{program}");
        assert_eq!(fs::read(dir.join("mode")).unwrap(), b"topic\n", "{program}");
    }
}

/// `read-tree HEAD` leaves entries without a record. `checkout-index` takes no such file as up to
/// date, records what it writes with `-u`, and leaves the index alone when it ends with an error.
#[test]
fn checkout_index_records_what_it_writes() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let outer = TempDir::new().unwrap();
    let rows: [(&[&str], i32, bool); 5] = [
        (&["c"], 1, false),
        (&["-u", "c"], 1, false),
        (&["-f", "c"], 0, false),
        (&["-f", "-u", "c"], 0, true),
        (&["-f", "-u", "c", "missing"], 1, false),
    ];
    for (i, (args, code, is_recorded)) in rows.into_iter().enumerate() {
        for (program, name) in [("git", "g"), (ARKS, "a")] {
            let dir = repo(&outer.path().join(format!("{name}{i}")));
            git(&dir, &["read-tree", "HEAD"]);
            let args = [&["checkout-index"][..], args].concat();
            let out = output(program, &dir, &args);
            assert_eq!(out.status.code(), Some(code), "{program} {args:?}: {out:?}");
            let changed = git(&dir, &["diff-files", "--name-only"]);
            let has_record = !changed.lines().any(|path| path == "c");
            assert_eq!(has_record, is_recorded, "{program} {args:?}: {changed}");
        }
    }
}
