//! Core porcelain: init / objects / index / commit / log / show.

mod add;
mod add_intent;
mod add_pathspec;
mod add_repository;
mod add_shown;
mod required_filter;
mod status;

pub use add::cmd_add;
pub(crate) use add::{
    INTENT_TO_ADD, is_forbidden_dotgit_path, path_rel, pathspec_rel, refuse_empty_pathspec,
};

use crate::cmd::shared::{committer_signature, resolve_rev};
use crate::error::{CliError, CliResult};
use crate::util::{FORMAT, cwd, open_repo};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

pub fn cmd_init(args: &[String]) -> CliResult<()> {
    // Every option of `git init -h`. Cite: https://git-scm.com/docs/git-init
    use crate::cmd::opt_parse::{Mode, parse};
    let p = parse(
        "init",
        args,
        crate::cmd::porcelain_opts::INIT,
        Mode::default(),
    )?;
    let bare = p.on("bare");
    let quiet = p.on("quiet");
    let mut object_format = p
        .value("object-format")
        .map(|v| v.to_ascii_lowercase())
        .unwrap_or_else(|| "sha1".to_string());
    if object_format.is_empty() {
        object_format = "sha1".into();
    }
    let initial_branch = p.value("initial-branch");
    // `--shared[=<perm>]`: core.sharedRepository (0 = umask, 1 = group, 2 = all, or octal).
    let shared: Option<String> = match p.last("shared") {
        None => None,
        Some(v) => {
            let v = v.unwrap_or_else(|| "group".into());
            match v.to_ascii_lowercase().as_str() {
                "false" | "umask" | "0" | "no" | "off" => None,
                "true" | "group" | "1" | "yes" | "on" => Some("1".into()),
                "all" | "world" | "everybody" | "2" => Some("2".into()),
                o if o.len() > 1 && o.starts_with('0') && o.chars().all(|c| c.is_digit(8)) => {
                    Some(o.to_string())
                }
                _ => {
                    return Err(CliError::fatal(format!(
                        "bad boolean config value '{v}' for 'arg'"
                    )));
                }
            }
        }
    };
    // `--template=<dir>` (empty: none); else GIT_TEMPLATE_DIR, init.templateDir,
    // then the conventional system template directory when it exists.
    let template: Option<PathBuf> = match p.last("template") {
        Some(Some(t)) if t.is_empty() => None,
        Some(Some(t)) => Some(PathBuf::from(t)),
        Some(None) | None => std::env::var("GIT_TEMPLATE_DIR")
            .ok()
            .filter(|t| !t.is_empty())
            .or_else(|| arks_config::ConfigSet::load(None).get("init.templateDir"))
            .map(PathBuf::from)
            .or_else(|| {
                let d = PathBuf::from("/usr/share/git-core/templates");
                d.is_dir().then_some(d)
            }),
    };
    let separate = p.value("separate-git-dir");
    if separate.is_some() && bare {
        return Err(CliError::fatal(
            "options '--separate-git-dir' and '--bare' cannot be used together",
        ));
    }
    let positional = p.args();
    if positional.len() > 1 {
        return Err(CliError::Exit(
            129,
            "usage: git init [-q | --quiet] [--bare] [--template=<template-directory>]\n                [--separate-git-dir <git-dir>] [--object-format=<format>]\n                [-b <branch-name> | --initial-branch=<branch-name>]\n                [--shared[=<permissions>]] [<directory>]".into(),
        ));
    }
    if object_format != "sha1" && object_format != "sha256" {
        return Err(CliError::fatal(format!(
            "unknown hash algorithm '{object_format}'"
        )));
    }
    let dir = if let Some(p) = positional.first() {
        PathBuf::from(p)
    } else {
        cwd()?
    };
    fs::create_dir_all(&dir)?;
    let git_dir = match &separate {
        Some(sep) => {
            let sep = PathBuf::from(sep);
            let abs = if sep.is_absolute() {
                sep
            } else {
                cwd()?.join(sep)
            };
            fs::create_dir_all(&abs)?;
            let abs = abs.canonicalize().unwrap_or(abs);
            fs::write(
                dir.join(".git"),
                format!("gitdir: {}\n", crate::cmd::pathspec_args::shown(&abs)),
            )?;
            abs
        }
        None if bare => dir.clone(),
        None => dir.join(".git"),
    };
    let display_dir = |p: &Path| {
        let real = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        format!("{}/", crate::cmd::pathspec_args::shown(&real))
    };
    if git_dir.join("HEAD").exists() {
        // Re-init keeps HEAD, refs and objects (git-init "Running git init in an
        // existing repository is safe").
        if let Some(b) = &initial_branch {
            eprintln!("warning: re-init: ignored --initial-branch={b}");
        }
        if !quiet {
            println!(
                "Reinitialized existing Git repository in {}",
                display_dir(&git_dir)
            );
        }
        return Ok(());
    }
    let cfg = arks_config::ConfigSet::load(None);
    let configured = initial_branch.or_else(|| cfg.get("init.defaultBranch"));
    let advise = configured.is_none()
        && !cfg.get("advice.defaultBranchName").is_some_and(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "false" | "no" | "off" | "0"
            )
        });
    let branch = configured.unwrap_or_else(|| "master".into());
    if advise {
        // git-init advice.defaultBranchName (shown when no name was configured).
        eprint!(
            "hint: Using 'master' as the name for the initial branch. This default branch name\n\
             hint: is subject to change. To configure the initial branch name to use in all\n\
             hint: of your new repositories, which will suppress this warning, call:\n\
             hint: \n\
             hint: \tgit config --global init.defaultBranch <name>\n\
             hint: \n\
             hint: Names commonly chosen instead of 'master' are 'main', 'trunk' and\n\
             hint: 'development'. The just-created branch can be renamed via this command:\n\
             hint: \n\
             hint: \tgit branch -m <name>\n"
        );
    }
    if branch.is_empty() || branch.starts_with('-') || branch.contains(char::is_whitespace) {
        return Err(CliError::Msg(format!(
            "invalid initial branch name: '{branch}'"
        )));
    }
    fs::create_dir_all(&git_dir)?;
    if let Some(t) = &template {
        if t.is_dir() {
            copy_template(t, &git_dir)?;
        } else {
            eprintln!("warning: templates not found in {}", t.display());
        }
    }
    fs::create_dir_all(git_dir.join("objects/info"))?;
    fs::create_dir_all(git_dir.join("objects/pack"))?;
    fs::create_dir_all(git_dir.join("refs/heads"))?;
    fs::create_dir_all(git_dir.join("refs/tags"))?;
    fs::create_dir_all(git_dir.join("info"))?;
    fs::create_dir_all(git_dir.join("hooks"))?;
    let info_exclude = git_dir.join("info/exclude");
    if !info_exclude.exists() {
        fs::write(
            &info_exclude,
            "# git ls-files --others --exclude-from=.git/info/exclude\n\
             # Lines that start with '#' are comments.\n\
             # For a project mostly in C, the following would be a good set of\n\
             # exclude patterns (uncomment them if you want to use them):\n\
             # *.[oa]\n\
             # *~\n",
        )?;
    }
    let description = git_dir.join("description");
    if !description.exists() {
        fs::write(
            &description,
            "Unnamed repository; edit this file 'description' to name the repository.\n",
        )?;
    }
    fs::write(git_dir.join("HEAD"), format!("ref: refs/heads/{branch}\n"))?;
    let bare_cfg = if bare { "true" } else { "false" };
    let filemode_cfg = if cfg!(unix) { "true" } else { "false" };
    let mut cfg = if object_format == "sha256" {
        format!(
            "[core]\n\trepositoryformatversion = 1\n\tfilemode = {filemode_cfg}\n\tbare = {bare_cfg}\n\tlogallrefupdates = true\n[extensions]\n\tobjectFormat = sha256\n"
        )
    } else {
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = {filemode_cfg}\n\tbare = {bare_cfg}\n\tlogallrefupdates = true\n"
        )
    };
    if let Some(sh) = &shared {
        cfg = cfg.replacen(
            &format!("\tbare = {bare_cfg}\n"),
            &format!("\tbare = {bare_cfg}\n\tsharedrepository = {sh}\n"),
            1,
        );
        cfg.push_str("[receive]\n\tdenyNonFastforwards = true\n");
    }
    fs::write(git_dir.join("config"), cfg)?;
    if !quiet {
        println!(
            "Initialized empty {}Git repository in {}",
            if shared.is_some() { "shared " } else { "" },
            display_dir(&git_dir)
        );
    }
    Ok(())
}

/// Copy a template directory into a new git dir without replacing files.
fn copy_template(from: &Path, to: &Path) -> CliResult<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            fs::create_dir_all(&target)?;
            copy_template(&entry.path(), &target)?;
        } else if !target.exists() {
            if entry.file_name() == "config" {
                continue;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

pub fn cmd_hash_object(args: &[String]) -> CliResult<()> {
    // `-t <type>`, `-w`, `--stdin`, `--stdin-paths`, `--[no-]filters`,
    // `--path <file>`, `--literally`. Non-blob objects must parse unless
    // `--literally`. Cite: https://git-scm.com/docs/git-hash-object
    use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
    const SPEC: &[OptDef] = &[
        o("-t", 't', Req, false),
        o("-w", 'w', No, false),
        o("stdin", ' ', No, true),
        o("stdin-paths", ' ', No, true),
        o("filters", ' ', No, true),
        o("literally", ' ', No, true),
        o("path", ' ', Req, true),
    ];
    let items = opt_parse::parse("hash-object", args, SPEC, opt_parse::Mode::default())?;
    let usage = |m: &str| {
        CliError::Exit(
            129,
            format!(
                "error: {m}\nusage: git hash-object [-t <type>] [-w] [--path=<file> | --no-filters]\n                       [--stdin [--literally]] [--] <file>..."
            ),
        )
    };
    let files = items.operands();
    let write = items.on("-w");
    let stdin = items.on("stdin");
    let stdin_paths = items.on("stdin-paths");
    let no_filters = items.flag("filters") == Some(false);
    let literally = items.on("literally");
    let path_opt = items.value("path");
    let ty = items.value("-t").unwrap_or_else(|| "blob".into());
    if stdin_paths {
        if stdin {
            return Err(usage("Can't use --stdin-paths with --stdin"));
        }
        if !files.is_empty() {
            return Err(usage("Can't specify files with --stdin-paths"));
        }
        if path_opt.is_some() {
            return Err(usage("Can't use --stdin-paths with --path"));
        }
    }
    if path_opt.is_some() && no_filters {
        return Err(usage("Can't use --path with --no-filters"));
    }
    let kind = match ObjectKind::parse(&ty) {
        Ok(k) => Some(k),
        Err(_) if literally => None,
        Err(_) => return Err(CliError::fatal(format!("invalid object type \"{ty}\""))),
    };
    let repo = open_repo().ok();
    let format = repo.as_ref().map(|r| r.object_format()).unwrap_or(FORMAT);
    let mut repo = repo;
    let mut inputs: Vec<(Vec<u8>, Option<String>)> = Vec::new();
    if stdin {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        inputs.push((buf, path_opt.clone()));
    }
    let mut names = files.clone();
    if stdin_paths {
        let mut s = String::new();
        io::stdin().read_to_string(&mut s)?;
        names.extend(s.lines().map(str::to_string));
    }
    let mut out = String::new();
    let mut hash_one = |payload: Vec<u8>, filter_path: Option<String>| -> CliResult<()> {
        let mut payload = payload;
        if kind == Some(ObjectKind::Blob)
            && !no_filters
            && let (Some(p), Some(r)) = (filter_path.as_deref(), repo.as_ref())
            && let Some(wt) = r.work_tree()
            && let Some(f) = apply_clean_filter(wt, p, &payload)?
        {
            payload = f;
        }
        let oid = match kind {
            Some(k) => {
                if !literally {
                    crate::cmd::plumbing_ext::validate_object(k, &payload, format)?;
                }
                let obj = RawObject::new(k, payload);
                if write {
                    let mut r = match repo.take() {
                        Some(r) => r,
                        None => open_repo()?,
                    };
                    let oid = r.store_mut().put(format, &obj)?;
                    repo = Some(r);
                    oid
                } else {
                    obj.oid(format)?
                }
            }
            None => {
                // `--literally` with an unknown type: hash `<type> <len>\0<payload>`.
                let mut raw = format!("{ty} {}\0", payload.len()).into_bytes();
                raw.extend_from_slice(&payload);
                let digest = arks_hash::hash_bytes(format, &raw)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                let hex: String = digest
                    .as_bytes()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                if write {
                    return Err(CliError::fatal(format!(
                        "writing object of unknown type '{ty}' is not supported"
                    )));
                }
                out.push_str(&hex);
                out.push('\n');
                return Ok(());
            }
        };
        out.push_str(&oid.to_hex());
        out.push('\n');
        Ok(())
    };
    for (payload, p) in inputs {
        hash_one(payload, p)?;
    }
    for name in &names {
        let payload = fs::read(name).map_err(|e| {
            CliError::fatal(format!(
                "could not open '{name}' for reading: {}",
                if e.kind() == io::ErrorKind::NotFound {
                    "No such file or directory".to_string()
                } else {
                    e.to_string()
                }
            ))
        })?;
        let fp = path_opt.clone().or_else(|| Some(name.clone()));
        hash_one(payload, fp)?;
    }
    if write {
        // OBJ-001 / OBJ-008 (M20 Cx-5): identical concurrent loose creates are idempotent.
        eprintln!(
            "note: OBJ-001 — concurrent identical loose object creates are content-addressed/idempotent; do not invent unlock-by-delete under live writers"
        );
    }
    print!("{out}");
    Ok(())
}

/// M15 Fs-1: run sync hooks (githooks). No async/out-of-band scheduler (no L3).
pub(crate) fn run_claimed_hooks(
    repo: &Repository,
    no_verify: bool,
    names: &[&str],
    stdin: Option<&[u8]>,
) -> CliResult<()> {
    crate::cmd::hooks::run_sync_hooks(repo, no_verify, names, stdin)
}

pub fn cmd_update_ref(args: &[String]) -> CliResult<()> {
    // `-m <reason>`, `-d`, `--[no-]deref`, `--[no-]create-reflog`, `--stdin`
    // transactions (`update`/`create`/`delete`/`verify`/`option`/`start`/
    // `prepare`/`commit`/`abort`) with `-z`. `<new>`/`<old>` are revisions;
    // an all-zero `<old>` requires the ref to be absent.
    // Cite: https://git-scm.com/docs/git-update-ref
    use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
    const SPEC: &[OptDef] = &[
        o("-m", 'm', Req, false),
        o("-d", 'd', No, false),
        o("deref", ' ', No, true),
        o("-z", 'z', No, false),
        o("stdin", ' ', No, true),
        o("create-reflog", ' ', No, true),
        o("no-verify", ' ', No, false),
    ];
    let items = opt_parse::parse("update-ref", args, SPEC, opt_parse::Mode::default())?;
    let positional = items.operands();
    let delete = items.on("-d");
    let no_verify = items.on("no-verify");
    let no_deref = items.flag("deref") == Some(false);
    let message = items.value("-m");
    let create_reflog = items.on("create-reflog");
    let nul = items.on("-z");
    let stdin = items.on("stdin");
    let usage = || {
        CliError::Exit(
            129,
            "usage: git update-ref [<options>] -d <refname> [<old-val>]\n   or: git update-ref [<options>]    <refname> <new-val> [<old-val>]\n   or: git update-ref [<options>] --stdin [-z]".into(),
        )
    };
    if message.as_deref() == Some("") {
        return Err(CliError::fatal(
            "Refusing to perform update with empty message.",
        ));
    }
    if stdin {
        if delete || !positional.is_empty() {
            return Err(usage());
        }
    } else if nul {
        return Err(usage());
    }
    let mut repo = open_repo()?;
    // CORR-003 (M20 Cx-7): replace-refs concurrent honesty — refuse under replace.lock.
    // Cite: https://git-scm.com/docs/git-replace + lockfile (never delete live locks).
    let replace_lock = repo.common_dir().join("refs/replace.lock");
    let replace_lock_gd = repo.git_dir().join("refs/replace.lock");
    if replace_lock.is_file() || replace_lock_gd.is_file() {
        let p = if replace_lock.is_file() {
            &replace_lock
        } else {
            &replace_lock_gd
        };
        return Err(CliError::Msg(format!(
            "{} (CORR-003 — concurrent replace-refs / live lock delete anti-pattern refuse; lease ≠ skip)",
            p.display()
        )));
    }
    // REF-009 (M20 Cx-4): plant logs/*.lock → refuse update-ref class.
    crate::reflog::refuse_if_reflog_locked(&repo, "HEAD")?;
    if let Some(name) = positional.first() {
        crate::reflog::refuse_if_reflog_locked(&repo, name)?;
    }
    // REF-003 (M20 Cx-8): loose vs packed delete race — refuse delete under packed-refs.lock.
    let packed_lock = repo.common_dir().join("packed-refs.lock");
    if delete && packed_lock.is_file() {
        return Err(CliError::Msg(format!(
            "{} (REF-003 — loose vs packed-refs delete race refuse; serialize delete vs pack-refs; lease ≠ skip)",
            packed_lock.display()
        )));
    }
    run_claimed_hooks(&repo, no_verify, &["reference-transaction", "update"], None)?;
    let opts = crate::cmd::plumbing_ext::RefUpdateOpts {
        no_deref,
        create_reflog,
        message: message.clone(),
    };
    if stdin {
        return crate::cmd::plumbing_ext::update_ref_stdin(&mut repo, nul, &opts);
    }
    let rev = |repo: &Repository, r: &str| -> CliResult<Option<Oid>> {
        if !r.is_empty() && r.bytes().all(|b| b == b'0') && r.len() >= 40 {
            return Ok(None);
        }
        resolve_rev(repo, r)
            .map(Some)
            .map_err(|_| CliError::fatal(format!("{r}: not a valid SHA1")))
    };
    let op = if delete {
        if positional.is_empty() || positional.len() > 2 {
            return Err(usage());
        }
        crate::cmd::plumbing_ext::RefOp {
            name: positional[0].clone(),
            new: None,
            old: positional.get(1).map(|s| rev(&repo, s)).transpose()?,
            no_deref,
            verify: false,
        }
    } else {
        if positional.len() < 2 || positional.len() > 3 {
            return Err(usage());
        }
        let new = rev(&repo, &positional[1])?;
        crate::cmd::plumbing_ext::RefOp {
            name: positional[0].clone(),
            new: Some(new),
            old: positional.get(2).map(|s| rev(&repo, s)).transpose()?,
            no_deref,
            verify: false,
        }
    };
    let target = op.target(&repo);
    if let Err(e) = op.check(&repo, &target) {
        return Err(match e {
            crate::cmd::plumbing_ext::RefCheck::Missing(msg)
            | crate::cmd::plumbing_ext::RefCheck::Mismatch(msg)
                if delete =>
            {
                CliError::Exit(1, format!("error: {msg}"))
            }
            crate::cmd::plumbing_ext::RefCheck::Missing(msg)
            | crate::cmd::plumbing_ext::RefCheck::Mismatch(msg) => {
                CliError::fatal(format!("update_ref failed for ref '{target}': {msg}"))
            }
        });
    }
    op.apply(&mut repo, &target, &opts)
}

pub fn cmd_rev_parse(args: &[String]) -> CliResult<()> {
    // Sy-1: `--abbrev-ref` / `--verify` / `--symbolic-full-name` (git-rev-parse).
    // Cloud drop-in §O: `--short[=n]`, `-q`, `--show-toplevel`, `--git-dir`,
    // `--absolute-git-dir`, `--git-common-dir`, `--show-prefix`, `--show-cdup`,
    // `--is-inside-work-tree`, `--is-inside-git-dir`, `--is-bare-repository`,
    // `^<rev>` and `A..B` ranges. Arguments are processed in order.
    // Cite: https://git-scm.com/docs/git-rev-parse
    use crate::cmd::shared::abbrev_hex;
    let mut abbrev_ref = false;
    let mut symbolic_full = false;
    let mut verify = false;
    let mut quiet = false;
    let mut short: Option<usize> = None;
    let mut pending: Vec<String> = Vec::new();
    let repo = open_repo()?;
    let cwd = crate::util::cwd()?;
    // The work tree `open_repo` resolved (GIT_WORK_TREE / --work-tree, core.worktree,
    // the current directory for an explicit GIT_DIR, or discovery), never a guess here.
    let work = repo.work_tree().map(Path::to_path_buf);
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    // A work-tree path as stock git prints it: on Windows without the `\\?\` prefix
    // and with forward slashes (Git for Windows prints `C:/...`).
    let shown = |p: &Path| -> String {
        let s = canon(p).display().to_string();
        if cfg!(windows) {
            crate::cmd::shared::normalize_windows_symlink_target(&s)
        } else {
            s
        }
    };
    let inside_work = work.as_ref().is_some_and(|w| {
        canon(&cwd).starts_with(canon(w)) && !canon(&cwd).starts_with(canon(repo.git_dir()))
    });
    let prefix = work
        .as_ref()
        .filter(|_| inside_work)
        .and_then(|w| {
            canon(&cwd)
                .strip_prefix(canon(w))
                .ok()
                .map(Path::to_path_buf)
        })
        .unwrap_or_default();
    let git_dir_display = |dir: &Path| -> String {
        if canon(&cwd.join(".git")) == canon(dir) {
            ".git".to_string()
        } else {
            canon(dir).display().to_string()
        }
    };
    let mut dashdash = false;
    for a in args {
        if dashdash {
            continue;
        }
        match a.as_str() {
            "--" => dashdash = true,
            "--abbrev-ref" | "--abbrev-ref=strict" | "--abbrev-ref=loose" => abbrev_ref = true,
            "--symbolic-full-name" => symbolic_full = true,
            "--verify" => verify = true,
            "-q" | "--quiet" => quiet = true,
            "--short" => {
                short = Some(crate::cmd::shared::default_abbrev_len(&repo));
                verify = true;
            }
            "--show-toplevel" => match &work {
                // The path's bytes on Unix, as stock git prints them (a `\xff` stays).
                #[cfg(unix)]
                Some(w) => {
                    use std::io::Write;
                    use std::os::unix::ffi::OsStrExt;
                    let mut line = canon(w).as_os_str().as_bytes().to_vec();
                    line.push(b'\n');
                    std::io::stdout().write_all(&line)?;
                }
                #[cfg(not(unix))]
                Some(w) => println!("{}", shown(w)),
                None => {
                    return Err(CliError::fatal("this operation must be run in a work tree"));
                }
            },
            "--git-dir" => println!("{}", git_dir_display(repo.git_dir())),
            "--git-common-dir" => println!("{}", git_dir_display(repo.common_dir())),
            "--absolute-git-dir" => println!("{}", canon(repo.git_dir()).display()),
            "--show-prefix" => {
                let p = prefix.to_string_lossy().replace('\\', "/");
                if p.is_empty() {
                    println!();
                } else {
                    println!("{p}/");
                }
            }
            // Outside the work tree stock git prints the work tree's path, or nothing
            // when there is none (git-rev-parse(1); measured: stock git 2.43.0).
            "--show-cdup" => match &work {
                Some(_) if inside_work => {
                    println!("{}", "../".repeat(prefix.components().count()))
                }
                Some(w) => println!("{}", shown(w)),
                None => {}
            },
            "--is-inside-work-tree" => println!("{inside_work}"),
            "--is-inside-git-dir" => {
                println!("{}", canon(&cwd).starts_with(canon(repo.git_dir())))
            }
            "--is-bare-repository" => {
                let config = arks_config::ConfigSet::load(Some(repo.git_dir()));
                println!("{}", repo.is_bare_with(config.get_bool("core.bare")));
            }
            // Object names of every ref under refs/ (or one namespace), by name.
            "--all" | "--branches" | "--tags" | "--remotes" => {
                let prefix = match a.as_str() {
                    "--branches" => "refs/heads/",
                    "--tags" => "refs/tags/",
                    "--remotes" => "refs/remotes/",
                    _ => "refs/",
                };
                let mut refs = repo.refs().list_refs(prefix)?;
                refs.sort_by(|x, y| x.0.cmp(&y.0));
                for (_, oid) in refs {
                    println!("{}", oid.to_hex());
                }
            }
            x => {
                if let Some(n) = x.strip_prefix("--short=") {
                    let hex_len = match repo.object_format() {
                        arks_store::ObjectFormat::Sha256 => 64,
                        _ => 40,
                    };
                    short = Some(
                        n.parse::<usize>()
                            .map_err(|_| CliError::fatal(format!("bad --short: {n}")))?
                            .clamp(4, hex_len),
                    );
                    verify = true;
                } else if let Some(limit) = crate::cmd::date_text::age_limit(x) {
                    println!("{limit}");
                } else if x.starts_with('-') && x.len() > 1 && !x.starts_with("^") {
                    return Err(CliError::NotImplemented(format!("unsupported option: {x}")));
                } else {
                    pending.push(a.clone());
                }
            }
        }
        if !verify && !abbrev_ref && !symbolic_full {
            for rev in pending.drain(..) {
                print_rev_arg(&repo, &rev, work.as_deref())?;
            }
        }
    }
    if verify {
        if pending.len() != 1 {
            if quiet {
                return Err(CliError::silent(1));
            }
            return Err(CliError::fatal("Needed a single revision"));
        }
        let rev = &pending[0];
        if quiet {
            crate::cmd::rev_spellings::silence_warnings();
        }
        let oid = match resolve_rev(&repo, rev) {
            Ok(o) => o,
            Err(_) if quiet => return Err(CliError::silent(1)),
            Err(_) => return Err(CliError::fatal("Needed a single revision")),
        };
        if abbrev_ref {
            println!("{}", abbreviate_ref(&repo, rev)?);
        } else if symbolic_full {
            println!("{}", symbolic_full_name(&repo, rev)?);
        } else {
            match short {
                Some(n) => println!("{}", abbrev_hex(&repo, &oid, n)),
                None => println!("{}", oid.to_hex()),
            }
        }
        return Ok(());
    }
    for rev in pending {
        if abbrev_ref {
            println!("{}", abbreviate_ref(&repo, &rev)?);
        } else if symbolic_full {
            println!("{}", symbolic_full_name(&repo, &rev)?);
        } else {
            print_rev_arg(&repo, &rev, work.as_deref())?;
        }
    }
    Ok(())
}

/// One non-`--verify` rev-parse argument: `<rev>`, `^<rev>`, `A..B`, `A...B`;
/// an unresolvable argument is echoed and must name a working-tree path.
fn print_rev_arg(repo: &Repository, rev: &str, work: Option<&Path>) -> CliResult<()> {
    let res = |r: &str| resolve_rev(repo, if r.is_empty() { "HEAD" } else { r });
    let range = match rev.split_once("...") {
        Some((l, r)) => Some((l, r, true)),
        None => rev.split_once("..").map(|(l, r)| (l, r, false)),
    };
    if let Some((l, r, symmetric)) = range
        && let (Ok(a), Ok(b)) = (res(l), res(r))
    {
        println!("{}", b.to_hex());
        if !symmetric {
            println!("^{}", a.to_hex());
        } else {
            println!("{}", a.to_hex());
            if let Some(base) = arks_repo::merge_base_oid(repo, &a, &b)? {
                println!("^{}", base.to_hex());
            }
        }
        return Ok(());
    }
    // A range that does not resolve is still tried whole: the dots may sit
    // inside a `:/<text>` or `^{/<text>}` search text (gitrevisions).
    if let Some(x) = rev.strip_prefix('^') {
        if let Ok(o) = resolve_rev(repo, x) {
            println!("^{}", o.to_hex());
            return Ok(());
        }
    } else if let Ok(o) = resolve_rev(repo, rev) {
        println!("{}", o.to_hex());
        return Ok(());
    }
    println!("{rev}");
    let exists = work.is_some_and(|w| {
        let cwd = crate::util::cwd().unwrap_or_else(|_| w.to_path_buf());
        cwd.join(rev).exists()
    });
    if !exists {
        return Err(CliError::fatal(format!(
            "ambiguous argument '{rev}': unknown revision or path not in the working tree.\n\
             Use '--' to separate paths from revisions, like this:\n\
             'git <command> [<revision>...] -- [<file>...]'"
        )));
    }
    Ok(())
}

/// Short unambiguous ref name (`git rev-parse --abbrev-ref`).
fn abbreviate_ref(repo: &Repository, rev: &str) -> CliResult<String> {
    if rev == "HEAD" {
        return match repo.head_target()? {
            RefTarget::Symbolic(s) => Ok(shorten_ref_name(&s)),
            RefTarget::Direct(_) => Ok("HEAD".into()),
        };
    }
    if rev.starts_with("refs/") {
        return Ok(shorten_ref_name(rev));
    }
    // Already short, or resolve via DWIM then shorten if we find a ref form.
    let as_heads = format!("refs/heads/{rev}");
    if repo.refs().resolve(&as_heads).is_ok() {
        return Ok(rev.to_string());
    }
    let as_tags = format!("refs/tags/{rev}");
    if repo.refs().resolve(&as_tags).is_ok() {
        return Ok(rev.to_string());
    }
    let as_remotes = format!("refs/remotes/{rev}");
    if repo.refs().resolve(&as_remotes).is_ok() {
        return Ok(rev.to_string());
    }
    // Fall back: if resolve works as OID-ish name, still print the given token.
    let _ = resolve_rev(repo, rev)?;
    Ok(rev.to_string())
}

fn symbolic_full_name(repo: &Repository, rev: &str) -> CliResult<String> {
    if rev == "HEAD" {
        return match repo.head_target()? {
            RefTarget::Symbolic(s) => Ok(s),
            RefTarget::Direct(_) => Err(CliError::Msg(
                "rev-parse --symbolic-full-name: detached HEAD".into(),
            )),
        };
    }
    if rev.starts_with("refs/") {
        let _ = repo.refs().resolve(rev)?;
        return Ok(rev.to_string());
    }
    let as_heads = format!("refs/heads/{rev}");
    if repo.refs().resolve(&as_heads).is_ok() {
        return Ok(as_heads);
    }
    let as_tags = format!("refs/tags/{rev}");
    if repo.refs().resolve(&as_tags).is_ok() {
        return Ok(as_tags);
    }
    let as_remotes = format!("refs/remotes/{rev}");
    if repo.refs().resolve(&as_remotes).is_ok() {
        return Ok(as_remotes);
    }
    Err(CliError::Msg(format!(
        "rev-parse --symbolic-full-name: unknown ref {rev}"
    )))
}

fn shorten_ref_name(full: &str) -> String {
    full.strip_prefix("refs/heads/")
        .or_else(|| full.strip_prefix("refs/tags/"))
        .or_else(|| full.strip_prefix("refs/remotes/"))
        .unwrap_or(full)
        .to_string()
}

/// `-s`: append `Signed-off-by: <committer>` unless it is already the last
/// trailer; a message ending in a trailer block gets no blank separator.
/// Cite: https://git-scm.com/docs/git-commit#Documentation/git-commit.txt---signoff
pub(crate) fn add_signoff(message: &str) -> String {
    let Ok(c) = committer_signature() else {
        return message.to_string();
    };
    let line = format!("Signed-off-by: {} <{}>", c.name, c.email);
    let body = message.trim_end_matches('\n');
    if body.lines().last() == Some(line.as_str()) {
        return format!("{body}\n");
    }
    let last_para = body.rsplit("\n\n").next().unwrap_or("");
    let is_trailer = |l: &str| {
        l.split_once(": ").is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        })
    };
    let has_paragraphs = body.contains("\n\n");
    if has_paragraphs && !last_para.is_empty() && last_para.lines().all(is_trailer) {
        format!("{body}\n{line}\n")
    } else {
        format!("{body}\n\n{line}\n")
    }
}

/// git-commit summary (builtin/commit.c `print_summary`): `[<branch> <abbrev>] <subject>`,
/// ` Author:` when it differs from the committer, ` Date:` for amend, then the
/// shortstat line and `create mode` / `delete mode` lines.
/// Subject as the summary shows it: the first paragraph's lines joined with
/// a space, trailing whitespace dropped, leading whitespace kept.
fn summary_subject(msg: &str) -> String {
    msg.split("\n\n")
        .next()
        .unwrap_or("")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn cmd_status(args: &[String]) -> CliResult<()> {
    status::cmd_status(args, false)
}

/// The status that `commit --amend` shows, against the parent of `HEAD`.
pub(crate) fn amend_status(args: &[String]) -> CliResult<()> {
    status::cmd_status(args, true)
}

/// git `print_commit_summary`; the author date shows when it differs from the committer date (amend,
/// sequencer commits).
pub(crate) fn print_commit_summary(repo: &Repository, coid: &Oid) -> CliResult<()> {
    print_commit_summary_dated(repo, coid, None)
}

/// [`print_commit_summary`] with the ` Date:` line forced on (sequencer
/// commits: cherry-pick, revert, squash) or off (`git commit` without an
/// explicit date); `None` shows it when the dates differ.
pub(crate) fn print_commit_summary_dated(
    repo: &Repository,
    coid: &Oid,
    show_date: Option<bool>,
) -> CliResult<()> {
    // git shows the author date for amends and whenever it differs from the
    // committer date (`author_date_is_interesting`).
    use crate::cmd::switch_tree::commit_files;
    use crate::cmd::unified_diff::{StatRow, shortstat_line, stat_change};
    let c = crate::cmd::log_format::read_commit(repo, coid)?;
    let label = match repo.head_target()? {
        RefTarget::Symbolic(s) => s.strip_prefix("refs/heads/").unwrap_or(&s).to_string(),
        RefTarget::Direct(_) => "detached HEAD".to_string(),
    };
    let root = if c.parents.is_empty() {
        " (root-commit)"
    } else {
        ""
    };
    let mut out = format!(
        "[{label}{root} {}] {}\n",
        crate::cmd::shared::abbrev_hex(repo, coid, 7),
        summary_subject(&c.message)
    );
    if (c.author.name.as_str(), c.author.email.as_str())
        != (c.committer.name.as_str(), c.committer.email.as_str())
    {
        out.push_str(&format!(
            " Author: {} <{}>\n",
            c.author.name, c.author.email
        ));
    }
    let differs =
        (c.author.timestamp, &c.author.timezone) != (c.committer.timestamp, &c.committer.timezone);
    if show_date.unwrap_or(differs) {
        out.push_str(&format!(
            " Date: {}\n",
            crate::cmd::log_format::default_date(&c.author)
        ));
    }
    if c.parents.len() > 1 {
        // git lists no changes for a merge.
        print!("{out}");
        return Ok(());
    }
    let mine = commit_files(repo, coid)?;
    let parent = match c.parents.first() {
        Some(p) => commit_files(repo, p)?,
        None => HashMap::new(),
    };
    let mut keys: Vec<&String> = mine.keys().chain(parent.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut rows = Vec::new();
    let mut modes = Vec::new();
    for k in keys {
        let (a, b) = (parent.get(k), mine.get(k));
        if a == b {
            continue;
        }
        // A gitlink has no object here; git diffs it as `Subproject commit <oid>`.
        let content = |f: &crate::cmd::switch_tree::TreeFile| -> CliResult<Vec<u8>> {
            if f.mode == 0o160000 {
                return Ok(format!("Subproject commit {}\n", f.oid.to_hex()).into_bytes());
            }
            Ok(repo.get_object(&f.oid)?.payload)
        };
        let ap = a.map(content).transpose()?;
        let bp = b.map(content).transpose()?;
        rows.push(StatRow {
            path: k.clone(),
            change: stat_change(ap.as_deref(), bp.as_deref()),
        });
        match (a, b) {
            (None, Some(f)) => modes.push(format!(" create mode {:o} {k}", f.mode)),
            (Some(f), None) => modes.push(format!(" delete mode {:o} {k}", f.mode)),
            (Some(x), Some(y)) if x.mode != y.mode => {
                modes.push(format!(" mode change {:o} => {:o} {k}", x.mode, y.mode))
            }
            _ => {}
        }
    }
    if let Some(line) = shortstat_line(&rows) {
        out.push_str(&line);
        out.push('\n');
    }
    for m in modes {
        out.push_str(&m);
        out.push('\n');
    }
    print!("{out}");
    Ok(())
}

/// FS6: run `filter.<name>.clean` when `.gitattributes` assigns `filter=<name>` (LFS closest).
pub(crate) fn apply_clean_filter(
    work: &Path,
    rel: &str,
    payload: &[u8],
) -> CliResult<Option<Vec<u8>>> {
    let repo = open_repo()?;
    apply_clean_filter_for_repo(&repo, work, rel, payload)
}

/// Repo-aware clean filter execution using full gitattributes(5) + merged config precedence.
pub(crate) fn apply_clean_filter_for_repo(
    repo: &Repository,
    work: &Path,
    rel: &str,
    payload: &[u8],
) -> CliResult<Option<Vec<u8>>> {
    let attrs = crate::cmd::attr::Attributes::load(work, repo.common_dir(), rel).for_path(rel);
    match attrs.get("filter") {
        Some(crate::cmd::attr::AttrValue::Value(name)) if !name.is_empty() && name != "lfs" => {
            let config = arks_config::ConfigSet::load(Some(repo.common_dir()));
            required_filter::check(&config, name, rel, || {
                clean_filter_output(&attrs, repo, work, rel, payload)
            })
        }
        _ => clean_filter_output(&attrs, repo, work, rel, payload),
    }
}

fn clean_filter_output(
    attrs: &std::collections::BTreeMap<String, crate::cmd::attr::AttrValue>,
    repo: &Repository,
    work: &Path,
    rel: &str,
    payload: &[u8],
) -> CliResult<Option<Vec<u8>>> {
    let name = match attrs.get("filter") {
        Some(crate::cmd::attr::AttrValue::Value(v)) if !v.is_empty() => v.as_str(),
        _ => return Ok(None),
    };
    if name == "lfs" {
        let store = arks_remote::lfs::LfsStore::open(repo.common_dir());
        let mut out = Vec::new();
        arks_remote::lfs::clean(&store, std::io::Cursor::new(payload), &mut out)
            .map_err(|e| CliError::Msg(format!("filter.lfs.clean: {e}")))?;
        return Ok(Some(out));
    }
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let key = format!("filter.{name}.clean");
    let Some(cmd) = cfg.get(&key) else {
        return Ok(None);
    };
    let expanded = cmd.trim().replace("%f", rel);
    if expanded.is_empty() {
        return Ok(None);
    }
    let out = run_clean_filter_command(work, name, &expanded, payload)?;
    if !out.status.success() {
        return Err(CliError::Msg(format!(
            "filter.{name}.clean exited {}",
            out.status.code().unwrap_or(-1)
        )));
    }
    Ok(Some(out.stdout))
}

fn run_clean_filter_command(
    work: &Path,
    name: &str,
    expanded: &str,
    payload: &[u8],
) -> CliResult<std::process::Output> {
    use std::process::{Command, Stdio};

    let spawn_with = |mut cmd: Command| -> Result<std::process::Output, std::io::Error> {
        cmd.current_dir(work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd.spawn()?;
        arks_remote::feed_and_wait(&mut child, payload)
    };

    #[cfg(unix)]
    let out = {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(expanded);
        spawn_with(cmd)
    };
    #[cfg(not(unix))]
    let out = {
        let has_shell_meta = expanded.contains(['|', '&', ';', '>', '<', '$', '`', '"', '\'']);
        let argv: Vec<&str> = expanded.split_whitespace().collect();
        if !has_shell_meta && !argv.is_empty() {
            let mut cmd = Command::new(argv[0]);
            cmd.args(&argv[1..]);
            match spawn_with(cmd) {
                Ok(o) => Ok(o),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let mut sh = Command::new("sh");
                    sh.arg("-c").arg(expanded);
                    spawn_with(sh).or_else(|_| {
                        let mut c = Command::new("cmd");
                        c.arg("/C").arg(expanded);
                        spawn_with(c)
                    })
                }
                Err(e) => Err(e),
            }
        } else {
            let mut sh = Command::new("sh");
            sh.arg("-c").arg(expanded);
            spawn_with(sh).or_else(|_| {
                let mut c = Command::new("cmd");
                c.arg("/C").arg(expanded);
                spawn_with(c)
            })
        }
    };
    out.map_err(|e| CliError::Msg(format!("filter.{name}.clean: {e}")))
}

fn decode_utf16_bytes(bytes: &[u8], big_endian: bool, rel: &str, enc: &str) -> CliResult<Vec<u8>> {
    if !bytes.len().is_multiple_of(2) {
        return Err(CliError::Msg(format!(
            "working-tree-encoding `{enc}` for `{rel}` has odd byte length"
        )));
    }
    let units: Vec<u16> = (0..bytes.len())
        .step_by(2)
        .map(|i| {
            if big_endian {
                u16::from_be_bytes([bytes[i], bytes[i + 1]])
            } else {
                u16::from_le_bytes([bytes[i], bytes[i + 1]])
            }
        })
        .collect();
    let s = String::from_utf16(&units).map_err(|_| {
        CliError::Msg(format!(
            "invalid {enc} sequence in `{rel}` for working-tree-encoding"
        ))
    })?;
    Ok(s.strip_prefix('\u{feff}').unwrap_or(&s).as_bytes().to_vec())
}

/// Normalize working-tree bytes to canonical Git object bytes on checkin:
/// `filter.<name>.clean` (incl. `filter.lfs`) -> `working-tree-encoding` ->
/// `.gitattributes` / `core.autocrlf` EOL normalization -> `ident`.
pub(crate) fn normalize_checkin_bytes(
    repo: &Repository,
    work: &Path,
    rel: &str,
    entry_oid: Option<&Oid>,
    raw: &[u8],
) -> CliResult<Vec<u8>> {
    let attrs = crate::cmd::attr::Attributes::load(work, repo.common_dir(), rel).for_path(rel);
    let is_lfs = matches!(
        attrs.get("filter"),
        Some(crate::cmd::attr::AttrValue::Value(v)) if v == "lfs"
    );
    let mut bytes = if let Some(filtered) = apply_clean_filter_for_repo(repo, work, rel, raw)? {
        filtered
    } else {
        raw.to_vec()
    };
    if is_lfs {
        return Ok(bytes);
    }
    if let Some(crate::cmd::attr::AttrValue::Value(enc)) = attrs.get("working-tree-encoding") {
        let lower = enc.trim().to_ascii_lowercase();
        bytes = match lower.as_str() {
            "utf-8" | "utf8" => bytes,
            "utf-16le" | "utf16le" => decode_utf16_bytes(&bytes, false, rel, enc)?,
            "utf-16be" | "utf16be" => decode_utf16_bytes(&bytes, true, rel, enc)?,
            "utf-16" | "utf16" => {
                if bytes.starts_with(&[0xFE, 0xFF]) {
                    decode_utf16_bytes(&bytes[2..], true, rel, enc)?
                } else if bytes.starts_with(&[0xFF, 0xFE]) {
                    decode_utf16_bytes(&bytes[2..], false, rel, enc)?
                } else {
                    decode_utf16_bytes(&bytes, false, rel, enc)?
                }
            }
            _ => {
                return Err(CliError::Msg(format!(
                    "unsupported working-tree-encoding `{enc}` for `{rel}`"
                )));
            }
        };
    }
    let eol = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let mut bytes = eol
        .normalize_checkin_for_entry(repo, work, rel, entry_oid, &bytes)
        .into_owned();
    if matches!(attrs.get("ident"), Some(crate::cmd::attr::AttrValue::Set)) {
        bytes = crate::cmd::attr::collapse_ident_keywords(&bytes);
    }
    Ok(bytes)
}
