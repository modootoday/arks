//! `core.trustctime` in the stat comparisons that include ctime (#1161).
//!
//! git-config(1) `core.trustctime`: "If false, the ctime differences between the index
//! and the working tree are ignored; useful when the inode change time is regularly
//! modified by something outside Git (file system crawlers and some backup systems).
//! See git-update-index(1). True by default."
//! (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-coretrustctime>).
//!
//! Each case makes the only difference between an entry and its file the file's ctime:
//! the file is a hard link, and a third name is made and removed after the index was
//! written. Then `read-tree -m -u`, `checkout-index`, `reset --merge` and `diff` run under
//! one way of setting `core.trustctime`. `fixed_expectations` runs arks alone;
//! `matches_stock_git_oracle` runs each case with stock git as well and compares exit
//! status, stdout and stderr. Unix only: on Windows the ctime git records is the
//! creation time, which a hard link does not change.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn with_env(cmd: &mut Command, dir: &Path, global: Option<&Path>) {
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            global.unwrap_or(Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/stock-git.config"
            ))),
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("LC_ALL", "C")
        .env("LANGUAGE", "")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT");
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tool {
    Arks,
    Git,
}

fn tool_cmd(tool: Tool, dir: &Path, global: Option<&Path>) -> Command {
    let mut cmd = match tool {
        Tool::Arks => {
            let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
            c.env("ARKS_PERSONALITY", "git");
            c
        }
        // arks-oracle: stock git is invoked strictly as a test oracle.
        Tool::Git => Command::new("git"),
    };
    with_env(&mut cmd, dir, global);
    cmd
}

fn run_ok(tool: Tool, dir: &Path, args: &[&str]) {
    let out = tool_cmd(tool, dir, None).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{tool:?} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn stock_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// How `core.trustctime` is set for a case.
#[derive(Clone, Copy, Debug)]
enum Mode {
    Unset,
    Local(&'static str),
    Global(&'static str),
    Worktree(&'static str),
    /// `-c core.trustctime=<v>` over a repository-local value.
    CommandLine {
        local: &'static str,
        cli: &'static str,
    },
    /// `GIT_CONFIG_COUNT` over a repository-local value.
    Env {
        local: &'static str,
        env: &'static str,
    },
}

const MODES: &[Mode] = &[
    Mode::Unset,
    Mode::Local("true"),
    Mode::Local("false"),
    Mode::Local("0"),
    Mode::Local("2"),
    Mode::Local("maybe"),
    Mode::Global("false"),
    Mode::Worktree("false"),
    Mode::CommandLine {
        local: "true",
        cli: "false",
    },
    Mode::CommandLine {
        local: "false",
        cli: "true",
    },
    Mode::CommandLine {
        local: "true",
        cli: "maybe",
    },
    Mode::Env {
        local: "true",
        env: "false",
    },
];

const COMMANDS: &[&[&str]] = &[
    &["read-tree", "-m", "-u", "main", "other"],
    &["checkout-index", "a.txt"],
    &["reset", "--merge", "other"],
    &["diff", "--name-only"],
];

/// What a case expects of arks alone.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Expect {
    CtimeCounts,
    CtimeIgnored,
    Fatal(&'static str),
}

fn expectation(mode: Mode) -> Expect {
    let value = match mode {
        Mode::Unset => "true",
        Mode::Local(v) | Mode::Global(v) | Mode::Worktree(v) => v,
        Mode::CommandLine { cli, .. } => cli,
        Mode::Env { env, .. } => env,
    };
    match value {
        "true" | "2" => Expect::CtimeCounts,
        "false" | "0" => Expect::CtimeIgnored,
        other => Expect::Fatal(other),
    }
}

struct Case {
    dir: PathBuf,
    shared: PathBuf,
    global: Option<PathBuf>,
    args: Vec<String>,
    env: Option<&'static str>,
}

/// A repository whose `a.txt` (`content` on `main`, `changed` on `other`) is a hard link
/// to `<root>/<name>.shared`, with HEAD detached at `main` and the index written after
/// the link was made.
fn setup(tool: Tool, root: &Path, name: &str, mode: Mode, command: &[&str]) -> Case {
    let dir = root.join(name);
    let shared = root.join(format!("{name}.shared"));
    fs::write(&shared, "content\n").unwrap();
    run_ok(tool, root, &["init", "-q", "-b", "main", name]);
    fs::write(dir.join("a.txt"), "content\n").unwrap();
    run_ok(tool, &dir, &["add", "a.txt"]);
    run_ok(tool, &dir, &["commit", "-q", "-m", "one"]);
    run_ok(tool, &dir, &["checkout", "-q", "-b", "other"]);
    fs::write(dir.join("a.txt"), "changed\n").unwrap();
    run_ok(tool, &dir, &["commit", "-q", "-a", "-m", "two"]);
    run_ok(tool, &dir, &["checkout", "-q", "--detach", "main"]);
    fs::remove_file(dir.join("a.txt")).unwrap();
    fs::hard_link(&shared, dir.join("a.txt")).unwrap();
    run_ok(tool, &dir, &["update-index", "a.txt"]);

    let mut args: Vec<String> = Vec::new();
    let mut global = None;
    let mut env = None;
    let local = match mode {
        Mode::Unset | Mode::Global(_) | Mode::Worktree(_) => None,
        Mode::Local(v) => Some(v),
        Mode::CommandLine { local, cli } => {
            args.extend(["-c".to_string(), format!("core.trustctime={cli}")]);
            Some(local)
        }
        Mode::Env { local, env: e } => {
            env = Some(e);
            Some(local)
        }
    };
    if let Some(v) = local {
        run_ok(tool, &dir, &["config", "core.trustctime", v]);
    }
    if let Mode::Global(v) = mode {
        let path = root.join(format!("{name}.global"));
        fs::write(&path, format!("[core]\n\ttrustctime = {v}\n")).unwrap();
        global = Some(path);
    }
    if let Mode::Worktree(v) = mode {
        run_ok(tool, &dir, &["config", "extensions.worktreeConfig", "true"]);
        fs::write(
            dir.join(".git/config.worktree"),
            format!("[core]\n\ttrustctime = {v}\n"),
        )
        .unwrap();
    }
    args.extend(command.iter().map(|s| s.to_string()));
    Case {
        dir,
        shared,
        global,
        args,
        env,
    }
}

/// Change only the ctime of every case's `a.txt`: make and remove a third name.
fn touch_ctime(cases: &[&Case]) {
    // Out of the second the index was written in, so no entry is racily clean.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    for c in cases {
        new_ctime(&c.shared);
    }
}

/// Make and remove a third name until the ctime is in a later second: a clock that is set back
/// during the wait leaves it in the same one.
fn new_ctime(shared: &Path) {
    let ctime = || fs::metadata(shared).unwrap().ctime();
    let before = ctime();
    let third = shared.with_extension("third");
    loop {
        fs::hard_link(shared, &third).unwrap();
        fs::remove_file(&third).unwrap();
        if ctime() > before {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn run_case(tool: Tool, c: &Case) -> Output {
    let mut cmd = tool_cmd(tool, &c.dir, c.global.as_deref());
    if let Some(v) = c.env {
        cmd.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.trustctime")
            .env("GIT_CONFIG_VALUE_0", v);
    }
    cmd.args(&c.args).output().unwrap()
}

fn describe(o: &Output) -> String {
    format!(
        "[rc={}] stdout={:?} stderr={:?}",
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn cases(tool: Tool, root: &Path) -> Vec<(Mode, &'static [&'static str], Case)> {
    let mut out = Vec::new();
    for (i, mode) in MODES.iter().enumerate() {
        for (j, command) in COMMANDS.iter().enumerate() {
            let c = setup(tool, root, &format!("m{i}c{j}"), *mode, command);
            out.push((*mode, *command, c));
        }
    }
    out
}

#[test]
fn fixed_expectations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let all = cases(Tool::Arks, &root);
    touch_ctime(&all.iter().map(|(_, _, c)| c).collect::<Vec<_>>());
    for (mode, command, c) in &all {
        let out = run_case(Tool::Arks, c);
        let what = format!("{mode:?} {command:?}: {}", describe(&out));
        let stderr = String::from_utf8_lossy(&out.stderr);
        match (expectation(*mode), command[0]) {
            (Expect::Fatal(v), _) => {
                assert_eq!(out.status.code(), Some(128), "{what}");
                assert_eq!(
                    stderr,
                    format!("fatal: bad boolean config value '{v}' for 'core.trustctime'\n"),
                    "{what}"
                );
            }
            (_, "diff") => {
                assert!(out.status.success() && out.stdout.is_empty(), "{what}");
            }
            (Expect::CtimeIgnored, _) => assert!(out.status.success(), "{what}"),
            (Expect::CtimeCounts, "checkout-index") => {
                assert_eq!(out.status.code(), Some(1), "{what}");
                assert_eq!(stderr, "a.txt already exists, no checkout\n", "{what}");
            }
            (Expect::CtimeCounts, _) => {
                assert_eq!(out.status.code(), Some(128), "{what}");
                assert!(
                    stderr.starts_with("error: Entry 'a.txt' not uptodate. Cannot merge.\n"),
                    "{what}"
                );
            }
        }
    }
}

#[test]
fn matches_stock_git_oracle() {
    if !stock_git_available() {
        eprintln!("stock git not installed; oracle skipped");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let (arks_root, git_root) = (root.join("arks"), root.join("git"));
    fs::create_dir_all(&arks_root).unwrap();
    fs::create_dir_all(&git_root).unwrap();
    let arks_cases = cases(Tool::Arks, &arks_root);
    let git_cases = cases(Tool::Git, &git_root);
    touch_ctime(
        &arks_cases
            .iter()
            .chain(git_cases.iter())
            .map(|(_, _, c)| c)
            .collect::<Vec<_>>(),
    );
    let mut differences = Vec::new();
    for ((mode, command, a), (_, _, g)) in arks_cases.iter().zip(git_cases.iter()) {
        let (ao, go) = (run_case(Tool::Arks, a), run_case(Tool::Git, g));
        let a_text = describe(&ao).replace(&arks_root.display().to_string(), "$ROOT");
        let g_text = describe(&go).replace(&git_root.display().to_string(), "$ROOT");
        let a_file = fs::read_to_string(a.dir.join("a.txt")).unwrap_or_default();
        let g_file = fs::read_to_string(g.dir.join("a.txt")).unwrap_or_default();
        if a_text != g_text || a_file != g_file {
            differences.push(format!(
                "{mode:?} {command:?}\n  git : {g_text} a.txt={g_file:?}\n  arks: {a_text} a.txt={a_file:?}"
            ));
        }
    }
    eprintln!(
        "compared {} cases with stock git",
        arks_cases.len().min(git_cases.len())
    );
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// Where `core.trustctime` is read in a linked worktree under `extensions.worktreeConfig`:
/// the common config, then that worktree's own `config.worktree`, not the main
/// worktree's (git-config(1) `--worktree`; measured: stock git 2.43.0, host, advisory).
/// `read-tree -m -u` shows it: a hard-linked `a.txt` whose ctime alone changed. Each
/// scenario runs in its own repository. `core.checkStat=minimal` leaves the ctime out as
/// well and is read in the same place. (`diff` still reads `core.filemode` and the
/// end-of-line settings from the common directory, as on `v2.0`; that scope is a
/// separate issue.)
#[test]
fn linked_worktree_reads_its_own_config_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    // (which worktree's config.worktree holds the setting, worktree the command runs in,
    // read-tree refused)
    let scenarios: [(&str, &str, bool); 4] = [
        ("m", "m", false),
        ("m", "lw", true),
        ("lw", "m", true),
        ("lw", "lw", false),
    ];
    let tools: &[Tool] = if stock_git_available() {
        &[Tool::Arks, Tool::Git]
    } else {
        &[Tool::Arks]
    };
    // With `extensions.worktreeConfig` false no `config.worktree` is read, so ctime
    // counts everywhere (git-config(1): "only searched when extensions.worktreeConfig is
    // present"). The extension counts only from the repository's own config: set only
    // in the global file, by `-c` or by `GIT_CONFIG_COUNT`, git ignores it (measured).
    // "include": no extension, and `config.worktree` only includes a file that sets the
    // value; git reads neither (measured).
    let exts = [
        "true",
        "false",
        "global",
        "-c",
        "GIT_CONFIG_COUNT",
        "include",
    ];
    let ctime = "trustctime = false";
    let settings = exts.map(|ext| (ext, ctime, &scenarios[..]));
    let stat = ["true", "false"].map(|ext| (ext, "checkStat = minimal", &scenarios[3..]));
    let settings = settings.iter().chain(&stat);
    for (&tool, &(ext, setting, scenarios)) in
        settings.flat_map(|s| tools.iter().map(move |t| (t, s)))
    {
        for (i, (holder, at, refused)) in scenarios.iter().enumerate() {
            let refused = &(*refused || ext != "true");
            let base = root.join(format!(
                "{tool:?}{}{}{i}",
                &setting[..5],
                ext.trim_start_matches('-')
            ));
            fs::create_dir_all(&base).unwrap();
            let m = base.join("m");
            run_ok(tool, &base, &["init", "-q", "-b", "main", "m"]);
            fs::write(m.join("a.txt"), "content\n").unwrap();
            run_ok(tool, &m, &["add", "a.txt"]);
            run_ok(tool, &m, &["commit", "-q", "-m", "one"]);
            run_ok(tool, &m, &["checkout", "-q", "-b", "other"]);
            fs::write(m.join("a.txt"), "changed\n").unwrap();
            run_ok(tool, &m, &["commit", "-q", "-a", "-m", "two"]);
            run_ok(tool, &m, &["checkout", "-q", "--detach", "main"]);
            run_ok(tool, &m, &["config", "core.repositoryformatversion", "1"]);
            if ext == "true" || ext == "false" {
                run_ok(tool, &m, &["config", "extensions.worktreeConfig", ext]);
            }
            run_ok(
                tool,
                &m,
                &["worktree", "add", "-q", "--detach", "../lw", "main"],
            );
            for w in ["m", "lw"] {
                let shared = base.join(format!("{w}.shared"));
                fs::write(&shared, "content\n").unwrap();
                fs::remove_file(base.join(w).join("a.txt")).unwrap();
                fs::hard_link(&shared, base.join(w).join("a.txt")).unwrap();
                run_ok(tool, &base.join(w), &["update-index", "a.txt"]);
            }
            let admin = if *holder == "m" {
                m.join(".git")
            } else {
                m.join(".git/worktrees/lw")
            };
            if ext == "include" {
                let included = base.join("trustctime.inc");
                fs::write(&included, format!("[core]\n\t{setting}\n")).unwrap();
                fs::write(
                    admin.join("config.worktree"),
                    format!("[include]\n\tpath = {}\n", included.display()),
                )
                .unwrap();
            } else {
                fs::write(
                    admin.join("config.worktree"),
                    format!("[core]\n\t{setting}\n"),
                )
                .unwrap();
            }
            std::thread::sleep(std::time::Duration::from_millis(1100));
            for w in ["m", "lw"] {
                new_ctime(&base.join(format!("{w}.shared")));
            }
            let dir = base.join(at);
            let what = format!(
                "{tool:?}: {setting}, extension {ext}, config.worktree of {holder}, in {at}"
            );
            let global = base.join("global.gitconfig");
            fs::write(&global, "[extensions]\n\tworktreeConfig = true\n").unwrap();
            let mut cmd = tool_cmd(tool, &dir, (ext == "global").then_some(global.as_path()));
            match ext {
                "-c" => {
                    cmd.args(["-c", "extensions.worktreeConfig=true"]);
                }
                "GIT_CONFIG_COUNT" => {
                    cmd.env("GIT_CONFIG_COUNT", "1")
                        .env("GIT_CONFIG_KEY_0", "extensions.worktreeConfig")
                        .env("GIT_CONFIG_VALUE_0", "true");
                }
                _ => {}
            }
            let rt = cmd
                .args(["read-tree", "-m", "-u", "main", "other"])
                .output()
                .unwrap();
            assert_eq!(
                rt.status.code(),
                Some(if *refused { 128 } else { 0 }),
                "{what}: {}",
                describe(&rt)
            );
        }
    }
}
