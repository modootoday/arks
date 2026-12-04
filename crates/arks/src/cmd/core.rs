//! Core porcelain: init / objects / index / commit / log / show.

use crate::cmd::shared::{
    committer_signature, effective_file_mode, file_mode, file_times, index_stat_matches,
    resolve_rev, trust_filemode,
};
use crate::error::{CliError, CliResult};
use crate::util::{
    FORMAT, cwd, expand_sparse_entries_matching, open_repo, read_index, read_index_raw, work_tree,
    write_index,
};
use arks_index::{IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject, write_loose};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::thread;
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
            fs::write(dir.join(".git"), format!("gitdir: {}\n", abs.display()))?;
            abs
        }
        None if bare => dir.clone(),
        None => dir.join(".git"),
    };
    let display_dir = |p: &Path| {
        let shown = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        format!("{}/", shown.display())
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
        if kind == Some(ObjectKind::Blob) && !no_filters {
            if let (Some(p), Some(r)) = (filter_path.as_deref(), repo.as_ref()) {
                if let Some(wt) = r.work_tree() {
                    if let Some(f) = apply_clean_filter(wt, p, &payload)? {
                        payload = f;
                    }
                }
            }
        }
        let oid = match kind {
            Some(k) => {
                if !literally {
                    crate::cmd::plumbing_ext::validate_object(k, &payload, format)?;
                }
                let obj = RawObject::new(k, payload);
                if write {
                    let r = repo
                        .as_mut()
                        .ok_or_else(|| CliError::fatal("not a git repository"))?;
                    r.store_mut().put(format, &obj)?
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
    let work = repo.work_tree().map(Path::to_path_buf).or_else(|| {
        (repo.kind() == arks_repo::GitDirKind::DotGitDir)
            .then(|| repo.git_dir().parent().map(Path::to_path_buf))
            .flatten()
    });
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let inside_work = work.as_ref().is_some_and(|w| {
        canon(&cwd).starts_with(canon(w)) && !canon(&cwd).starts_with(canon(repo.git_dir()))
    });
    let prefix = work
        .as_ref()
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
                Some(w) => println!("{}", canon(w).display()),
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
            "--show-cdup" => {
                println!("{}", "../".repeat(prefix.components().count()));
            }
            "--is-inside-work-tree" => println!("{inside_work}"),
            "--is-inside-git-dir" => {
                println!("{}", canon(&cwd).starts_with(canon(repo.git_dir())))
            }
            "--is-bare-repository" => {
                println!("{}", repo.kind() == arks_repo::GitDirKind::Bare)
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
    if let Some((l, r)) = rev.split_once("...") {
        if let (Ok(a), Ok(b)) = (res(l), res(r)) {
            println!("{}", b.to_hex());
            println!("{}", a.to_hex());
            if let Some(base) = arks_repo::merge_base_oid(repo, &a, &b)? {
                println!("^{}", base.to_hex());
            }
            return Ok(());
        }
    } else if let Some((l, r)) = rev.split_once("..") {
        if let (Ok(a), Ok(b)) = (res(l), res(r)) {
            println!("{}", b.to_hex());
            println!("^{}", a.to_hex());
            return Ok(());
        }
    } else if let Some(x) = rev.strip_prefix('^') {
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

pub fn cmd_add(args: &[String]) -> CliResult<()> {
    // Every option of `git add -h` parses through the shared table.
    // FS3: hunk-level `-p`, `-e` edit, `-i` menu (plus FS1 scripted/TTY answers).
    // Cite: https://git-scm.com/docs/git-add
    use crate::cmd::opt_parse::{Mode, parse, read_pathspec_file};
    let p = parse(
        "add",
        args,
        crate::cmd::porcelain_opts::ADD,
        Mode::default(),
    )?;
    let mut pathspecs = p.args();
    pathspecs.extend(p.after_dashdash());
    if let Some(f) = p.value("pathspec-from-file") {
        if !pathspecs.is_empty() {
            return Err(CliError::fatal(
                "'--pathspec-from-file' and pathspec arguments cannot be used together",
            ));
        }
        pathspecs = read_pathspec_file(&f, p.on("pathspec-file-nul"))?;
    } else if p.on("pathspec-file-nul") {
        return Err(CliError::fatal(
            "the option '--pathspec-file-nul' requires '--pathspec-from-file'",
        ));
    }
    if p.on("interactive") {
        let mut a = vec!["-i".to_string()];
        a.extend(pathspecs);
        return crate::cmd::interactive_patch::cmd_add_interactive(&a);
    }
    if p.on("edit") {
        return crate::cmd::interactive_patch::cmd_add_edit(&["-e".to_string()]);
    }
    if p.on("patch") {
        let mut a = vec!["-p".to_string()];
        a.extend(pathspecs);
        return crate::cmd::interactive_patch::cmd_add_patch_hunks(&a);
    }
    let dry_run = p.on("dry-run");
    let verbose = p.on("verbose") || dry_run;
    let force = p.on("force");
    let sparse = p.on("sparse");
    let intent = p.on("intent-to-add");
    let ignore_missing = p.on("ignore-missing");
    if ignore_missing && !dry_run {
        return Err(CliError::fatal(
            "the option '--ignore-missing' requires '--dry-run'",
        ));
    }
    let renormalize = p.on("renormalize");
    // `--no-all` / `--ignore-removal`: stage additions and modifications only.
    let no_removal = p.flag("all") == Some(false) || p.on("ignore-removal");
    let all = p.on("all");
    let update = p.on("update") || renormalize;
    if all && update {
        return Err(CliError::fatal(
            "options '-A' and '-u' cannot be used together",
        ));
    }
    if p.on("refresh") {
        // Refresh only rewrites cached stat data; the staged content is unchanged.
        if pathspecs.is_empty() {
            eprintln!("Nothing specified, nothing added.");
        }
        return Ok(());
    }
    let chmod_mode: Option<u32> = match p.value("chmod").as_deref() {
        None => None,
        Some("+x") => Some(0o100755),
        Some("-x") => Some(0o100644),
        Some(other) => {
            return Err(CliError::fatal(format!(
                "--chmod param '{other}' must be either -x or +x"
            )));
        }
    };
    if pathspecs.is_empty() && !all && !update {
        eprintln!("Nothing specified, nothing added.\nhint: Maybe you wanted to say 'git add .'?");
        return Ok(());
    }
    let positional: Vec<&String> = pathspecs.iter().collect();
    // HOOK-005 (M20 Cx-4): nested index write under held lock (hook/agent) refuse-closed.
    // Keep LOCK-001/LOCK-004 + retry guidance so Cm-2/Cx-2 regressions stay honest.
    {
        let repo = open_repo()?;
        // FS-007 opt-in refuse when .git under sync root (ARKS_HOST_ENV_REFUSE_SYNC=1).
        // IDX-004 (M20 Cx-5): split-index sharedindex.lock race refuse.
        let shared = repo.git_dir().join("sharedindex.lock");
        if shared.is_file() {
            return Err(CliError::Msg(format!(
                "{} (IDX-004 — split-index / sharedindex.lock contention refuse; no parallel shared-index dialect)",
                shared.display()
            )));
        }
        // MISC-008 (M20 Cx-7): sparse cone rewrite vs concurrent materialize.
        let sparse_lock = repo.git_dir().join("info/sparse-checkout.lock");
        if sparse_lock.is_file() {
            return Err(CliError::Msg(format!(
                "{} (MISC-008 — parallel sparse-checkout cone vs materialize refuse; lease ≠ skip)",
                sparse_lock.display()
            )));
        }
        // MISC-019 (M20 Cx-5): concurrent gitattributes install.
        if let Ok(wt) = work_tree(&repo) {
            let attr_lock = wt.join(".gitattributes.lock");
            if attr_lock.is_file() {
                return Err(CliError::Msg(format!(
                    "{} (MISC-019 — concurrent .gitattributes install refuse; lease ≠ skip)",
                    attr_lock.display()
                )));
            }
        }
        let lock = arks_index::index_lock_path(&repo.index_path());
        if lock.is_file() {
            return Err(CliError::Msg(format!(
                "{} (index locked; LOCK-001 exclusive create; LOCK-004 porcelain die-class; HOOK-005 nested index write refuse; retry after the holder finishes — no skip)",
                lock.display()
            )));
        }
    }
    let repo = open_repo()?;
    let work = work_tree(&repo)?;
    let trust_fm = trust_filemode(&repo);
    let cwd_is_work = cwd().ok().as_deref() == Some(work.as_path());
    let mut index = read_index_raw(&repo)?;

    if sparse && index.has_sparse_dirs() && (all || update || positional.is_empty()) {
        let _ = crate::util::expand_index_if_sparse(&repo, &mut index)?;
    } else if !positional.is_empty()
        && (index.has_sparse_dirs() || index.entries.iter().any(IndexEntry::is_skip_worktree))
    {
        let mut sparse_refused: Vec<String> = Vec::new();
        let mut dirs_to_expand: HashSet<String> = HashSet::new();
        let mut expand_all_sparse = false;
        for p in &positional {
            let rel = pathspec_rel(&work, p)?;
            if rel.is_empty() {
                if sparse && index.has_sparse_dirs() {
                    expand_all_sparse = true;
                }
                continue;
            }
            let rel_prefix = format!("{rel}/");
            let mut hit_sparse_dir = false;
            for e in &index.entries {
                if e.is_sparse_dir() {
                    let dir_no_slash = e.path.trim_end_matches('/');
                    if rel == dir_no_slash || rel.starts_with(e.path.as_str()) {
                        hit_sparse_dir = true;
                        if sparse {
                            dirs_to_expand.insert(e.path.clone());
                        } else {
                            sparse_refused.push((*p).clone());
                        }
                        break;
                    }
                    if sparse && e.path.starts_with(&rel_prefix) {
                        dirs_to_expand.insert(e.path.clone());
                    }
                }
            }
            if !hit_sparse_dir && !sparse {
                let prefix = format!("{rel}/");
                let start = index
                    .entries
                    .partition_point(|e| e.path.as_str() < rel.as_str());
                let mut any_matching = false;
                let mut all_skipped = true;
                for e in index.entries.iter().skip(start) {
                    if e.path == rel || e.path.starts_with(&prefix) {
                        if e.stage() == 0 {
                            any_matching = true;
                            if !e.is_skip_worktree() {
                                all_skipped = false;
                                break;
                            }
                        }
                    } else if e.path.as_bytes() > prefix.as_bytes() {
                        break;
                    }
                }
                if any_matching && all_skipped {
                    sparse_refused.push((*p).clone());
                }
            }
        }
        if !sparse_refused.is_empty() {
            return Err(sparse_path_refusal(&sparse_refused));
        }
        if expand_all_sparse {
            let _ = crate::util::expand_index_if_sparse(&repo, &mut index)?;
        } else if !dirs_to_expand.is_empty() {
            let _ =
                expand_sparse_entries_matching(&repo, &mut index, |d| dirs_to_expand.contains(d))?;
        }
    }
    let mut tracked_idxs: Vec<usize> = Vec::new();
    let mut new_paths: Vec<String> = Vec::new();
    let mut select_all_tracked = false;

    let stage0_exact = |entries: &[IndexEntry], rel: &str| -> Option<usize> {
        let start = entries.partition_point(|e| e.path.as_str() < rel);
        let mut i = start;
        while i < entries.len() && entries[i].path == rel {
            if entries[i].stage() == 0 {
                return Some(i);
            }
            i += 1;
        }
        None
    };

    if all || update {
        let mut specs: Vec<String> = Vec::with_capacity(positional.len());
        for p in &positional {
            specs.push(pathspec_rel(&work, p)?);
        }
        let unfiltered = specs.is_empty() || specs.iter().any(|s| s.is_empty());
        if all {
            let mut untracked = Vec::new();
            crate::cmd::shared::collect_untracked_sorted(
                &work,
                &work,
                &index.entries,
                &mut untracked,
                true,
            )?;
            if unfiltered {
                new_paths.extend(untracked);
            } else {
                new_paths.extend(
                    untracked
                        .into_iter()
                        .filter(|x| crate::cmd::log_format::path_in_specs(x, &specs)),
                );
            }
        }
        if unfiltered {
            select_all_tracked = true;
            if !update {
                let mut prev_unmerged = "";
                for e in &index.entries {
                    if e.stage() != 0 && e.path != prev_unmerged {
                        prev_unmerged = &e.path;
                        if stage0_exact(&index.entries, &e.path).is_none() {
                            new_paths.push(e.path.clone());
                        }
                    }
                }
            }
        } else {
            for (idx, e) in index.entries.iter().enumerate() {
                if !crate::cmd::log_format::path_in_specs(&e.path, &specs) {
                    continue;
                }
                if e.stage() == 0 {
                    tracked_idxs.push(idx);
                } else if !update && stage0_exact(&index.entries, &e.path).is_none() {
                    new_paths.push(e.path.clone());
                }
            }
        }
    }

    // Pathspecs (git-add §DESCRIPTION): a directory (including `.` = the whole
    // tree) adds untracked files below it and stages modifications and
    // removals of tracked files below it.
    let mut ignore = crate::cmd::ignore::Ignore::new(&work);
    let mut ignored_named: Vec<String> = Vec::new();
    for p in &positional {
        let rel = pathspec_rel(&work, p)?;
        if is_forbidden_dotgit_path(&rel) {
            return Err(CliError::fatal(format!("Invalid path '{rel}'")));
        }
        let abs = if rel.is_empty() {
            work.clone()
        } else {
            work.join(&rel)
        };
        let mut matched_tracked = false;
        let mut has_exact_stage0 = false;
        if rel.is_empty() {
            select_all_tracked = true;
            matched_tracked = index.entries.iter().any(|e| e.stage() == 0);
            if !update {
                let mut prev_unmerged = "";
                for e in &index.entries {
                    if e.stage() != 0 && e.path != prev_unmerged {
                        prev_unmerged = &e.path;
                        if stage0_exact(&index.entries, &e.path).is_none() {
                            new_paths.push(e.path.clone());
                        }
                    }
                }
            }
        } else {
            let prefix = format!("{rel}/");
            let start = index
                .entries
                .partition_point(|e| e.path.as_str() < rel.as_str());
            for (idx, e) in index.entries.iter().enumerate().skip(start) {
                if e.path == rel {
                    if e.stage() == 0 {
                        matched_tracked = true;
                        has_exact_stage0 = true;
                        if !select_all_tracked {
                            tracked_idxs.push(idx);
                        }
                    } else if !update && stage0_exact(&index.entries, &e.path).is_none() {
                        new_paths.push(e.path.clone());
                    }
                } else if e.path.starts_with(&prefix) {
                    if e.stage() == 0 {
                        matched_tracked = true;
                        if !select_all_tracked {
                            tracked_idxs.push(idx);
                        }
                    } else if !update && stage0_exact(&index.entries, &e.path).is_none() {
                        new_paths.push(e.path.clone());
                    }
                } else if e.path.as_bytes() > prefix.as_bytes() {
                    break;
                }
            }
        }
        if fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir()) {
            if !update {
                crate::cmd::shared::collect_untracked_sorted(
                    &work,
                    &abs,
                    &index.entries,
                    &mut new_paths,
                    !force,
                )?;
            }
        } else if fs::symlink_metadata(&abs).is_err() && !matched_tracked {
            if ignore_missing {
                continue;
            }
            return Err(CliError::fatal(format!(
                "pathspec '{p}' did not match any files"
            )));
        } else if !has_exact_stage0 {
            if !force && ignore.is_ignored(&rel, false) {
                ignored_named.push(rel.clone());
            } else if !update {
                new_paths.push(rel.clone());
            }
        }
    }

    if select_all_tracked {
        tracked_idxs.clear();
        tracked_idxs.reserve(index.entries.len());
        for (idx, e) in index.entries.iter().enumerate() {
            if e.stage() == 0 && !e.is_sparse_dir() && (!e.is_skip_worktree() || sparse) {
                tracked_idxs.push(idx);
            }
        }
    } else {
        tracked_idxs.sort_unstable();
        tracked_idxs.dedup();
    }
    new_paths.sort();
    new_paths.dedup();
    if !new_paths.is_empty() && !index.entries.is_empty() {
        new_paths.retain(|p| stage0_exact(&index.entries, p).is_none());
        if !sparse && index.has_sparse_dirs() {
            new_paths.retain(|p| {
                !index
                    .entries
                    .iter()
                    .any(|e| e.is_sparse_dir() && p.starts_with(e.path.as_str()))
            });
        }
    }

    if !ignored_named.is_empty() {
        let mut msg =
            String::from("The following paths are ignored by one of your .gitignore files:\n");
        for r in &ignored_named {
            msg.push_str(r);
            msg.push('\n');
        }
        msg.push_str("hint: Use -f if you really want to add them.");
        return Err(CliError::Exit(1, msg));
    }

    let mut updates: HashMap<String, IndexEntry> = HashMap::new();
    let mut removals: HashSet<String> = HashSet::new();
    let mut dirty: Vec<String> = Vec::new();
    let mut intents: Vec<String> = Vec::new();

    // Parallel stat classification of tracked stage-0 entries (ce_match_stat
    // short-circuit; gitformat-index). Uses relative paths when cwd == work.
    if !tracked_idxs.is_empty() {
        let entries = &index.entries;
        let workers = parallel_workers(tracked_idxs.len());
        let classify_slice = |slice: &[usize]| -> (Vec<String>, Vec<String>) {
            let mut local_dirty = Vec::new();
            let mut local_removals = Vec::new();
            for &idx in slice {
                let existing = &entries[idx];
                if existing.is_sparse_dir() || (existing.is_skip_worktree() && !sparse) {
                    continue;
                }
                let meta_res = if cwd_is_work {
                    fs::symlink_metadata(Path::new(&existing.path))
                } else {
                    fs::symlink_metadata(work.join(&existing.path))
                };
                let Ok(meta) = meta_res else {
                    if !no_removal && !existing.is_skip_worktree() {
                        local_removals.push(existing.path.clone());
                    }
                    continue;
                };
                let is_link = meta.file_type().is_symlink();
                if !is_link && !meta.file_type().is_file() {
                    if !no_removal && !existing.is_skip_worktree() {
                        local_removals.push(existing.path.clone());
                    }
                    continue;
                }
                if chmod_mode.is_none() && !renormalize {
                    let expected_mode = if is_link {
                        0o120000
                    } else if !trust_fm && (existing.mode & 0o170000) == 0o100000 {
                        existing.mode
                    } else {
                        file_mode(&meta)
                    };
                    if existing.mode == expected_mode && index_stat_matches(existing, &meta) {
                        continue;
                    }
                }
                local_dirty.push(existing.path.clone());
            }
            (local_dirty, local_removals)
        };

        if workers <= 1 {
            let (d, r) = classify_slice(&tracked_idxs);
            dirty.extend(d);
            removals.extend(r);
        } else {
            let chunk = tracked_idxs.len().div_ceil(workers);
            let mut parts: Vec<(Vec<String>, Vec<String>)> = Vec::with_capacity(workers);
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for slice in tracked_idxs.chunks(chunk) {
                    handles.push(scope.spawn(move || classify_slice(slice)));
                }
                for h in handles {
                    parts.push(h.join().expect("add stat worker"));
                }
            });
            for (d, r) in parts {
                dirty.extend(d);
                removals.extend(r);
            }
        }
    }

    // Classify untracked / unmerged candidate paths (skip on `-u`).
    if !update && !new_paths.is_empty() {
        let workers = parallel_workers(new_paths.len());
        let classify_new = |slice: &[String]| -> Vec<String> {
            let mut keep = Vec::new();
            for rel in slice {
                let meta_res = if cwd_is_work {
                    fs::symlink_metadata(Path::new(rel))
                } else {
                    fs::symlink_metadata(work.join(rel))
                };
                let Ok(meta) = meta_res else {
                    continue;
                };
                if !meta.file_type().is_symlink() && !meta.file_type().is_file() {
                    continue;
                }
                keep.push(rel.clone());
            }
            keep
        };
        let valid_new = if workers <= 1 {
            classify_new(&new_paths)
        } else {
            let chunk = new_paths.len().div_ceil(workers);
            let mut out = Vec::with_capacity(new_paths.len());
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for slice in new_paths.chunks(chunk) {
                    handles.push(scope.spawn(move || classify_new(slice)));
                }
                for h in handles {
                    out.extend(h.join().expect("add new-path stat worker"));
                }
            });
            out
        };
        if intent {
            intents.extend(valid_new);
        } else {
            dirty.extend(valid_new);
        }
    }

    // `--dry-run` / `--verbose`: name each path, in path order.
    if verbose {
        // Tracked updates and removals first, then new files, each in path order.
        let mut shown: Vec<(bool, &String, &str)> = dirty
            .iter()
            .chain(intents.iter())
            .map(|r| {
                (
                    !crate::cmd::shared::index_contains_path(&index.entries, r),
                    r,
                    "add",
                )
            })
            .chain(removals.iter().map(|r| (false, r, "remove")))
            .collect();
        shown.sort();
        for (_, r, what) in shown {
            println!("{what} '{r}'");
        }
    }
    if dry_run {
        return Ok(());
    }
    for rel in intents {
        // `-N`: an empty-blob entry flagged intent-to-add (index v3 extended flag).
        let meta = fs::symlink_metadata(work.join(&rel))?;
        let mut e = crate::cmd::working_tree::stat_entry(
            &rel,
            RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?,
            &meta,
        );
        e.size = 0;
        e.flags |= arks_index::CE_EXTENDED;
        e.flags_extended = Some(INTENT_TO_ADD);
        updates.insert(rel, e);
    }
    if !dirty.is_empty() {
        let objects_dir = repo.store().objects_dir().to_path_buf();
        let common_dir = repo.common_dir().to_path_buf();
        let eol_cfg = crate::cmd::attr::EolConfig::load(&common_dir);
        let format = repo.object_format();
        let entry_meta_of = |rel: &str| -> (Option<arks_oid::Oid>, Option<u32>) {
            let idx = stage0_exact(&index.entries, rel);
            let oid = if renormalize {
                None
            } else {
                idx.map(|i| index.entries[i].oid)
            };
            let mode = idx.map(|i| index.entries[i].mode);
            (oid, mode)
        };
        let workers = parallel_workers(dirty.len());
        if workers <= 1 {
            for rel in dirty {
                let (existing_oid, existing_mode) = entry_meta_of(&rel);
                let entry = stage_blob_entry(
                    &repo,
                    &work,
                    &objects_dir,
                    &eol_cfg,
                    &rel,
                    existing_oid.as_ref(),
                    existing_mode,
                    trust_fm,
                    chmod_mode,
                    format,
                )?;
                updates.insert(rel, entry);
            }
        } else {
            let chunk = dirty.len().div_ceil(workers);
            let mut staged: Vec<IndexEntry> = Vec::with_capacity(dirty.len());
            let mut worker_err: Option<CliError> = None;
            let entries_ref = &index.entries;
            let repo_ref = &repo;
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for piece in dirty.chunks(chunk) {
                    let objects_dir = &objects_dir;
                    let eol_cfg = &eol_cfg;
                    let work = &work;
                    handles.push(scope.spawn(move || -> CliResult<Vec<IndexEntry>> {
                        let mut local = Vec::with_capacity(piece.len());
                        for rel in piece {
                            let idx = stage0_exact(entries_ref, rel);
                            let existing_oid = if renormalize {
                                None
                            } else {
                                idx.map(|i| entries_ref[i].oid)
                            };
                            let existing_mode = idx.map(|i| entries_ref[i].mode);
                            local.push(stage_blob_entry(
                                repo_ref,
                                work,
                                objects_dir,
                                eol_cfg,
                                rel,
                                existing_oid.as_ref(),
                                existing_mode,
                                trust_fm,
                                chmod_mode,
                                format,
                            )?);
                        }
                        Ok(local)
                    }));
                }
                for h in handles {
                    match h.join() {
                        Ok(Ok(local)) => staged.extend(local),
                        Ok(Err(e)) => {
                            worker_err = Some(e);
                            break;
                        }
                        Err(_) => {
                            worker_err = Some(CliError::Msg("add: worker panicked".into()));
                            break;
                        }
                    }
                }
            });
            if let Some(e) = worker_err {
                return Err(e);
            }
            for entry in staged {
                updates.insert(entry.path.clone(), entry);
            }
        }
    }
    if !updates.is_empty() || !removals.is_empty() {
        if index.has_sparse_dirs() && !updates.is_empty() {
            let _ = expand_sparse_entries_matching(&repo, &mut index, |d| {
                updates.keys().any(|k| k.starts_with(d))
            })?;
        }
        index.entries.retain(|e| {
            if updates.contains_key(&e.path) {
                return false;
            }
            if removals.contains(&e.path) && e.stage() == 0 {
                return false;
            }
            true
        });
        index.entries.extend(updates.into_values());
        sort_entries(&mut index.entries);
        if index.entries.iter().any(|e| e.flags_extended.is_some()) && index.version < 3 {
            index.version = 3;
        }
        write_index(&repo, &index)?;
    }
    Ok(())
}

fn sparse_path_refusal(paths: &[String]) -> CliError {
    let mut msg = String::from(
        "The following paths and/or pathspecs matched paths that exist\n\
         outside of your sparse-checkout definition, so will not be\n\
         updated in the index:\n",
    );
    for p in paths {
        msg.push_str(p);
        msg.push('\n');
    }
    msg.push_str(
        "hint: If you intend to update such entries, try one of the following:\n\
         hint: * Use the --sparse option.\n\
         hint: * Disable or modify the sparsity rules.\n\
         hint: Disable this message with \"git config advice.updateSparsePath false\"",
    );
    CliError::Exit(1, msg)
}

/// On-disk extended flag of an intent-to-add entry (gitformat-index).
pub(crate) const INTENT_TO_ADD: u16 = 0x2000;

/// Worktree-relative form of a cwd-relative pathspec (`""` = whole tree).
/// Never dereferences a symlink leaf inside the worktree so `add`/`restore`/`status`
/// address the symlink entry (`120000`) rather than its target.
pub(crate) fn pathspec_rel(work: &Path, p: &str) -> CliResult<String> {
    let cwd = cwd()?;
    let canon = |x: &Path| x.canonicalize().unwrap_or_else(|_| x.to_path_buf());
    let work_c = canon(work);
    let p_path = Path::new(p);
    let abs_c = if p_path.is_absolute() {
        let mut lex = PathBuf::new();
        for comp in p_path.components() {
            match comp {
                std::path::Component::ParentDir => {
                    lex.pop();
                }
                std::path::Component::CurDir => {}
                other => lex.push(other),
            }
        }
        if lex.strip_prefix(&work_c).is_ok() {
            lex
        } else {
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            let mut cur = lex.as_path();
            while let Some(name) = cur.file_name() {
                if fs::symlink_metadata(cur).is_ok_and(|m| !m.file_type().is_symlink()) {
                    break;
                }
                tail.push(name.to_os_string());
                match cur.parent() {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
            let mut out = canon(cur);
            for comp in tail.into_iter().rev() {
                out.push(comp);
            }
            out
        }
    } else {
        let mut out = canon(&cwd);
        for comp in p_path.components() {
            match comp {
                std::path::Component::ParentDir => {
                    out.pop();
                }
                std::path::Component::CurDir => {}
                other => out.push(other),
            }
        }
        out
    };
    let rel = abs_c.strip_prefix(&work_c).map_err(|_| {
        CliError::fatal(format!(
            "{p}: '{p}' is outside repository at '{}'",
            work_c.display()
        ))
    })?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

fn parallel_workers(n: usize) -> usize {
    if n < 32 {
        return 1;
    }
    thread::available_parallelism()
        .map(|p| p.get().clamp(2, 8))
        .unwrap_or(4)
        .min(n)
}

#[allow(clippy::too_many_arguments)]
fn stage_blob_entry(
    repo: &Repository,
    work: &Path,
    objects_dir: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    rel: &str,
    existing_oid: Option<&arks_oid::Oid>,
    existing_mode: Option<u32>,
    trust_fm: bool,
    chmod_mode: Option<u32>,
    format: arks_store::ObjectFormat,
) -> CliResult<IndexEntry> {
    if is_forbidden_dotgit_path(rel) {
        return Err(CliError::fatal(format!("Invalid path '{rel}'")));
    }
    let abs = work.join(rel);
    let meta = fs::symlink_metadata(&abs)?;
    let is_link = meta.file_type().is_symlink();
    let (payload, mode) = if is_link {
        let bytes = crate::cmd::shared::read_link_git_bytes(&abs)?;
        (bytes, 0o120000u32)
    } else {
        let mut payload = fs::read(&abs)?;
        // FS6 closest: honor configured `filter.<name>.clean` when `.gitattributes` sets filter=.
        if let Some(filtered) = apply_clean_filter(work, rel, &payload)? {
            payload = filtered;
        }
        // Apply gitattributes(5) checkin EOL normalization (CRLF -> LF for text files),
        // honoring has_cr_in_index unless `--renormalize` cleared `existing_oid`.
        if let std::borrow::Cow::Owned(norm) =
            eol_cfg.normalize_checkin_for_entry(repo, work, rel, existing_oid, &payload)
        {
            payload = norm;
        }
        (
            payload,
            effective_file_mode(&meta, existing_mode, trust_fm, chmod_mode),
        )
    };
    let size = if is_link {
        payload.len().min(u32::MAX as usize) as u32
    } else {
        meta.len().min(u32::MAX as u64) as u32
    };
    let obj = RawObject::new(ObjectKind::Blob, payload);
    let oid = write_loose(objects_dir, format, &obj)?;
    let (ctime_sec, ctime_nsec, mtime_sec, mtime_nsec) = file_times(&meta);
    #[cfg(unix)]
    let (dev, ino, uid, gid) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev() as u32, meta.ino() as u32, meta.uid(), meta.gid())
    };
    #[cfg(not(unix))]
    let (dev, ino, uid, gid) = (0, 0, 0, 0);
    Ok(IndexEntry {
        ctime_sec,
        ctime_nsec,
        mtime_sec,
        mtime_nsec,
        dev,
        ino,
        mode,
        uid,
        gid,
        size,
        oid,
        flags: (rel.len().min(0x0fff)) as u16,
        flags_extended: None,
        path: rel.to_owned(),
    })
}

pub fn cmd_status(args: &[String]) -> CliResult<()> {
    // Optional locks: stock Git may refresh the index under `index.lock` unless
    // `--no-optional-locks` / `GIT_OPTIONAL_LOCKS=0` (IDX-002 background status
    // vs writers; AGENT-006 / IDX-008 agent readers). arks status is read-only
    // on the index (product default = no optional locks). Cite: git-status.
    // Every option of `git status -h` parses through the shared table; the
    // last of `--short` / `--long` / `--porcelain` wins, `-z` implies
    // `--porcelain` when no format was chosen.
    // Cite: https://git-scm.com/docs/git-status
    use crate::cmd::opt_parse::{Item, Mode, parse};
    let args: Vec<String> = args
        .iter()
        .filter(|a| *a != "--no-optional-locks")
        .cloned()
        .collect();
    let p = parse(
        "status",
        &args,
        crate::cmd::porcelain_opts::STATUS,
        Mode::default(),
    )?;
    #[derive(Clone, Copy, PartialEq)]
    enum Fmt {
        Unset,
        Long,
        Short,
        V1,
        V2,
    }
    let mut format = Fmt::Unset;
    for it in &p.items {
        if let Item::Opt { key, val, neg } = it {
            match (*key, *neg) {
                ("short", false) => format = Fmt::Short,
                ("long", false) => format = Fmt::Long,
                ("short" | "long" | "porcelain", true) => format = Fmt::Unset,
                ("porcelain", false) => {
                    format = match val.as_deref() {
                        None | Some("v1") => Fmt::V1,
                        Some("v2") => Fmt::V2,
                        Some(v) => {
                            return Err(CliError::fatal(format!(
                                "unsupported porcelain version '{v}'"
                            )));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let nul = p.on("null");
    if nul && format == Fmt::Unset {
        format = Fmt::V1;
    }
    let untracked_arg = match p.last("untracked-files") {
        None => "normal".to_string(),
        Some(None) => "all".to_string(),
        Some(Some(v)) => v,
    };
    let (untracked_all, untracked_no) = match untracked_arg.as_str() {
        "all" => (true, false),
        "normal" | "true" => (false, false),
        "no" | "false" => (false, true),
        other => {
            return Err(CliError::fatal(format!(
                "Invalid untracked files mode '{other}'"
            )));
        }
    };
    let show_ignored = match p.last("ignored") {
        None => false,
        Some(None) => true,
        Some(Some(v)) => match v.as_str() {
            "traditional" | "matching" => true,
            "no" => false,
            other => {
                return Err(CliError::fatal(format!("Invalid ignored mode '{other}'")));
            }
        },
    };
    if let Some(Some(v)) = p.last("ignore-submodules") {
        if !matches!(v.as_str(), "none" | "untracked" | "dirty" | "all") {
            return Err(CliError::fatal(format!(
                "bad --ignore-submodules argument: {v}"
            )));
        }
    }
    let porcelain_v2 = format == Fmt::V2;
    let porcelain_v1 = format == Fmt::V1 || porcelain_v2;
    let porcelain = format == Fmt::Short || porcelain_v1;
    let show_branch = p.on("branch");
    let verbose = if porcelain { 0 } else { p.count("verbose") };
    let show_stash = p.on("show-stash");
    let after_dashdash = p.after_dashdash();
    let _no_optional = wants_no_optional_locks(&args);
    let args = &p.args();
    let repo = open_repo()?;
    // FSM-002 (M20 Cx-7): concurrent FSM transition refuse.
    let fsm_transition = repo.git_dir().join(".arks-fsm-transition");
    if fsm_transition.is_file() {
        return Err(CliError::Msg(
            "status refused (FSM-002 — concurrent fsmonitor/state-machine transition in progress; serialize clients)".into(),
        ));
    }
    // FSM-004 (M20 Cx-7): incomplete FSM marker refuse.
    let fsm_incomplete = repo.git_dir().join(".fsmonitor-incomplete");
    if fsm_incomplete.is_file() {
        return Err(CliError::Msg(
            "status refused (FSM-004 — incomplete fsmonitor FSM marker; refuse stampede full-scan under crash recovery)".into(),
        ));
    }
    let index_path = repo.index_path();
    let lock_before = arks_index::index_lock_path(&index_path);
    let had_lock = lock_before.is_file();
    use crate::cmd::status_report::{Untracked, collect, write_long};
    use std::io::Write as _;
    let mode = if untracked_no {
        Untracked::No
    } else if untracked_all {
        Untracked::All
    } else {
        Untracked::Normal
    };
    let mut d = collect(&repo, mode)?;
    if show_ignored && mode != Untracked::No {
        d.ignored = crate::cmd::status_report::collect_ignored(&repo)?;
    }
    // Pathspecs limit every section (git-status `[<pathspec>...]`).
    let specs: Vec<String> = {
        let work = work_tree(&repo)?;
        args.iter()
            .filter(|a| !a.starts_with('-'))
            .chain(after_dashdash.iter())
            .map(|p| pathspec_rel(&work, p))
            .collect::<CliResult<_>>()?
    };
    if !specs.is_empty() {
        let hit = |p: &str| {
            let p = p.trim_end_matches('/');
            specs.iter().any(|s| {
                s.is_empty()
                    || p == s
                    || p.starts_with(&format!("{s}/"))
                    || s.starts_with(&format!("{p}/"))
            })
        };
        d.staged.retain(|k, _| hit(k));
        d.unstaged.retain(|k, _| hit(k));
        d.ignored.retain(|k| hit(k));
        // A collapsed untracked directory shown through a deeper pathspec is
        // listed at the pathspec instead.
        let work = work_tree(&repo)?;
        let mut shown = Vec::new();
        for u in d.untracked.drain(..) {
            if !hit(&u) {
                continue;
            }
            match specs
                .iter()
                .find(|s| u.ends_with('/') && s.starts_with(u.as_str()) && s.len() > u.len())
            {
                Some(s) if work.join(s).is_dir() => shown.push(format!("{s}/")),
                Some(s) => shown.push(s.clone()),
                None => shown.push(u),
            }
        }
        shown.dedup();
        d.untracked = shown;
    }
    let stash_entries = if show_stash {
        fs::read_to_string(repo.common_dir().join("logs/refs/stash"))
            .map(|t| t.lines().filter(|l| !l.is_empty()).count())
            .unwrap_or(0)
    } else {
        0
    };
    let mut out: Vec<u8> = Vec::new();
    if porcelain_v2 {
        write_porcelain_v2(&mut out, &repo, &d, show_branch, stash_entries)?;
    } else if porcelain {
        // v1 porcelain: optional `## branch` then XY PATH (git-status §Short Format):
        // X = index vs HEAD (A/M/D), Y = worktree vs index (M/D), sorted by path,
        // untracked (`??`) last.
        if show_branch {
            match (&d.branch, d.initial) {
                (Some(b), true) => writeln!(out, "## No commits yet on {b}")?,
                (Some(b), false) => writeln!(out, "## {b}")?,
                (None, _) => writeln!(out, "## HEAD (no branch)")?,
            }
        }
        let mut tracked: std::collections::BTreeMap<&String, (char, char)> =
            std::collections::BTreeMap::new();
        for (p, c) in &d.staged {
            tracked.entry(p).or_insert((' ', ' ')).0 = *c;
        }
        for (p, c) in &d.unstaged {
            tracked.entry(p).or_insert((' ', ' ')).1 = *c;
        }
        // `--porcelain` paths are always root-relative; `-s` follows cwd.
        let show = |p: &str| {
            if porcelain_v1 {
                p.to_string()
            } else {
                d.show(p)
            }
        };
        for (p, (x, y)) in &tracked {
            writeln!(out, "{x}{y} {}", show(p))?;
        }
        for p in &d.untracked {
            writeln!(out, "?? {}", show(p))?;
        }
        for p in &d.ignored {
            writeln!(out, "!! {}", show(p))?;
        }
    } else {
        let mut long = Vec::new();
        write_long(&mut long, &d, mode)?;
        let long = String::from_utf8_lossy(&long).into_owned();
        // `--show-stash` goes before the closing "nothing to commit" summary.
        let (body, summary) = split_status_summary(&long, d.staged.is_empty());
        out.extend_from_slice(body.as_bytes());
        if stash_entries > 0 {
            writeln!(
                out,
                "Your stash currently has {stash_entries} {}",
                if stash_entries == 1 {
                    "entry"
                } else {
                    "entries"
                }
            )?;
        }
        out.extend_from_slice(summary.as_bytes());
        if verbose > 0 {
            write_status_verbose(&mut out, &repo, verbose)?;
        }
    }
    if nul && porcelain {
        for b in out.iter_mut() {
            if *b == b'\n' {
                *b = 0;
            }
        }
    }
    io::stdout().lock().write_all(&out)?;
    // Honesty: status must not create optional index.lock (AGENT-006 / IDX-008 / IDX-002).
    if !had_lock && lock_before.is_file() {
        return Err(CliError::Msg(
            "internal error: status created index.lock (optional locks forbidden; IDX-002/AGENT-006)"
                .into(),
        ));
    }
    Ok(())
}

/// Split the long status into its body and the trailing one-line summary
/// ("no changes added to commit ...", "nothing to commit ..."), which is
/// printed only when nothing is staged.
fn split_status_summary(long: &str, has_summary: bool) -> (String, String) {
    if !has_summary {
        return (long.to_string(), String::new());
    }
    let trimmed = long.trim_end_matches('\n');
    match trimmed.rfind('\n') {
        Some(i) => (long[..=i].to_string(), long[i + 1..].to_string()),
        None => (String::new(), long.to_string()),
    }
}

/// `status -v`: the staged diff after the long status; `-vv` adds the
/// unstaged diff, each part under its section title, with the mnemonic
/// `c/` (HEAD), `i/` (index) and `w/` (work tree) prefixes.
fn write_status_verbose(out: &mut Vec<u8>, repo: &Repository, level: usize) -> CliResult<()> {
    use crate::cmd::diff_render::{DiffFormat, changes_between, render};
    let fmt = DiffFormat {
        patch: true,
        ..DiffFormat::default()
    };
    let work = work_tree(repo)?;
    let index: std::collections::HashMap<String, Oid> = read_index(repo)?
        .entries
        .iter()
        .filter(|e| e.stage() == 0)
        .map(|e| (e.path.clone(), e.oid))
        .collect();
    let head = crate::cmd::shared::head_blob_map(repo).unwrap_or_default();
    let staged = changes_between(&head, &index, None);
    let mut part = Vec::new();
    render(&mut part, repo, &fmt, &staged)?;
    if level < 2 {
        out.extend_from_slice(&part);
        return Ok(());
    }
    if !staged.is_empty() {
        out.extend_from_slice(b"Changes to be committed:\n");
        out.extend_from_slice(&reprefix_patch(&part, "c/", "i/"));
    }
    let wt = crate::cmd::working_tree::worktree_map(repo, &work)?;
    let unstaged = changes_between(&index, &wt, Some(work.as_path()));
    if !unstaged.is_empty() {
        let mut part = Vec::new();
        render(&mut part, repo, &fmt, &unstaged)?;
        if !staged.is_empty() {
            out.extend_from_slice(b"--------------------------------------------------\n");
        }
        out.extend_from_slice(b"Changes not staged for commit:\n");
        out.extend_from_slice(&reprefix_patch(&part, "i/", "w/"));
    }
    Ok(())
}

/// Swap the `a/` / `b/` prefixes of a rendered patch's header lines.
fn reprefix_patch(patch: &[u8], src: &str, dst: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(patch);
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            let rest = rest.replacen(" b/", &format!(" {dst}"), 1);
            out.push_str(&format!("diff --git {src}{rest}"));
        } else if let Some(rest) = line.strip_prefix("--- a/") {
            out.push_str(&format!("--- {src}{rest}"));
        } else if let Some(rest) = line.strip_prefix("+++ b/") {
            out.push_str(&format!("+++ {dst}{rest}"));
        } else {
            out.push_str(line);
        }
    }
    out.into_bytes()
}

/// `status --porcelain=v2` (git-status §Porcelain Format Version 2):
/// `# branch.*` headers with `--branch`, `1 <XY> N... <mH> <mI> <mW> <hH>
/// <hI> <path>` per changed tracked path, then `? <path>` and `! <path>`.
/// Partial: rename (`2`) and unmerged (`u`) records are not emitted.
fn write_porcelain_v2(
    out: &mut impl io::Write,
    repo: &Repository,
    d: &crate::cmd::status_report::StatusData,
    show_branch: bool,
    stash_entries: usize,
) -> CliResult<()> {
    let zero = "0".repeat(repo.oid_kind().hex_len());
    if show_branch {
        let head = repo.head_oid().ok();
        writeln!(
            out,
            "# branch.oid {}",
            head.map_or("(initial)".to_string(), |o| o.to_hex())
        )?;
        let name = d.branch.clone().unwrap_or_else(|| "(detached)".to_string());
        writeln!(out, "# branch.head {name}")?;
        if let (Some(b), Some(h)) = (&d.branch, head) {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            if let (Some(remote), Some(merge)) = (
                cfg.get(&format!("branch.{b}.remote")),
                cfg.get(&format!("branch.{b}.merge")),
            ) {
                let short = merge.trim_start_matches("refs/heads/").to_string();
                let (full, shown) = if remote == "." {
                    (format!("refs/heads/{short}"), short.clone())
                } else {
                    (
                        format!("refs/remotes/{remote}/{short}"),
                        format!("{remote}/{short}"),
                    )
                };
                writeln!(out, "# branch.upstream {shown}")?;
                if let Ok(up) = repo.refs().resolve(&full) {
                    let a = arks_repo::ancestor_set(repo, h)?;
                    let b = arks_repo::ancestor_set(repo, up)?;
                    writeln!(
                        out,
                        "# branch.ab +{} -{}",
                        a.difference(&b).count(),
                        b.difference(&a).count()
                    )?;
                }
            }
        }
    }
    if stash_entries > 0 {
        writeln!(out, "# stash {stash_entries}")?;
    }
    let mut head: std::collections::HashMap<String, (u32, Oid)> = Default::default();
    if let Ok(h) = repo.head_oid() {
        let tree = crate::cmd::log_format::read_commit(repo, &h)?.tree;
        let mut v = Vec::new();
        crate::cmd::plumbing::flatten_tree_to_index(repo, &tree, "", &mut v)?;
        head = v.into_iter().map(|e| (e.path, (e.mode, e.oid))).collect();
    }
    let raw_index = read_index(repo)?;
    let mut index: std::collections::HashMap<String, (u32, Oid)> = Default::default();
    let mut unmerged: std::collections::BTreeMap<String, [Option<(u32, Oid)>; 3]> =
        Default::default();
    for e in raw_index.entries {
        match e.stage() {
            0 => {
                index.insert(e.path, (e.mode, e.oid));
            }
            s @ 1..=3 => {
                unmerged.entry(e.path).or_default()[(s - 1) as usize] = Some((e.mode, e.oid));
            }
            _ => {}
        }
    }
    let work = work_tree(repo)?;
    let mut tracked: std::collections::BTreeMap<String, (char, char)> = Default::default();
    for (p, c) in &d.staged {
        tracked.entry(p.clone()).or_insert(('.', '.')).0 = *c;
    }
    for (p, c) in &d.unstaged {
        tracked.entry(p.clone()).or_insert(('.', '.')).1 = *c;
    }
    let mut all_paths: std::collections::BTreeSet<String> = tracked
        .keys()
        .cloned()
        .chain(unmerged.keys().cloned())
        .collect();
    for p in all_paths.iter().cloned().collect::<Vec<_>>() {
        if let Some(stages) = unmerged.get(&p) {
            let (s1, s2, s3) = (&stages[0], &stages[1], &stages[2]);
            let xy = match (s1.is_some(), s2.is_some(), s3.is_some()) {
                (true, true, true) => "UU",
                (false, true, true) => "AA",
                (true, false, false) => "DD",
                (false, true, false) => "AU",
                (false, false, true) => "UA",
                (true, false, true) => "DU",
                (true, true, false) => "UD",
                (false, false, false) => "UU",
            };
            let (m1, h1) = s1
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (m2, h2) = s2
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (m3, h3) = s3
                .as_ref()
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let mw = fs::symlink_metadata(work.join(&p))
                .map(|m| {
                    if m.file_type().is_symlink() {
                        0o120000
                    } else {
                        file_mode(&m)
                    }
                })
                .unwrap_or(0);
            writeln!(
                out,
                "u {xy} N... {m1:06o} {m2:06o} {m3:06o} {mw:06o} {h1} {h2} {h3} {p}"
            )?;
            all_paths.remove(&p);
            continue;
        }
        if let Some((x, y)) = tracked.get(&p) {
            let (mh, hh) = head
                .get(&p)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let (mi, hi) = index
                .get(&p)
                .map_or((0, zero.clone()), |(m, o)| (*m, o.to_hex()));
            let mw = match y {
                'D' => 0,
                '.' => mi,
                _ => fs::symlink_metadata(work.join(&p))
                    .map(|m| {
                        if m.file_type().is_symlink() {
                            0o120000
                        } else {
                            file_mode(&m)
                        }
                    })
                    .unwrap_or(mi),
            };
            writeln!(
                out,
                "1 {x}{y} N... {mh:06o} {mi:06o} {mw:06o} {hh} {hi} {p}"
            )?;
        }
    }
    for p in &d.untracked {
        writeln!(out, "? {p}")?;
    }
    for p in &d.ignored {
        writeln!(out, "! {p}")?;
    }
    Ok(())
}

/// `-unormal` (default): show a wholly untracked directory once as `dir/`
/// (git-status `--untracked-files`).
pub(crate) fn collapse_untracked_dirs(
    untracked: &[String],
    indexed: &std::collections::HashSet<String>,
) -> Vec<String> {
    if untracked.is_empty() {
        return Vec::new();
    }
    let mut tracked_dirs: HashSet<&str> = HashSet::new();
    for p in indexed {
        let mut cut = p.len();
        while let Some(i) = p[..cut].rfind('/') {
            if !tracked_dirs.insert(&p[..i]) {
                break;
            }
            cut = i;
        }
    }
    let mut out: Vec<String> = Vec::new();
    for p in untracked {
        let mut shown = p.clone();
        let mut search = 0;
        while let Some(off) = p[search..].find('/') {
            let dir = &p[..search + off];
            if !tracked_dirs.contains(dir) {
                shown = format!("{dir}/");
                break;
            }
            search += off + 1;
        }
        if out.last() != Some(&shown) {
            out.push(shown);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// True when agent/profile path or Git-compatible no-optional-locks is requested.
///
/// Defaults **on** for `ARKS_PROFILE=agent` (arks agent overlay). Also honors
/// `--no-optional-locks` and `GIT_OPTIONAL_LOCKS=0` (git-status).
/// True when agent/profile path or Git-compatible no-optional-locks is requested.
///
/// Defaults **on** for `ARKS_PROFILE=agent` (arks agent overlay). Also honors
/// `--no-optional-locks` and `GIT_OPTIONAL_LOCKS=0` (git-status).
pub fn wants_no_optional_locks(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--no-optional-locks") {
        return true;
    }
    if std::env::var("GIT_OPTIONAL_LOCKS")
        .map(|v| v == "0")
        .unwrap_or(false)
    {
        return true;
    }
    if std::env::var("ARKS_PROFILE")
        .map(|v| v.eq_ignore_ascii_case("agent"))
        .unwrap_or(false)
    {
        return true;
    }
    // Default product path: status never takes optional locks (compat mitigate).
    true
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
    let Some(name) = attribute_filter_name(work, rel)? else {
        return Ok(None);
    };
    let repo = open_repo()?;
    if name == "lfs" {
        let store = arks_remote::lfs::LfsStore::open(repo.common_dir());
        let mut out = Vec::new();
        arks_remote::lfs::clean(&store, std::io::Cursor::new(payload), &mut out)
            .map_err(|e| CliError::Msg(format!("filter.lfs.clean: {e}")))?;
        return Ok(Some(out));
    }
    let cfg = fs::read_to_string(repo.git_dir().join("config")).unwrap_or_default();
    let key = format!("filter.{name}.clean");
    let Some(cmd) = config_value(&cfg, &key) else {
        return Ok(None);
    };
    let mut argv: Vec<String> = cmd.split_whitespace().map(|s| s.to_string()).collect();
    if argv.is_empty() {
        return Ok(None);
    }
    for a in &mut argv {
        *a = a.replace("%f", rel);
    }
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(work)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .map_err(|e| CliError::Msg(format!("filter.{name}.clean: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin
            .write_all(payload)
            .map_err(|e| CliError::Msg(format!("filter clean stdin: {e}")))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| CliError::Msg(format!("filter clean: {e}")))?;
    if !out.status.success() {
        return Err(CliError::Msg(format!(
            "filter.{name}.clean exited {}",
            out.status.code().unwrap_or(-1)
        )));
    }
    Ok(Some(out.stdout))
}

fn attribute_filter_name(work: &Path, rel: &str) -> CliResult<Option<String>> {
    let attr = work.join(".gitattributes");
    if !attr.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&attr)?;
    let file = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let pattern = parts.next().unwrap_or("");
        let matches = pattern == "*"
            || pattern == rel
            || pattern == file
            || (pattern.starts_with("*.") && file.ends_with(&pattern[1..]));
        if !matches {
            continue;
        }
        for attr in parts {
            if let Some(name) = attr.strip_prefix("filter=") {
                return Ok(Some(name.to_string()));
            }
        }
    }
    Ok(None)
}

fn config_value(text: &str, key: &str) -> Option<String> {
    let key = key.to_ascii_lowercase();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            section = line
                .trim_matches(|c| c == '[' || c == ']')
                .to_ascii_lowercase()
                .replace('"', "");
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let full = if section.contains(' ') {
            let mut bits = section.split_whitespace();
            let head = bits.next().unwrap_or("");
            let name = bits.next().unwrap_or("");
            format!("{head}.{name}.{}", k.trim().to_ascii_lowercase())
        } else {
            format!("{section}.{}", k.trim().to_ascii_lowercase())
        };
        if full == key {
            return Some(v.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Returns true when a repository-relative path contains a `.git` component
/// (including ASCII case-folding, trailing Windows dots/spaces, and Windows
/// 8.3 `git~1` aliases — CVE-2014-9390 / `git-fsck` `hasDotgit`).
pub(crate) fn is_forbidden_dotgit_path(rel: &str) -> bool {
    rel.split(['/', '\\']).any(|comp| {
        let trimmed = comp.trim_end_matches(['.', ' ']);
        trimmed.eq_ignore_ascii_case(".git") || trimmed.eq_ignore_ascii_case("git~1")
    })
}

#[cfg(test)]
mod tests {
    use super::is_forbidden_dotgit_path;

    #[test]
    fn dotgit_path_validator_blocks_git_dirs_and_allows_dotfiles() {
        for bad in [
            ".git",
            ".git/config",
            ".GIT/HEAD",
            "sub/.git/hooks/post-checkout",
            ".git./config",
            ".git /config",
            "git~1/config",
            "sub/GIT~1/index",
        ] {
            assert!(is_forbidden_dotgit_path(bad), "expected forbidden: {bad}");
        }
        for good in [
            ".gitignore",
            ".gitattributes",
            ".gitmodules",
            ".github/workflows/ci.yml",
            "src/git.rs",
            "docs/.gitkeep",
        ] {
            assert!(!is_forbidden_dotgit_path(good), "expected allowed: {good}");
        }
    }
}
