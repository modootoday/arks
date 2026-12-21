//! Work tree of a git directory reached through `GIT_DIR` / `--git-dir` (#1160).
//!
//! git(1) `--git-dir`: naming the git directory "tells Git that you are at the top level
//! of the working tree" unless `--work-tree` / `GIT_WORK_TREE` says otherwise
//! (<https://git-scm.com/docs/git#Documentation/git.txt---git-dirltpathgt>).
//! git-config(1) `core.worktree`: overridden by `GIT_WORK_TREE` / `--work-tree`, absolute
//! or relative to the git directory; with `GIT_DIR` and none of them, the current
//! directory is the top level (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreworktree>).
//! git-config(1) `core.bare`: "If true this repository is assumed to be bare and has no
//! working directory associated with it."
//!
//! Fixed expectations run with arks alone. `matches_stock_git_oracle` runs the same
//! matrix with stock git and compares it case by case, and `pre_commit_hook_under_stock_git`
//! runs arks inside a pre-commit hook that stock `git commit` starts (`GIT_DIR` set,
//! `GIT_WORK_TREE` unset). Both skip when git is not installed.
//!
//! The rows beyond the documents follow stock git 2.43.0 (host, advisory): a relative
//! `core.worktree` resolved physically and fatal when missing, `extensions.worktreeConfig`
//! applying the shared `core.bare` to a linked worktree, a submodule's git directory under
//! `modules/<name>`, `GIT_IMPLICIT_WORK_TREE`, an invalid `core.bare`, and `GIT_DIR` naming
//! a `.git` file.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const FIXED_DATE: &str = "2026-01-01T00:00:00Z";

fn with_env(cmd: &mut Command, dir: &Path) {
    cmd.current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_AUTHOR_DATE", FIXED_DATE)
        .env("GIT_COMMITTER_DATE", FIXED_DATE)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_IMPLICIT_WORK_TREE")
        .env_remove("GIT_CEILING_DIRECTORIES");
}

fn arks_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arks"));
    with_env(&mut cmd, dir);
    cmd.env("ARKS_PERSONALITY", "git");
    cmd
}

fn stock_git_cmd(dir: &Path) -> Command {
    // arks-oracle: stock git is invoked strictly as a test oracle.
    let mut cmd = Command::new("git");
    with_env(&mut cmd, dir);
    cmd
}

fn stock_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn ok(out: Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (code={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
    text(&out.stdout)
}

fn arks(dir: &Path, args: &[&str]) -> String {
    ok(
        arks_cmd(dir).args(args).output().unwrap(),
        &format!("arks {args:?}"),
    )
}

/// Canonical path as rev-parse prints it: no verbatim prefix, forward slashes.
fn shown(p: &Path) -> String {
    let c = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let s = c.display().to_string();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
    s.replace('\\', "/")
}

/// Replace the temp root in output with `$T` and normalize separators.
fn redact(s: &str, root: &Path) -> String {
    let s = s.replace('\\', "/");
    let s = s.replace(&shown(root), "$T");
    s.replace(&root.display().to_string().replace('\\', "/"), "$T")
}

/// The layout: `src` with one commit (`a.txt`, `d/b.txt`); `<name>.git`, a git directory
/// not named `.git` with the given `core.bare`, beside `<name>/` holding the checkout,
/// and `outside/`.
struct Layout {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Layout {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // Without the Windows `\\?\` prefix, which stock git does not accept in GIT_DIR.
        let root = PathBuf::from(shown(tmp.path()));
        let src = root.join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        arks(&src, &["init", "-q", "-b", "main"]);
        arks(&src, &["config", "core.autocrlf", "false"]);
        fs::write(src.join("a.txt"), "a\n").unwrap();
        fs::write(src.join("d/b.txt"), "b\n").unwrap();
        arks(&src, &["add", "a.txt", "d/b.txt"]);
        arks(&src, &["commit", "-q", "-m", "one"]);
        fs::create_dir_all(root.join("outside")).unwrap();
        Self { _tmp: tmp, root }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// `<name>.git` with `core.bare` set to `bare` (or removed), and a checked-out `<name>/`.
    fn git_dir(&self, name: &str, bare: Option<bool>) -> PathBuf {
        let gd = self.p(&format!("{name}.git"));
        arks(
            &self.root,
            &["clone", "-q", "--bare", "src", &format!("{name}.git")],
        );
        let cfg = gd.join("config");
        let body = fs::read_to_string(&cfg).unwrap();
        let mut lines: Vec<String> = body
            .lines()
            .filter(|l| !l.trim_start().to_ascii_lowercase().starts_with("bare"))
            .map(str::to_string)
            .collect();
        if let Some(b) = bare {
            let at = lines.iter().position(|l| l.trim() == "[core]").unwrap() + 1;
            lines.insert(at, format!("\tbare = {b}"));
        }
        fs::write(&cfg, lines.join("\n") + "\n").unwrap();
        let wt = self.p(name);
        fs::create_dir_all(wt.join("d")).unwrap();
        fs::write(wt.join("a.txt"), "a\n").unwrap();
        fs::write(wt.join("d/b.txt"), "b\n").unwrap();
        ok(
            arks_cmd(&self.root)
                .env("GIT_DIR", &gd)
                .env("GIT_WORK_TREE", &wt)
                .args(["read-tree", "HEAD"])
                .output()
                .unwrap(),
            "read-tree",
        );
        gd
    }

    fn set_core(&self, git_dir: &Path, key: &str, value: &str) {
        let cfg = git_dir.join("config");
        let body = fs::read_to_string(&cfg).unwrap();
        let body = body.replacen("[core]\n", &format!("[core]\n\t{key} = {value}\n"), 1);
        fs::write(&cfg, body).unwrap();
    }
}

/// One row: where to run, extra environment, global options.
struct Case {
    name: &'static str,
    cwd: PathBuf,
    env: Vec<(&'static str, String)>,
    opts: Vec<String>,
}

const QUERIES: &[&[&str]] = &[
    &["rev-parse", "--show-toplevel"],
    &["rev-parse", "--is-bare-repository"],
    &["rev-parse", "--is-inside-work-tree"],
    &["rev-parse", "--show-prefix"],
    &["rev-parse", "--show-cdup"],
    &["status", "--porcelain"],
];

/// One query's result with paths redacted: stdout, exit code and stderr.
struct Ran {
    stdout: String,
    code: Option<i32>,
    stderr: String,
}

fn run(make: fn(&Path) -> Command, case: &Case, query: &[&str], root: &Path) -> Ran {
    let mut cmd = make(&case.cwd);
    for (k, v) in &case.env {
        cmd.env(k, v);
    }
    let out = cmd.args(&case.opts).args(query).output().unwrap();
    Ran {
        stdout: redact(&text(&out.stdout), root),
        code: out.status.code(),
        stderr: redact(&text(&out.stderr), root),
    }
}

/// The matrix, with the expected arks result of each query (`None` = must fail).
fn matrix(l: &Layout) -> Vec<(Case, [Option<String>; 6])> {
    let t = |rel: &str| shown(&l.p(rel)).replace(&shown(&l.root), "$T");
    let s = |v: &str| Some(format!("{v}\n"));
    let mut rows = Vec::new();

    // GIT_DIR only, core.bare = false: the current directory is the top level.
    let v = l.git_dir("v", Some(false));
    let gd = v.display().to_string();
    rows.push((
        Case {
            name: "GIT_DIR only, at the top",
            cwd: l.p("v"),
            env: vec![("GIT_DIR", gd.clone())],
            opts: vec![],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR only, in a subdirectory (hook shape)",
            cwd: l.p("v/d"),
            env: vec![("GIT_DIR", gd.clone())],
            opts: vec![],
        },
        [
            s(&t("v/d")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(" D a.txt\n D d/b.txt\n?? b.txt\n".into()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR only, cwd outside",
            cwd: l.p("outside"),
            env: vec![("GIT_DIR", gd.clone())],
            opts: vec![],
        },
        [
            s(&t("outside")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(" D a.txt\n D d/b.txt\n".into()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR + GIT_WORK_TREE",
            cwd: l.p("v/d"),
            env: vec![
                ("GIT_DIR", gd.clone()),
                ("GIT_WORK_TREE", l.p("v").display().to_string()),
            ],
            opts: vec![],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR + relative GIT_WORK_TREE",
            cwd: l.p("v/d"),
            env: vec![("GIT_DIR", gd.clone()), ("GIT_WORK_TREE", "..".into())],
            opts: vec![],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "--git-dir and --work-tree",
            cwd: l.p("v/d"),
            env: vec![],
            opts: vec![
                format!("--git-dir={gd}"),
                format!("--work-tree={}", l.p("v").display()),
            ],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "--git-dir only",
            cwd: l.p("v"),
            env: vec![],
            opts: vec![format!("--git-dir={gd}")],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(String::new()),
        ],
    ));

    // core.worktree, absolute and relative to the git directory.
    let w = l.git_dir("w", Some(false));
    l.set_core(
        &w,
        "worktree",
        &l.p("w").display().to_string().replace('\\', "/"),
    );
    let gw = w.display().to_string();
    rows.push((
        Case {
            name: "GIT_DIR + core.worktree, subdirectory",
            cwd: l.p("w/d"),
            env: vec![("GIT_DIR", gw.clone())],
            opts: vec![],
        },
        [
            s(&t("w")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR + core.worktree, cwd outside",
            cwd: l.p("outside"),
            env: vec![("GIT_DIR", gw.clone())],
            opts: vec![],
        },
        [
            s(&t("w")),
            s("false"),
            s("false"),
            s(""),
            s(&t("w")),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "GIT_WORK_TREE wins over core.worktree",
            cwd: l.p("v/d"),
            env: vec![
                ("GIT_DIR", gw.clone()),
                ("GIT_WORK_TREE", l.p("v").display().to_string()),
            ],
            opts: vec![],
        },
        [
            s(&t("v")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    let r = l.git_dir("r", Some(false));
    l.set_core(&r, "worktree", "../r");
    rows.push((
        Case {
            name: "GIT_DIR + relative core.worktree",
            cwd: l.p("r/d"),
            env: vec![("GIT_DIR", r.display().to_string())],
            opts: vec![],
        },
        [
            s(&t("r")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));

    // core.bare absent: not bare when reached through GIT_DIR.
    let n = l.git_dir("n", None);
    rows.push((
        Case {
            name: "core.bare absent, GIT_DIR only",
            cwd: l.p("n"),
            env: vec![("GIT_DIR", n.display().to_string())],
            opts: vec![],
        },
        [
            s(&t("n")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "core.bare absent, cwd is the git directory",
            cwd: n.clone(),
            env: vec![],
            opts: vec![],
        },
        [
            None,
            s("true"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));

    // core.bare = true.
    let b = l.git_dir("b", Some(true));
    let gb = b.display().to_string();
    rows.push((
        Case {
            name: "core.bare = true, GIT_DIR only",
            cwd: l.p("b"),
            env: vec![("GIT_DIR", gb.clone())],
            opts: vec![],
        },
        [
            None,
            s("true"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));
    rows.push((
        Case {
            name: "core.bare = true + GIT_WORK_TREE",
            cwd: l.p("b"),
            env: vec![
                ("GIT_DIR", gb.clone()),
                ("GIT_WORK_TREE", l.p("b").display().to_string()),
            ],
            opts: vec![],
        },
        [
            s(&t("b")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(String::new()),
        ],
    ));
    let bw = l.git_dir("bw", Some(true));
    l.set_core(
        &bw,
        "worktree",
        &l.p("bw").display().to_string().replace('\\', "/"),
    );
    rows.push((
        Case {
            name: "core.bare = true + core.worktree",
            cwd: l.p("bw"),
            env: vec![("GIT_DIR", bw.display().to_string())],
            opts: vec![],
        },
        [
            None,
            s("true"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));
    rows.push((
        Case {
            name: "--bare with core.bare = false",
            cwd: l.p("v"),
            env: vec![],
            opts: vec![format!("--git-dir={gd}"), "--bare".into()],
        },
        [
            None,
            s("false"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));
    rows.push((
        Case {
            name: "--bare --work-tree on a bare repository",
            cwd: b.clone(),
            env: vec![],
            opts: vec![
                "--bare".into(),
                format!("--work-tree={}", l.p("b").display()),
            ],
        },
        [
            s(&t("b")),
            s("false"),
            s("false"),
            s(""),
            s(&t("b")),
            Some(String::new()),
        ],
    ));

    // A `.git` file plus core.worktree (the shape of a view and of an absorbed submodule).
    let f = l.git_dir("f", Some(false));
    l.set_core(
        &f,
        "worktree",
        &l.p("f").display().to_string().replace('\\', "/"),
    );
    fs::write(l.p("f/.git"), format!("gitdir: {}\n", f.display())).unwrap();
    rows.push((
        Case {
            name: ".git file + core.worktree, discovered",
            cwd: l.p("f/d"),
            env: vec![],
            opts: vec![],
        },
        [
            s(&t("f")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: ".git file + core.worktree, GIT_DIR only",
            cwd: l.p("f/d"),
            env: vec![("GIT_DIR", f.display().to_string())],
            opts: vec![],
        },
        [
            s(&t("f")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    let x = l.git_dir("x", Some(false));
    l.set_core(
        &x,
        "worktree",
        &l.p("outside").display().to_string().replace('\\', "/"),
    );
    fs::write(l.p("x/.git"), format!("gitdir: {}\n", x.display())).unwrap();
    rows.push((
        Case {
            name: ".git file, core.worktree names another directory",
            cwd: l.p("x/d"),
            env: vec![],
            opts: vec![],
        },
        [
            s(&t("outside")),
            s("false"),
            s("false"),
            s(""),
            s(&t("outside")),
            Some(" D a.txt\n D d/b.txt\n".into()),
        ],
    ));

    // GIT_IMPLICIT_WORK_TREE, which stock git exports as 0 under --bare.
    rows.push((
        Case {
            name: "GIT_DIR + GIT_IMPLICIT_WORK_TREE=0",
            cwd: l.p("v"),
            env: vec![
                ("GIT_DIR", gd.clone()),
                ("GIT_IMPLICIT_WORK_TREE", "0".into()),
            ],
            opts: vec![],
        },
        [
            None,
            s("false"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));
    rows.push((
        Case {
            name: "GIT_DIR + GIT_IMPLICIT_WORK_TREE=maybe",
            cwd: l.p("v"),
            env: vec![
                ("GIT_DIR", gd.clone()),
                ("GIT_IMPLICIT_WORK_TREE", "maybe".into()),
            ],
            opts: vec![],
        },
        [None, None, None, None, None, None],
    ));

    // A relative core.worktree naming a missing directory, and an invalid core.bare.
    let m = l.git_dir("m", Some(false));
    l.set_core(&m, "worktree", "../missing");
    rows.push((
        Case {
            name: "relative core.worktree naming a missing directory",
            cwd: l.p("m"),
            env: vec![("GIT_DIR", m.display().to_string())],
            opts: vec![],
        },
        [None, None, None, None, None, None],
    ));
    let i = l.git_dir("i", None);
    l.set_core(&i, "bare", "maybe");
    rows.push((
        Case {
            name: "core.bare = maybe",
            cwd: l.p("i"),
            env: vec![("GIT_DIR", i.display().to_string())],
            opts: vec![],
        },
        [None, None, None, None, None, None],
    ));

    // GIT_DIR naming a `.git` file: it is followed.
    rows.push((
        Case {
            name: "GIT_DIR names a .git file",
            cwd: l.p("f/d"),
            env: vec![("GIT_DIR", l.p("f/.git").display().to_string())],
            opts: vec![],
        },
        [
            s(&t("f")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));

    // A submodule's git directory under the superproject's `modules/<name>`, laid out as
    // `git submodule` lays it out: a relative core.worktree and a relative `.git` file.
    let sup = l.p("sup");
    arks(&l.root, &["clone", "-q", "src", "sup"]);
    let modules = sup.join(".git/modules");
    fs::create_dir_all(&modules).unwrap();
    arks(&modules, &["clone", "-q", "--bare", "../../../src", "sub"]);
    let sub_gd = modules.join("sub");
    let cfg = fs::read_to_string(sub_gd.join("config")).unwrap();
    fs::write(
        sub_gd.join("config"),
        cfg.replace("bare = true", "bare = false\n\tworktree = ../../../sub"),
    )
    .unwrap();
    fs::create_dir_all(sup.join("sub/d")).unwrap();
    fs::write(sup.join("sub/.git"), "gitdir: ../.git/modules/sub\n").unwrap();
    fs::write(sup.join("sub/a.txt"), "a\n").unwrap();
    fs::write(sup.join("sub/d/b.txt"), "b\n").unwrap();
    ok(
        arks_cmd(&sup.join("sub"))
            .args(["read-tree", "HEAD"])
            .output()
            .unwrap(),
        "read-tree in sub",
    );
    rows.push((
        Case {
            name: "submodule, inside it",
            cwd: sup.join("sub/d"),
            env: vec![],
            opts: vec![],
        },
        [
            s(&t("sup/sub")),
            s("false"),
            s("true"),
            s("d/"),
            s("../"),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "submodule, cwd is modules/sub",
            cwd: sub_gd.clone(),
            env: vec![],
            opts: vec![],
        },
        [
            s(&t("sup/sub")),
            s("false"),
            s("false"),
            s(""),
            s(&t("sup/sub")),
            Some(String::new()),
        ],
    ));
    rows.push((
        Case {
            name: "submodule, GIT_DIR=.git/modules/sub from the superproject",
            cwd: sup.clone(),
            env: vec![("GIT_DIR", ".git/modules/sub".into())],
            opts: vec![],
        },
        [
            s(&t("sup/sub")),
            s("false"),
            s("false"),
            s(""),
            s(&t("sup/sub")),
            Some(String::new()),
        ],
    ));

    // A linked worktree under extensions.worktreeConfig: the shared core.bare applies,
    // and its own config.worktree overrides it.
    arks(&l.root, &["clone", "-q", "src", "lm"]);
    arks(&l.p("lm"), &["worktree", "add", "-q", "../lw1", "-b", "b1"]);
    arks(&l.p("lm"), &["worktree", "add", "-q", "../lw2", "-b", "b2"]);
    let lm_cfg = l.p("lm/.git/config");
    let body = fs::read_to_string(&lm_cfg).unwrap();
    let body = body
        .replace("repositoryformatversion = 0", "repositoryformatversion = 1")
        .replace("bare = false", "bare = true")
        + "[extensions]\n\tworktreeConfig = true\n";
    fs::write(&lm_cfg, body).unwrap();
    fs::write(
        l.p("lm/.git/worktrees/lw2/config.worktree"),
        "[core]\n\tbare = false\n",
    )
    .unwrap();
    rows.push((
        Case {
            name: "linked worktree, worktreeConfig, shared core.bare = true",
            cwd: l.p("lw1"),
            env: vec![],
            opts: vec![],
        },
        [
            None,
            s("true"),
            s("false"),
            s(""),
            Some(String::new()),
            None,
        ],
    ));
    rows.push((
        Case {
            name: "linked worktree, worktreeConfig, config.worktree core.bare = false",
            cwd: l.p("lw2"),
            env: vec![],
            opts: vec![],
        },
        [
            s(&t("lw2")),
            s("false"),
            s("true"),
            s(""),
            s(""),
            Some(String::new()),
        ],
    ));

    // A git directory reached through a symlink, with a relative core.worktree: `..` is
    // taken from the symlink's target, as git's chdir and getcwd take it.
    #[cfg(unix)]
    {
        let y = l.git_dir("y", Some(false));
        l.set_core(&y, "worktree", "../y");
        fs::create_dir_all(l.p("lnk")).unwrap();
        std::os::unix::fs::symlink(&y, l.p("lnk/y.git")).unwrap();
        rows.push((
            Case {
                name: "GIT_DIR through a symlink + relative core.worktree",
                cwd: l.p("y/d"),
                env: vec![("GIT_DIR", l.p("lnk/y.git").display().to_string())],
                opts: vec![],
            },
            [
                s(&t("y")),
                s("false"),
                s("true"),
                s("d/"),
                s("../"),
                Some(String::new()),
            ],
        ));
    }
    rows
}

#[test]
fn work_tree_resolution_fixed_expectations() {
    let l = Layout::new();
    let mut failures = Vec::new();
    for (case, expected) in matrix(&l) {
        for (query, want) in QUERIES.iter().zip(expected.iter()) {
            let r = run(arks_cmd, &case, query, &l.root);
            let out = r.stdout;
            let got = (r.code == Some(0)).then_some(out.clone());
            let matches = match (want, &got) {
                (None, None) => true,
                (Some(w), Some(g)) => w == g,
                _ => false,
            };
            if !matches {
                failures.push(format!(
                    "{}: {:?}: want {want:?}, got {got:?} (stdout {out:?})",
                    case.name, query
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn matches_stock_git_oracle() {
    if !stock_git_available() {
        eprintln!("skipping: stock git is not installed");
        return;
    }
    let l = Layout::new();
    let mut failures = Vec::new();
    let mut compared = 0;
    for (case, _) in matrix(&l) {
        for query in QUERIES {
            let a = run(arks_cmd, &case, query, &l.root);
            let g = run(stock_git_cmd, &case, query, &l.root);
            compared += 1;
            // rev-parse: stdout, exit code and stderr. status: stdout and success only;
            // its exit code and message for a repository without a work tree differ
            // (arks: "error: work tree commands require a non-bare repository", 1; git:
            // "fatal: this operation must be run in a work tree", 128), which predates
            // #1160 and is tracked on its own.
            let same = if query[0] == "rev-parse" {
                (&a.stdout, a.code, &a.stderr) == (&g.stdout, g.code, &g.stderr)
            } else {
                (&a.stdout, a.code == Some(0)) == (&g.stdout, g.code == Some(0))
            };
            if !same {
                failures.push(format!(
                    "{}: {query:?}: git ({:?}, {:?}, {:?}), arks ({:?}, {:?}, {:?})",
                    case.name, g.stdout, g.code, g.stderr, a.stdout, a.code, a.stderr
                ));
            }
        }
    }
    eprintln!("compared {compared} results with stock git");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Stock `git commit` starts a pre-commit hook with `GIT_DIR` set and `GIT_WORK_TREE`
/// unset; arks inside the hook must see the same work tree as git does.
#[cfg(unix)]
#[test]
fn pre_commit_hook_under_stock_git() {
    if !stock_git_available() {
        eprintln!("skipping: stock git is not installed");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let l = Layout::new();
    let h = l.git_dir("h", Some(false));
    fs::write(l.p("h/.git"), format!("gitdir: {}\n", h.display())).unwrap();
    let report = l.p("hook-report");
    for with_core_worktree in [false, true] {
        if with_core_worktree {
            l.set_core(&h, "worktree", &l.p("h").display().to_string());
        }
        fs::create_dir_all(h.join("hooks")).unwrap();
        let hook = h.join("hooks/pre-commit");
        let arks_bin = env!("CARGO_BIN_EXE_arks");
        fs::write(
            &hook,
            format!(
                "#!/bin/sh\n\
                 {{ echo \"GIT_DIR=${{GIT_DIR:+set}} GIT_WORK_TREE=${{GIT_WORK_TREE:-unset}}\"\n\
                 for q in --show-toplevel --is-bare-repository --show-prefix; do\n\
                 echo \"git $q: $(git rev-parse $q 2>&1)\"\n\
                 echo \"arks $q: $(ARKS_PERSONALITY=git '{arks_bin}' rev-parse $q 2>&1)\"\n\
                 done\n\
                 echo \"git status: $(git status --porcelain 2>&1)\"\n\
                 echo \"arks status: $(ARKS_PERSONALITY=git '{arks_bin}' status --porcelain 2>&1)\"\n\
                 }} > '{}'\nexit 1\n",
                report.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(l.p("h/a.txt"), format!("a {with_core_worktree}\n")).unwrap();
        ok(
            stock_git_cmd(&l.p("h"))
                .args(["add", "a.txt"])
                .output()
                .unwrap(),
            "git add",
        );
        let commit = stock_git_cmd(&l.p("h/d"))
            .args(["commit", "-q", "-m", "t"])
            .output()
            .unwrap();
        assert!(!commit.status.success(), "the hook exits 1");
        let body = fs::read_to_string(&report).unwrap();
        let mut lines = body.lines();
        assert_eq!(
            lines.next(),
            Some("GIT_DIR=set GIT_WORK_TREE=unset"),
            "{body}"
        );
        let rest: Vec<&str> = lines.collect();
        for pair in rest.chunks(2) {
            let (g, a) = (pair[0], pair[1]);
            assert_eq!(
                g.strip_prefix("git ").unwrap(),
                a.strip_prefix("arks ").unwrap(),
                "core.worktree={with_core_worktree}\n{body}"
            );
        }
        assert!(
            body.contains(&format!("git --show-toplevel: {}", shown(&l.p("h")))),
            "{body}"
        );
    }
}

/// Under `--bare` stock git exports `GIT_IMPLICIT_WORK_TREE=0` to the programs it starts
/// (git.c `handle_options`); a `!` alias sees it.
#[cfg(unix)]
#[test]
fn bare_option_exports_implicit_work_tree_to_children() {
    let l = Layout::new();
    let b = l.git_dir("eb", Some(true));
    let alias = "alias.e=!echo IMPLICIT=${GIT_IMPLICIT_WORK_TREE-unset}";
    let got = arks(&b, &["--bare", "-c", alias, "e"]);
    assert_eq!(got, "IMPLICIT=0\n");
    let got = arks(&b, &["-c", alias, "e"]);
    assert_eq!(got, "IMPLICIT=unset\n");
    if stock_git_available() {
        let out = stock_git_cmd(&b)
            .args(["--bare", "-c", alias, "e"])
            .output()
            .unwrap();
        assert_eq!(ok(out, "git --bare alias"), "IMPLICIT=0\n");
    }
}
