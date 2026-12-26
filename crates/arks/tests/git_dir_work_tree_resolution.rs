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
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
        )
        .env("GIT_AUTHOR_NAME", "p")
        .env("GIT_AUTHOR_EMAIL", "p@example.invalid")
        .env("GIT_COMMITTER_NAME", "p")
        .env("GIT_COMMITTER_EMAIL", "p@example.invalid")
        .env("GIT_AUTHOR_DATE", FIXED_DATE)
        .env("GIT_COMMITTER_DATE", FIXED_DATE)
        .env("LC_ALL", "C")
        .env("LANGUAGE", "")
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

/// Whether stock git's messages can be compared with arks: the expected messages were
/// measured with stock git 2.43.0, and other versions word some of them differently
/// (2.34.1: "bad boolean config value" for `GIT_IMPLICIT_WORK_TREE`). With another
/// version, stdout and the exit status are still compared, and one line says so.
fn stderr_comparable() -> bool {
    static VERSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let v = VERSION.get_or_init(|| {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|o| text(&o.stdout).trim().to_string())
            .unwrap_or_default()
    });
    let same = v.starts_with("git version 2.43.");
    if !same {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| eprintln!("stderr not compared with {v}"));
    }
    same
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

    // Integer spellings of core.bare and GIT_IMPLICIT_WORK_TREE. Measured: hexadecimal,
    // octal with a leading 0, a unit, and no more than 32 bits.
    for (name, value, bare) in [
        ("core.bare = 0x10", "0x10", Some(true)),
        ("core.bare = 0X0", "0X0", Some(false)),
        ("core.bare = 08", "08", None),
        ("core.bare = 3000000000", "3000000000", None),
        ("core.bare = 2097152k", "2097152k", None),
    ] {
        let dir = l.git_dir(&format!("int{}", rows.len()), None);
        l.set_core(&dir, "bare", value);
        let cwd = dir.with_extension("");
        let want = match bare {
            Some(true) => [
                None,
                s("true"),
                s("false"),
                s(""),
                Some(String::new()),
                None,
            ],
            Some(false) => [
                s(&t(&cwd.file_name().unwrap().to_string_lossy())),
                s("false"),
                s("true"),
                s(""),
                s(""),
                Some(String::new()),
            ],
            None => [None, None, None, None, None, None],
        };
        rows.push((
            Case {
                name,
                cwd,
                env: vec![("GIT_DIR", dir.display().to_string())],
                opts: vec![],
            },
            want,
        ));
    }
    for (name, value, valid) in [
        ("GIT_DIR + GIT_IMPLICIT_WORK_TREE=0x0", "0x0", true),
        (
            "GIT_DIR + GIT_IMPLICIT_WORK_TREE=2147483648",
            "2147483648",
            false,
        ),
    ] {
        rows.push((
            Case {
                name,
                cwd: l.p("v"),
                env: vec![
                    ("GIT_DIR", gd.clone()),
                    ("GIT_IMPLICIT_WORK_TREE", value.into()),
                ],
                opts: vec![],
            },
            if valid {
                [
                    None,
                    s("false"),
                    s("false"),
                    s(""),
                    Some(String::new()),
                    None,
                ]
            } else {
                [None, None, None, None, None, None]
            },
        ));
    }

    // GIT_DIR naming a `.git` file that is not in git's format: `gitdir: ` exactly, then
    // a path.
    for (name, body) in [
        (".git file `gitdir:` with no space", "gitdir:f.git\n"),
        (".git file `gitdir: ` with no path", "gitdir: \n"),
        (".git file path with a trailing space", "gitdir: f.git \n"),
    ] {
        let file = l.p(&format!("gitfile{}", rows.len()));
        fs::write(&file, body).unwrap();
        rows.push((
            Case {
                name,
                cwd: l.p("f"),
                env: vec![("GIT_DIR", file.display().to_string())],
                opts: vec![],
            },
            [None, None, None, None, None, None],
        ));
    }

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
    // taken from the symlink's target, as git prints it.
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
                (&a.stdout, a.code) == (&g.stdout, g.code)
                    && (!stderr_comparable() || a.stderr == g.stderr)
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
                 echo \"git status: $(git status --porcelain 2>&1 | tr '\\n' '|')\"\n\
                 echo \"arks status: $(ARKS_PERSONALITY=git '{arks_bin}' status --porcelain 2>&1 | tr '\\n' '|')\"\n\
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

/// Stock git exports `GIT_IMPLICIT_WORK_TREE=0` to the programs it starts under `--bare`
/// and when it found the repository as a git directory by
/// discovery: in a bare repository and inside a `.git`
/// directory, not in a work tree. A `!` alias sees it.
#[cfg(unix)]
#[test]
fn implicit_work_tree_exported_to_children_as_git_does() {
    let l = Layout::new();
    let b = l.git_dir("eb", Some(true));
    arks(&l.root, &["clone", "-q", "src", "ew"]);
    // A hook reads the variable: 1.x has no aliases (#1536).
    let hook = "#!/bin/sh\necho IMPLICIT=${GIT_IMPLICIT_WORK_TREE-unset}\n";
    for git_dir in [b.clone(), l.p("ew/.git")] {
        let path = git_dir.join("hooks/post-commit");
        fs::create_dir_all(git_dir.join("hooks")).unwrap();
        fs::write(&path, hook).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    // `hook run` sends what the hook prints to standard error.
    let printed = |out: Output, ctx: &str| {
        let words = text(&out.stderr);
        ok(out, ctx);
        words
    };
    let w = l.p("ew").display().to_string();
    let work_tree_opt = format!("--work-tree={w}");
    // Measured: a work tree given as well does not change it.
    let cases: [(&Path, &[&str], Option<&str>, &str); 7] = [
        (&b, &["--bare"], None, "IMPLICIT=0\n"),
        (&b, &[], None, "IMPLICIT=0\n"),
        (&b, &[], Some(&w), "IMPLICIT=0\n"),
        (&b, &[&work_tree_opt], None, "IMPLICIT=0\n"),
        (&l.p("ew/.git"), &[], None, "IMPLICIT=0\n"),
        (&l.p("ew/.git"), &[], Some(&w), "IMPLICIT=0\n"),
        (&l.p("ew"), &[], None, "IMPLICIT=unset\n"),
    ];
    for (dir, opts, env_wt, want) in cases {
        let mut args: Vec<&str> = opts.to_vec();
        args.extend(["hook", "run", "post-commit"]);
        let mut a = arks_cmd(dir);
        if let Some(wt) = env_wt {
            a.env("GIT_WORK_TREE", wt);
        }
        assert_eq!(
            printed(a.args(&args).output().unwrap(), "arks hook"),
            want,
            "arks {args:?} GIT_WORK_TREE={env_wt:?} in {}",
            dir.display()
        );
        if stock_git_available() {
            let mut g = stock_git_cmd(dir);
            if let Some(wt) = env_wt {
                g.env("GIT_WORK_TREE", wt);
            }
            let out = g.args(&args).output().unwrap();
            assert_eq!(
                printed(out, "git hook"),
                want,
                "git {args:?} GIT_WORK_TREE={env_wt:?} in {}",
                dir.display()
            );
        }
    }
}

/// A fatal error while setting up the repository is not swallowed by a fallback: `diff`
/// does not fall back to `--no-index` (stock git dies with status 128).
#[test]
fn fatal_error_is_not_swallowed_by_a_fallback() {
    let l = Layout::new();
    arks(&l.root, &["clone", "-q", "src", "dm"]);
    let cfg = l.p("dm/.git/config");
    let body = fs::read_to_string(&cfg).unwrap();
    fs::write(&cfg, body.replace("bare = false", "bare = maybe")).unwrap();
    let want = "fatal: bad boolean config value 'maybe' for 'core.bare'\n";
    for args in [&["diff"][..], &["diff", "a.txt"], &["diff", "--stat"]] {
        let a = arks_cmd(&l.p("dm")).args(args).output().unwrap();
        assert_eq!(
            (a.status.code(), text(&a.stderr).as_str()),
            (Some(128), want),
            "arks {args:?}"
        );
        if stock_git_available() {
            let g = stock_git_cmd(&l.p("dm")).args(args).output().unwrap();
            assert_eq!(g.status.code(), a.status.code(), "git {args:?}");
            if stderr_comparable() {
                assert_eq!(text(&g.stderr), text(&a.stderr), "git {args:?}");
            }
        }
    }
    // Outside any repository `diff <a> <b>` still compares the two files.
    let a = arks_cmd(&l.p("outside"))
        .env("GIT_CEILING_DIRECTORIES", &l.root)
        .args(["diff", "../src/a.txt", "../src/d/b.txt"])
        .output()
        .unwrap();
    assert_eq!(a.status.code(), Some(1), "{}", text(&a.stderr));
    assert!(text(&a.stdout).contains("-a\n+b\n"), "{}", text(&a.stdout));
}

/// A non-bare repository whose git directory is not named `.git` has a checked-out branch:
/// a push into it is refused (`receive.denyCurrentBranch`), and so is a fetch into it, as
/// stock git refuses them. Bare (`core.bare` true or unset) still takes the push.
#[test]
fn checked_out_branch_of_a_git_dir_not_named_dot_git() {
    let l = Layout::new();
    let have_git = stock_git_available();
    let rejected = " ! [remote rejected] HEAD -> main (branch is currently checked out)";
    for (name, bare) in [("pf", Some(false)), ("pu", None), ("pt", Some(true))] {
        for tool in ["arks", "git"] {
            if tool == "git" && !have_git {
                continue;
            }
            let dst = l.git_dir(&format!("{name}-{tool}"), bare);
            let src = l.p(&format!("push-{name}-{tool}"));
            arks(&l.root, &["clone", "-q", "src", &src.display().to_string()]);
            fs::write(src.join("a.txt"), "a2\n").unwrap();
            arks(&src, &["commit", "-q", "-a", "-m", "two"]);
            let make = if tool == "arks" {
                arks_cmd
            } else {
                stock_git_cmd
            };
            let out = make(&src)
                .args(["push", &dst.display().to_string(), "HEAD:main"])
                .output()
                .unwrap();
            let refused = bare == Some(false);
            assert_eq!(
                out.status.code(),
                Some(if refused { 1 } else { 0 }),
                "{tool} push into {name}: {}",
                text(&out.stderr)
            );
            assert_eq!(
                text(&out.stderr).lines().any(|l| l == rejected),
                refused,
                "{tool} push into {name}: {}",
                text(&out.stderr)
            );
        }
    }
    // Fetch into the branch checked out in a git directory reached through GIT_DIR.
    let mut results = Vec::new();
    for tool in ["arks", "git"] {
        if tool == "git" && !have_git {
            continue;
        }
        let gd = l.git_dir(&format!("fe-{tool}"), Some(false));
        let make = if tool == "arks" {
            arks_cmd
        } else {
            stock_git_cmd
        };
        let out = make(&l.p(&format!("fe-{tool}")))
            .env("GIT_DIR", &gd)
            .args(["fetch", &l.p("src").display().to_string(), "main:main"])
            .output()
            .unwrap();
        let stderr = redact(&text(&out.stderr), &l.root).replace(&format!("fe-{tool}"), "fe");
        results.push((out.status.code(), stderr));
    }
    assert_eq!(results[0].0, Some(128), "{}", results[0].1);
    assert_eq!(
        results[0].1,
        "fatal: refusing to fetch into branch 'refs/heads/main' checked out at '$T/fe.git'\n"
    );
    if results.len() == 2 {
        assert_eq!(results[0].0, results[1].0);
        if stderr_comparable() {
            assert_eq!(results[0].1, results[1].1);
        }
    }
}

/// `core.worktree` read with git's config syntax (escapes, quotes, comments, continuation
/// lines), and an absolute work tree resolved physically as stock git resolves it (its
/// symlinks and `..`; a missing last component kept after its resolved parent).
#[cfg(unix)]
#[test]
fn core_worktree_config_syntax_and_physical_paths() {
    let l = Layout::new();
    let gd = l.git_dir("cs", Some(false));
    for d in [
        "w\\x",
        "w y",
        "w#x",
        "wx",
        "w\tt",
        "w\"q",
        "real/x/wt",
        "real/wt2",
    ] {
        fs::create_dir_all(l.p(d)).unwrap();
    }
    std::os::unix::fs::symlink(l.p("real/x"), l.p("lnk")).unwrap();
    let root = shown(&l.root);
    let ok_top = |d: &str| Some(format!("{root}/{d}\n"));
    let cases: Vec<(String, Option<String>)> = vec![
        ("\tworktree = ../w\\\\x\n".into(), ok_top("w\\x")),
        ("\tworktree = \"../w y\"\n".into(), ok_top("w y")),
        ("\tworktree = ../\"w\" y ; c\n".into(), ok_top("w y")),
        ("\tworktree = \"../w#x\" # c\n".into(), ok_top("w#x")),
        ("\tworktree = ../w\\\nx\n".into(), ok_top("wx")),
        ("\tworktree = ../w\\tt\n".into(), ok_top("w\tt")),
        ("\tworktree = \"../w\\\"q\"\n".into(), ok_top("w\"q")),
        ("\tworktree = ../w\\q\n".into(), None),
        ("\tworktree = \"../w\n".into(), None),
        ("\tworktree\n".into(), None),
        (format!("\tworktree = {root}/lnk/wt\n"), ok_top("real/x/wt")),
        (
            format!("\tworktree = {root}/lnk/../wt2\n"),
            ok_top("real/wt2"),
        ),
        (
            format!("\tworktree = {root}/lnk/missing\n"),
            ok_top("real/x/missing"),
        ),
        (format!("\tworktree = {root}/lnk/no/such\n"), None),
    ];
    let base = "[core]\n\trepositoryformatversion = 0\n\tbare = false\n";
    for (line, want) in cases {
        fs::write(gd.join("config"), format!("{base}{line}")).unwrap();
        let run = |make: fn(&Path) -> Command| {
            let out = make(&l.root)
                .env("GIT_DIR", &gd)
                .args(["rev-parse", "--show-toplevel"])
                .output()
                .unwrap();
            let stdout = out.status.success().then(|| text(&out.stdout));
            (stdout, out.status.code(), text(&out.stderr))
        };
        let a = run(arks_cmd);
        assert_eq!(a.0, want, "arks, config line {line:?}: {}", a.2);
        if stock_git_available() {
            let g = run(stock_git_cmd);
            assert_eq!((&a.0, a.1), (&g.0, g.1), "git, config line {line:?}");
            if stderr_comparable() {
                assert_eq!(a.2, g.2, "git stderr, config line {line:?}");
            }
        }
    }
}

/// The repository config is read as bytes, as stock git reads it (2.43.0, host, advisory):
/// a UTF-8 BOM is skipped and a partial one is a bad line 1; a form feed is not white
/// space; a key before any section is reported and skipped; a value that is not UTF-8
/// hides neither `core.bare` nor an unknown extension; `core.repositoryformatversion` is
/// git's integer, above 1 is refused, and without it (or with `-1`) git ignores
/// `core.bare`.
#[test]
fn repository_config_bytes_as_git_reads_them() {
    let l = Layout::new();
    let gd = l.git_dir("cb", Some(true));
    let cfg = shown(&gd.join("config"));
    let line = |n: u32| format!("fatal: bad config line {n} in file {cfg}\n");
    let ext = "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tunknownext = x\n";
    // (config bytes, stdout of `rev-parse --is-bare-repository`, stderr; None: compare
    // only that both fail)
    let cases: Vec<(Vec<u8>, Option<&str>, Option<String>)> = vec![
        (
            b"\xef\xbb\xbf[core]\n\trepositoryformatversion = 0\n\tbare = true\n".to_vec(),
            Some("true\n"),
            Some(String::new()),
        ),
        (
            b"\xef\xbb[core]\n\tbare = true\n".to_vec(),
            None,
            Some(line(1)),
        ),
        (b"[core]\n\x0c\tbare = true\n".to_vec(), None, Some(line(2))),
        // No repository format version: git ignores core.bare (and core.worktree),
        // so GIT_DIR takes the current directory as the work tree.
        (
            b"[core]\n\tbare = true\n".to_vec(),
            Some("false\n"),
            Some(String::new()),
        ),
        (
            b"[core]\n\trepositoryformatversion = -1\n\tbare = true\n".to_vec(),
            Some("false\n"),
            Some(String::new()),
        ),
        // git prints the vertical tab as `?`; the value is refused either way.
        (b"[core]\n\tbare =\x0btrue\n".to_vec(), None, None),
        (
            b"bare = false\n[core]\n\trepositoryformatversion = 0\n\tbare = true\n".to_vec(),
            Some("true\n"),
            Some("error: key does not contain a section: bare\n".into()),
        ),
        (
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n[user]\n\tname = \xff\n"
                .to_vec(),
            Some("true\n"),
            Some(String::new()),
        ),
        // arks words the refusal as CFG-004 (status 1); git: status 128.
        (
            [ext.as_bytes(), b"[user]\n\tname = \xff\n"].concat(),
            None,
            None,
        ),
        (ext.replace("= 1", "= 0x1").into_bytes(), None, None),
        (
            ext.replace("= 1\n", "= -1\n\tbare = true\n").into_bytes(),
            Some("false\n"),
            Some(String::new()),
        ),
        (
            ext.replace("= 1", "= 1k").into_bytes(),
            None,
            Some("fatal: Expected git repo version <= 1, found 1024\n".into()),
        ),
        (
            ext.replace("= 1", "= one").into_bytes(),
            None,
            Some(format!(
                "fatal: bad numeric config value 'one' for 'core.repositoryformatversion' in file {cfg}: invalid unit\n"
            )),
        ),
    ];
    for (bytes, want_out, want_err) in cases {
        fs::write(gd.join("config"), &bytes).unwrap();
        let shown_cfg = String::from_utf8_lossy(&bytes).into_owned();
        let run = |make: fn(&Path) -> Command| {
            let out = make(&l.root)
                .env("GIT_DIR", &gd)
                .args(["rev-parse", "--is-bare-repository"])
                .output()
                .unwrap();
            let stdout = out.status.success().then(|| text(&out.stdout));
            // The config path as each prints it, with `/` (Windows).
            (
                stdout,
                out.status.code(),
                text(&out.stderr).replace('\\', "/"),
            )
        };
        let a = run(arks_cmd);
        assert_eq!(
            a.0.as_deref(),
            want_out,
            "arks, config {shown_cfg:?}: {}",
            a.2
        );
        if let Some(err) = &want_err {
            assert_eq!(&a.2, err, "arks stderr, config {shown_cfg:?}");
        }
        if stock_git_available() {
            let g = run(stock_git_cmd);
            assert_eq!(a.0, g.0, "git, config {shown_cfg:?}: {}", g.2);
            if want_err.is_some() {
                assert_eq!(a.1, g.1, "git status, config {shown_cfg:?}");
                if stderr_comparable() {
                    assert_eq!(a.2, g.2, "git stderr, config {shown_cfg:?}");
                }
            }
        }
    }
}

/// `diff a b` in a repository git does not accept goes on outside it, as stock git
/// does (2.43.0, host, advisory): unknown extensions and a format version above 1 are a
/// warning, not a fatal error, and git repeats it as `ignoring git dir '<dir>': ...` when
/// it goes on to compare the two paths. `<dir>` is `.git` from the top of the work tree,
/// `.` from inside the git directory, and the git directory's path for a `.git` file;
/// with `GIT_DIR` there is no second warning. The whole stderr is compared.
#[test]
fn diff_outside_a_repository_it_cannot_read_warns_as_git_does() {
    let l = Layout::new();
    arks(&l.root, &["clone", "-q", "src", "dx"]);
    fs::write(l.p("dx/a"), "a\n").unwrap();
    fs::write(l.p("dx/b"), "b\n").unwrap();
    // A `.git` file checkout: `dy/.git` names `dy.git`.
    arks(&l.root, &["clone", "-q", "src", "dy"]);
    fs::rename(l.p("dy/.git"), l.p("dy.git")).unwrap();
    fs::write(
        l.p("dy/.git"),
        format!("gitdir: {}\n", l.p("dy.git").display()),
    )
    .unwrap();
    fs::write(l.p("dy/a"), "a\n").unwrap();
    fs::write(l.p("dy/b"), "b\n").unwrap();
    let gitfile_dir = fs::canonicalize(l.p("dy.git"))
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    let gitfile_dir = gitfile_dir.trim_start_matches("//?/").to_string();
    let cfg = l.p("dx/.git/config");
    let cases = [
        (
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tunknownext = x\n",
            "unknown repository extension found:\n\tunknownext\n",
        ),
        (
            "[core]\n\trepositoryformatversion = 1\n[extensions]\n\tunknownext = x\n\tOtherExt = y\n",
            "unknown repository extensions found:\n\tunknownext\n\totherext\n",
        ),
        (
            "[core]\n\trepositoryformatversion = 2\n",
            "Expected git repo version <= 1, found 2\n",
        ),
    ];
    for (body, report) in cases {
        fs::write(&cfg, body).unwrap();
        fs::write(l.p("dy.git/config"), body).unwrap();
        // (cwd, args, GIT_DIR, the directory the second warning names)
        type Run<'a> = (PathBuf, [&'a str; 3], Option<PathBuf>, Option<&'a str>);
        let runs: [Run; 4] = [
            (l.p("dx"), ["diff", "a", "b"], None, Some(".git")),
            (l.p("dx/.git"), ["diff", "../a", "../b"], None, Some(".")),
            (l.p("dx"), ["diff", "a", "b"], Some(l.p("dx/.git")), None),
            (
                l.p("dy"),
                ["diff", "a", "b"],
                None,
                Some(gitfile_dir.as_str()),
            ),
        ];
        for (cwd, args, git_dir, shown) in &runs {
            let want = match shown {
                Some(d) => format!("warning: {report}warning: ignoring git dir '{d}': {report}"),
                None => format!("warning: {report}"),
            };
            let run = |make: fn(&Path) -> Command| {
                let mut cmd = make(cwd);
                cmd.env("GIT_CEILING_DIRECTORIES", &l.root).args(args);
                if let Some(gd) = git_dir {
                    cmd.env("GIT_DIR", gd);
                }
                let out = cmd.output().unwrap();
                (out.status.code(), text(&out.stdout), text(&out.stderr))
            };
            let a = run(arks_cmd);
            let ctx = format!("config {body:?}, {args:?} in {}", cwd.display());
            assert_eq!(a.2, want, "arks stderr, {ctx}");
            assert_eq!(a.0, Some(1), "arks status, {ctx}: {}", a.2);
            assert!(a.1.contains("-a\n+b\n"), "arks stdout, {ctx}: {}", a.1);
            if stock_git_available() {
                let g = run(stock_git_cmd);
                assert_eq!(a.0, g.0, "git status, {ctx}: {}", g.2);
                assert_eq!(a.1, g.1, "git stdout, {ctx}");
                if stderr_comparable() {
                    assert_eq!(a.2, g.2, "git stderr, {ctx}");
                }
            }
        }
    }
}

/// A work tree whose path holds a byte that is not UTF-8 (`\xff`): stock git uses the
/// bytes of `core.worktree` (absolute and relative) and of `GIT_WORK_TREE` unchanged
/// (2.43.0, host, advisory). A lossy reading would name `w\u{fffd}` instead, so a
/// directory of that name exists too and must not be picked. Unix only: a Windows path
/// is UTF-16 and git for Windows reads config values as UTF-8.
///
/// A file system that refuses such a name (APFS: `EILSEQ`, "Illegal byte sequence")
/// cannot hold the directory, so only the rows that need no directory run there: the
/// same values name a missing directory. The `w\u{fffd}` decoy still exists then, so a
/// lossy reading would find it and succeed where git fails.
#[cfg(unix)]
#[test]
fn work_tree_path_bytes_that_are_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let l = Layout::new();
    arks(&l.root, &["clone", "-q", "src", "nu"]);
    let ff = l.root.join(OsStr::from_bytes(b"w\xff"));
    let lossy = l.root.join("w\u{fffd}");
    let ff_exists = match fs::create_dir(&ff) {
        Ok(()) => true,
        Err(e) if e.raw_os_error() == Some(libc::EILSEQ) => {
            eprintln!(
                "note: this file system refuses a non-UTF-8 name ({e}); the rows with an existing `w\\xff` directory were not run, only those where it is missing"
            );
            false
        }
        Err(e) => panic!("create {}: {e}", ff.display()),
    };
    fs::create_dir_all(&lossy).unwrap();
    if ff_exists {
        fs::write(ff.join("in-ff"), "x\n").unwrap();
    }
    fs::write(lossy.join("in-lossy"), "y\n").unwrap();
    let cfg = l.p("nu/.git/config");
    let with_worktree = |value: &[u8]| {
        let mut body =
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = ".to_vec();
        body.extend_from_slice(value);
        body.push(b'\n');
        fs::write(&cfg, body).unwrap();
    };
    let mut want_top = ff.as_os_str().as_bytes().to_vec();
    want_top.push(b'\n');
    // (config core.worktree, GIT_DIR + GIT_WORK_TREE)
    let mut abs_value = l.root.as_os_str().as_bytes().to_vec();
    abs_value.extend_from_slice(b"/w\xff");
    let cases: [(Option<Vec<u8>>, bool); 3] = [
        (Some(abs_value), false),
        (Some(b"../../w\xff".to_vec()), false),
        (None, true),
    ];
    for (value, env) in &cases {
        match value {
            Some(v) => with_worktree(v),
            None => fs::write(
                &cfg,
                "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
            )
            .unwrap(),
        }
        let run = |make: fn(&Path) -> Command, args: &[&str]| {
            let mut cmd = make(&if *env { l.root.clone() } else { l.p("nu") });
            if *env {
                cmd.env("GIT_DIR", l.p("nu/.git")).env("GIT_WORK_TREE", &ff);
            }
            cmd.args(args).output().unwrap()
        };
        let ctx = format!("core.worktree {value:?}, GIT_WORK_TREE {env}");
        if !ff_exists {
            missing_non_utf8_work_tree(
                &run,
                value.as_ref().is_some_and(|v| !v.starts_with(b"/")),
                &want_top,
                &ctx,
            );
            continue;
        }
        let top = run(arks_cmd, &["rev-parse", "--show-toplevel"]);
        assert_eq!(
            top.stdout,
            want_top,
            "arks toplevel, {ctx}: {}",
            text(&top.stderr)
        );
        let st = run(arks_cmd, &["status", "--porcelain"]);
        let st_out = text(&st.stdout);
        assert!(
            st_out.contains("?? in-ff\n"),
            "arks status, {ctx}: {st_out}"
        );
        assert!(!st_out.contains("in-lossy"), "arks status, {ctx}: {st_out}");
        if stock_git_available() {
            let g_top = run(stock_git_cmd, &["rev-parse", "--show-toplevel"]);
            assert_eq!(top.stdout, g_top.stdout, "git toplevel, {ctx}");
            let g_st = run(stock_git_cmd, &["status", "--porcelain"]);
            assert_eq!(st.stdout, g_st.stdout, "git status, {ctx}");
        }
    }
}

/// Runs arks or stock git with a test's environment and the given arguments.
#[cfg(unix)]
type RunTool<'a> = dyn Fn(fn(&Path) -> Command, &[&str]) -> Output + 'a;

/// The rows of [`work_tree_path_bytes_that_are_not_utf8`] when the `w\xff` directory
/// is missing (stock git 2.43.0, host, advisory): an absolute value is still the top
/// of the work tree and `status` dies as outside one; a relative `core.worktree` dies
/// with `cannot chdir`.
#[cfg(unix)]
fn missing_non_utf8_work_tree(run: &RunTool, relative: bool, want_top: &[u8], ctx: &str) {
    let top = run(arks_cmd, &["rev-parse", "--show-toplevel"]);
    let st = run(arks_cmd, &["status", "--porcelain"]);
    // The reason after the path is the system's `strerror` (ENOENT on Linux; APFS may
    // answer EILSEQ); the whole line is compared with git's below.
    let chdir = "fatal: cannot chdir to '../../w\u{fffd}': ";
    if relative {
        assert_eq!(
            top.status.code(),
            Some(128),
            "arks toplevel, {ctx}: {}",
            text(&top.stderr)
        );
        let (top_err, st_err) = (text(&top.stderr), text(&st.stderr));
        assert!(
            top_err.starts_with(chdir),
            "arks toplevel, {ctx}: {top_err}"
        );
        assert!(st_err.starts_with(chdir), "arks status, {ctx}: {st_err}");
    } else {
        assert_eq!(
            top.stdout,
            want_top,
            "arks toplevel, {ctx}: {}",
            text(&top.stderr)
        );
        assert_eq!(
            text(&st.stderr),
            "fatal: this operation must be run in a work tree\n",
            "arks status, {ctx}"
        );
    }
    assert_eq!(st.status.code(), Some(128), "arks status, {ctx}");
    assert!(
        st.stdout.is_empty(),
        "arks status, {ctx}: {}",
        text(&st.stdout)
    );
    if stock_git_available() {
        let g_top = run(stock_git_cmd, &["rev-parse", "--show-toplevel"]);
        assert_eq!(
            top.status.code(),
            g_top.status.code(),
            "git toplevel status, {ctx}"
        );
        assert_eq!(top.stdout, g_top.stdout, "git toplevel, {ctx}");
        // arks prints the path in a message lossily (stated in the PR).
        assert_eq!(
            text(&top.stderr),
            text(&g_top.stderr),
            "git toplevel stderr, {ctx}"
        );
        let g_st = run(stock_git_cmd, &["status", "--porcelain"]);
        assert_eq!(st.status.code(), g_st.status.code(), "git status, {ctx}");
        assert_eq!(st.stdout, g_st.stdout, "git status, {ctx}");
        assert_eq!(
            text(&st.stderr),
            text(&g_st.stderr),
            "git status stderr, {ctx}"
        );
    }
}
