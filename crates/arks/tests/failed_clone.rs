//! End-to-end CLI tests: what a `clone` leaves that fails or is ended (#1681). What is expected
//! comes from runs of git, which each case repeats where git is installed.
//!
//! Primary: <https://git-scm.com/docs/git-clone>.

use std::fs;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc::{Receiver, channel};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

fn command(program: &str, dir: &Path, args: &[&str]) -> Command {
    let none = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", none)
        .env("XDG_CONFIG_HOME", dir.join("no-config"))
        .env("GIT_AUTHOR_NAME", "A")
        .env("GIT_AUTHOR_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("LC_ALL", "C");
    command
}

fn run(program: &str, dir: &Path, args: &[&str]) -> Output {
    command(program, dir, args).output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(ARKS, dir, args);
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Gives `case` arks, and git where there is one, each with an empty directory.
fn both(case: impl Fn(&str, &Path)) {
    for program in [ARKS, "git"] {
        if program == "git" && Command::new("git").arg("--version").output().is_err() {
            continue;
        }
        let tmp = TempDir::new().unwrap();
        case(program, tmp.path());
    }
}

/// The names in a directory; `None` when it is not there.
fn names(dir: PathBuf) -> Option<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    Some(names)
}

/// A server that reads a request and gives the open connection to the test. A connection that the
/// test drops has ended without an answer.
fn server() -> (String, Receiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("git://{}/s.git", listener.local_addr().unwrap());
    let (asked, connections) = channel();
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut some = [0u8; 4];
            if stream.read_exact(&mut some).is_ok() && asked.send(stream).is_err() {
                return;
            }
        }
    });
    (url, connections)
}

/// Clones from a server that ends the connection.
fn cut(program: &str, dir: &Path, args: &[&str]) {
    let (url, connections) = server();
    drop(connections);
    let mut all = vec!["clone", "-q"];
    all.extend(args.iter().map(|a| if *a == "URL" { &url } else { *a }));
    let out = run(program, dir, &all);
    assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {out:?}");
}

fn source(dir: &Path) -> PathBuf {
    let source = dir.join("source");
    fs::create_dir(&source).unwrap();
    ok(&source, &["init", "-q", "-b", "main"]);
    fs::write(source.join("f"), "1\n").unwrap();
    ok(&source, &["add", "f"]);
    ok(&source, &["commit", "-q", "-m", "one"]);
    source
}

#[test]
fn a_connection_that_ends_leaves_no_directory() {
    both(|program, dir| {
        for args in [&["URL", "t"][..], &["--no-checkout", "URL", "t"]] {
            cut(program, dir, args);
            assert_eq!(names(dir.join("t")), None, "{program} {args:?}");
        }
        cut(program, dir, &["URL"]);
        assert_eq!(names(dir.join("s")), None, "{program}");
        // The directories above the target stay.
        cut(program, dir, &["URL", "x/y/t"]);
        assert_eq!(names(dir.join("x/y")), Some(vec![]), "{program}");
    });
}

#[test]
fn a_directory_that_was_there_is_empty_again() {
    both(|program, dir| {
        fs::create_dir(dir.join("t")).unwrap();
        for args in [&["URL", "t"][..], &["--no-checkout", "URL", "t"]] {
            cut(program, dir, args);
            assert_eq!(names(dir.join("t")), Some(vec![]), "{program} {args:?}");
        }
    });
}

#[cfg(unix)]
#[test]
fn a_link_to_an_empty_directory_stays() {
    both(|program, dir| {
        fs::create_dir(dir.join("o")).unwrap();
        std::os::unix::fs::symlink("o", dir.join("t")).unwrap();
        cut(program, dir, &["URL", "t"]);
        assert!(dir.join("t").is_symlink(), "{program}");
        assert_eq!(names(dir.join("o")), Some(vec![]), "{program}");
    });
}

#[test]
fn a_local_clone_that_fails_empties_the_directory() {
    both(|program, dir| {
        source(dir);
        for form in ["-q", "--bare", "--mirror"] {
            fs::create_dir(dir.join("t")).unwrap();
            let args = ["clone", form, "--reference", "none", "source", "t"];
            let out = run(program, dir, &args);
            assert_eq!(out.status.code(), Some(128), "{program} {args:?}: {out:?}");
            assert_eq!(names(dir.join("t")), Some(vec![]), "{program} {args:?}");
            fs::remove_dir(dir.join("t")).unwrap();
        }
        for place in ["g", "t/g"] {
            let git_dir = format!("--separate-git-dir={place}");
            let args = [
                "clone",
                "-q",
                &git_dir,
                "--reference",
                "none",
                "source",
                "t",
            ];
            let out = run(program, dir, &args);
            assert_eq!(out.status.code(), Some(128), "{program}: {out:?}");
            assert_eq!((names(dir.join("t")), names(dir.join("g"))), (None, None));
        }
    });
}

/// No file may get a byte, as on a full disk.
#[cfg(unix)]
#[test]
fn a_repository_that_cannot_be_written_leaves_nothing() {
    let full = "trap '' XFSZ; ulimit -f 0; exec \"$@\"";
    both(|program, dir| {
        source(dir);
        fs::create_dir(dir.join("there")).unwrap();
        for form in ["--no-checkout", "--bare", "--separate-git-dir=g"] {
            for (target, left) in [("t", None), ("there", Some(vec![]))] {
                let args = ["-c", full, "sh", program, "clone", form, "source", target];
                let out = run("sh", dir, &args);
                assert!(!out.status.success(), "{program} {form}: {out:?}");
                assert_eq!(names(dir.join(target)), left, "{program} {form}: {out:?}");
                assert_eq!(names(dir.join("g")), None, "{program}: {out:?}");
            }
        }
    });
}

/// A file whose name is too long for the file system.
#[cfg(unix)]
#[test]
fn a_checkout_that_fails_keeps_the_repository() {
    both(|program, dir| {
        let source = source(dir);
        let blob = ok(&source, &["rev-parse", "HEAD:f"]);
        let entry = format!("100644,{blob},{}", "n".repeat(300));
        ok(&source, &["update-index", "--add", "--cacheinfo", &entry]);
        ok(&source, &["commit", "-q", "-m", "two"]);
        let out = run(program, dir, &["clone", "-q", "source", "t"]);
        assert!(!out.status.success(), "{program}: {out:?}");
        let head = |d: PathBuf| ok(&d, &["rev-parse", "HEAD"]);
        assert_eq!(head(dir.join("t")), head(source), "{program}");
    });
}

#[cfg(unix)]
#[test]
fn a_signal_leaves_no_directory() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    both(|program, dir| {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            for there in [false, true] {
                if there {
                    fs::create_dir(dir.join("t")).unwrap();
                }
                let (url, connections) = server();
                let mut clone = command(program, dir, &["clone", "-q", &url, "t"]);
                // SAFETY: `signal` may be called between `fork` and `exec`.
                unsafe {
                    clone.pre_exec(move || {
                        libc::signal(signal, libc::SIG_DFL);
                        Ok(())
                    });
                }
                let mut clone = clone.spawn().unwrap();
                let connection = connections.recv().unwrap();
                assert!(names(dir.join("t")).is_some_and(|n| !n.is_empty()));
                // SAFETY: the process is a child that nobody has waited for.
                assert_eq!(unsafe { libc::kill(clone.id() as i32, signal) }, 0);
                let status = clone.wait().unwrap();
                drop(connection);
                assert_eq!(status.signal(), Some(signal), "{program} {status:?}");
                let left = names(dir.join("t"));
                assert_eq!(left, there.then(Vec::new), "{program} {signal}");
                if there {
                    fs::remove_dir(dir.join("t")).unwrap();
                }
            }
        }
    });
}

#[test]
fn a_submodule_that_cannot_be_cloned_keeps_its_directory() {
    both(|program, dir| {
        let head = ok(&source(dir), &["rev-parse", "HEAD"]);
        let root = dir.join("r");
        fs::create_dir_all(root.join("m")).unwrap();
        ok(&root, &["init", "-q"]);
        let modules = "[submodule \"m\"]\n\tpath = m\n\turl = ../none\n";
        fs::write(root.join(".gitmodules"), modules).unwrap();
        let entry = format!("160000,{head},m");
        ok(&root, &["update-index", "--add", "--cacheinfo", &entry]);
        let out = run(program, &root, &["submodule", "update", "--init", "m"]);
        assert!(!out.status.success(), "{program}: {out:?}");
        assert_eq!(names(root.join("m")), Some(vec![]), "{program}");
    });
}

/// Several clones at once onto one target or one `--separate-git-dir`. With git the first one
/// nearly always succeeds; here it always does, so git is not asked.
#[test]
fn one_of_several_clones_at_once_gets_the_target() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    source(dir);
    let url = format!("file://{}/source", dir.display());
    let from = if cfg!(windows) { "source" } else { &url };
    for round in 0..60 {
        let form = round % 6;
        // A place that `--separate-git-dir` names must be new, but not the directories above it.
        fs::create_dir(dir.join(format!("up{round}"))).unwrap();
        let t = format!("up{round}/t");
        let forms: [&dyn Fn(usize) -> Vec<String>; 6] = [
            &|_| vec!["source".into(), t.clone()],
            &|_| vec![from.into(), t.clone()],
            &|_| vec!["--bare".into(), "source".into(), t.clone()],
            &|n| {
                let git_dir = format!("--separate-git-dir=g{round}");
                vec![git_dir, "source".into(), format!("t{round}-{n}")]
            },
            // Clones of different kinds.
            &|n| {
                let bare = (n % 2 == 1).then(|| "--bare".to_string());
                bare.into_iter()
                    .chain(["source".into(), t.clone()])
                    .collect()
            },
            &|n| match n {
                0 => vec!["source".into(), t.clone()],
                1 => vec!["--bare".into(), "source".into(), t.clone()],
                _ => {
                    let git_dir = format!("--separate-git-dir={t}");
                    vec![git_dir, "source".into(), format!("t{round}-{n}")]
                }
            },
        ];
        if round % 12 > 5 && ![3, 5].contains(&form) {
            fs::create_dir(dir.join(&t)).unwrap();
        }
        let clones: Vec<_> = (0..4)
            .map(|n| {
                let args = forms[form](n);
                let mut all = vec!["clone", "-q"];
                all.extend(args.iter().map(String::as_str));
                let mut clone = command(ARKS, dir, &all);
                clone.stderr(std::process::Stdio::piped());
                (args.last().unwrap().clone(), clone.spawn().unwrap())
            })
            .collect();
        let mut got = Vec::new();
        for (target, clone) in clones {
            let out = clone.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&out.stderr);
            if out.status.success() {
                got.push(target);
            } else {
                assert_eq!(out.status.code(), Some(128), "round {round}: {text}");
                assert!(text.contains("already exists"), "round {round}: {text}");
            }
        }
        assert_eq!(got.len(), 1, "round {round}");
        let whole = dir.join(&got[0]);
        ok(&whole, &["fsck"]);
        assert_eq!(ok(&whole, &["log", "--format=%s"]), "one", "round {round}");
        assert!(!(dir.join(&t).join("HEAD").exists() && dir.join(&t).join(".git").exists()));
        if whole.join(".git").exists() {
            assert_eq!(ok(&whole, &["status", "--short"]), "", "round {round}");
        }
    }
}
