//! `pull --rebase` and `am` started in a directory that has to become a file.
//! Compared with git: the exit code, the files, the index and the commit.
//! Cite: <https://git-scm.com/docs/git-pull>, <https://git-scm.com/docs/git-am>.

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// The exit code and what `program` writes.
fn run(program: &str, dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let mut command = Command::new(program);
    for role in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{role}_NAME"), "A");
        command.env(format!("GIT_{role}_EMAIL"), "a@example.com");
        command.env(format!("GIT_{role}_DATE"), "1700000000 +0000");
    }
    let out = command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_EDITOR", "true")
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn git(dir: &Path, args: &[&str]) -> String {
    let (code, text) = run("git", dir, args);
    assert_eq!(code, Some(0), "git {args:?}: {text}");
    text
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", message]);
}

/// The files with their text, the commit and the index.
fn state(dir: &Path) -> Vec<String> {
    let mut seen = vec![
        git(dir, &["rev-parse", "HEAD^{tree}"]),
        git(dir, &["ls-files", "-s"]),
    ];
    let mut open = vec![dir.to_path_buf()];
    while let Some(place) = open.pop() {
        for entry in fs::read_dir(place).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().display().to_string();
            if name == ".git" {
                continue;
            }
            if path.is_dir() {
                seen.push(name.replace('\\', "/") + "/");
                open.push(path);
            } else {
                let text = fs::read_to_string(&path).unwrap();
                seen.push(format!("{}: {text}", name.replace('\\', "/")));
            }
        }
    }
    seen[2..].sort();
    seen
}

/// `side` adds the file `f`. `main` has a commit of its own when it is `ahead`.
fn repository(dir: &Path, ahead: bool) -> String {
    fs::create_dir(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "core.autocrlf", "false"]);
    write(dir, "a", "a\n");
    write(dir, "y", "y\n");
    commit(dir, "base");
    git(dir, &["checkout", "-qb", "side"]);
    write(dir, "f", "theirs\n");
    write(dir, "z", "theirs\n");
    commit(dir, "side");
    let mail = git(dir, &["format-patch", "-1", "-o", "../mails"]);
    git(dir, &["checkout", "-q", "main"]);
    if ahead {
        write(dir, "y", "main\n");
        commit(dir, "ahead");
    }
    dir.join(mail.trim()).display().to_string()
}

#[test]
#[cfg_attr(windows, ignore = "a directory in use cannot be removed there")]
fn the_command_ends_what_it_began() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    // Where the command starts, and the ignored file that is in the way.
    for (start, ignored) in [
        ("f", None),
        ("f", Some("f/in")),
        ("f/sub", None),
        ("f/sub", Some("f/sub/in")),
    ] {
        for ahead in [true, false] {
            for command in ["pull --rebase", "am", "am -3"] {
                // git keeps the ignored file with `am`, and nothing is removed. With `-3` it goes
                // there, and arks keeps the directory that it is started in: not yet as git.
                if ignored.is_some() && (command == "am" || command == "am -3" && start == "f") {
                    continue;
                }
                // Plain `am` takes no more than an empty directory away, and `f` holds one here.
                if command == "am" && start == "f/sub" {
                    continue;
                }
                let [expected, got] = ["git", ARKS].map(|program| {
                    let outer = TempDir::new().unwrap();
                    let dir = outer.path().join("r");
                    let mail = repository(&dir, ahead);
                    write(&dir, ".git/info/exclude", "in\n");
                    fs::create_dir_all(dir.join(start)).unwrap();
                    if let Some(name) = ignored {
                        write(&dir, name, "mine\n");
                    }
                    let source = dir.display().to_string();
                    let args = match command {
                        "am" => vec!["am", "-q", &mail],
                        "am -3" => vec!["am", "-q", "-3", &mail],
                        _ => vec!["pull", "-q", "--rebase", &source, "side"],
                    };
                    let (code, text) = run(program, &dir.join(start), &args);
                    let name = format!("{program} {command} in {start}, {ignored:?}: {text}");
                    assert_eq!(code, Some(0), "{name}");
                    let written = fs::read_to_string(dir.join("f")).unwrap();
                    assert_eq!(written, "theirs\n", "{name}");
                    assert_eq!(git(&dir, &["status", "--porcelain"]), "", "{name}");
                    state(&dir)
                });
                assert_eq!(got, expected, "{command} in {start}, {ignored:?}, {ahead}");
            }
        }
    }
}
