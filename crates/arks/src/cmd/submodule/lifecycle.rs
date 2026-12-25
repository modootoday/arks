//! Submodule lifecycle subcommands (`init`, `update`, `deinit`) and clone/worktree linking.

use super::context::{
    Module, Opts, Super, canonical, cfg_remove_section, cfg_set, cfg_unset, edit_file,
    in_submodule, is_active, module_list, open_populated,
};
use crate::cmd::other_repository::run_in_submodule;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo_at, read_index, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

// ------------------------------------------------------------------ init --

pub(super) fn sm_init(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet"], &[])?;
    let sp = Super::open()?;
    init_modules(&sp, &o.args, o.on(&["-q", "--quiet"]))
}

/// Register `.gitmodules` URLs in the repository config (`active` + `url`).
fn init_modules(sp: &Super, specs: &[String], quiet: bool) -> CliResult<()> {
    let list = module_list(sp, specs)?;
    let cfg_path = sp.config_path();
    for e in list {
        let Some(m) = &e.module else { continue };
        let cfg = sp.config();
        if cfg.get(&format!("submodule.{}.url", m.name)).is_some() {
            continue;
        }
        let url = sp.resolve_url(&m.url);
        let sec = format!("submodule.{}", m.name);
        edit_file(&cfg_path, |t| {
            let t = if cfg.get(&format!("submodule.{}.active", m.name)).is_none()
                && cfg.get("submodule.active").is_none()
            {
                cfg_set(t, &sec, "active", "true")
            } else {
                t.to_string()
            };
            cfg_set(&t, &sec, "url", &url)
        })?;
        if let Some(u) = m.update.as_deref().filter(|u| !u.starts_with('!')) {
            edit_file(&cfg_path, |t| cfg_set(t, &sec, "update", u))?;
        }
        if !quiet {
            eprintln!(
                "Submodule '{}' ({url}) registered for path '{}'",
                m.name,
                sp.display(&e.path)
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- update --

pub(super) struct UpdateOpts {
    pub(super) quiet: bool,
    /// `--init`: nested submodules are initialised too under `--recursive`.
    pub(super) init: bool,
    pub(super) force: bool,
    pub(super) remote: bool,
    pub(super) no_fetch: bool,
    pub(super) mode: Option<String>,
    pub(super) recursive: bool,
    pub(super) depth: Option<String>,
    pub(super) filter: Option<String>,
    pub(super) single_branch: Option<bool>,
}

pub(super) fn sm_update(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(
        args,
        &[
            "-q",
            "--quiet",
            "--progress",
            "-i",
            "--init",
            "--require-init",
            "--remote",
            "-N",
            "--no-fetch",
            "-f",
            "--force",
            "-r",
            "--rebase",
            "--dissociate",
            "-m",
            "--merge",
            "--recursive",
            "--checkout",
            "--recommend-shallow",
            "--no-recommend-shallow",
            "--single-branch",
            "--no-single-branch",
        ],
        &[
            "--reference",
            "--reference=",
            "--depth",
            "--depth=",
            "-j",
            "--jobs",
            "--jobs=",
            "--filter",
            "--filter=",
        ],
    )?;
    let init = o.on(&["-i", "--init", "--require-init"]);
    if o.value(&["--filter"]).is_some() && !init {
        return Err(CliError::Exit(
            129,
            "usage: git submodule [--quiet] update [--init [--filter=<filter-spec>]] [--remote] [-N|--no-fetch] [-f|--force] [--checkout|--merge|--rebase] [--[no-]recommend-shallow] [--reference <repository>] [--recursive] [--[no-]single-branch] [--] [<path>...]".into(),
        ));
    }
    if let Some(j) = o.value(&["-j", "--jobs"]) {
        j.parse::<i64>().map_err(|_| {
            CliError::Exit(129, "error: option `jobs' expects a numerical value".into())
        })?;
    }
    let mode = if o.on(&["-r", "--rebase"]) {
        Some("rebase".to_string())
    } else if o.on(&["-m", "--merge"]) {
        Some("merge".to_string())
    } else if o.on(&["--checkout"]) {
        Some("checkout".to_string())
    } else {
        None
    };
    let uo = UpdateOpts {
        quiet: o.on(&["-q", "--quiet"]),
        init,
        force: o.on(&["-f", "--force"]),
        remote: o.on(&["--remote"]),
        no_fetch: o.on(&["-N", "--no-fetch"]),
        mode,
        recursive: o.on(&["--recursive"]),
        depth: o.value(&["--depth"]),
        filter: o.value(&["--filter"]),
        single_branch: if o.on(&["--single-branch"]) {
            Some(true)
        } else if o.on(&["--no-single-branch"]) {
            Some(false)
        } else {
            None
        },
    };
    let sp = Super::open()?;
    if init {
        init_modules(&sp, &o.args, uo.quiet)?;
    }
    update_in(&sp, &o.args, &uo, "")
}

fn update_in(sp: &Super, specs: &[String], o: &UpdateOpts, outer: &str) -> CliResult<()> {
    let cfg = sp.config();
    for e in module_list(sp, specs)? {
        let display = format!("{outer}{}", sp.display(&e.path));
        if e.stage != 0 {
            eprintln!("Skipping unmerged submodule {display}");
            continue;
        }
        let Some(m) = &e.module else { continue };
        if !is_active(&cfg, &m.name) {
            continue;
        }
        let mode = o
            .mode
            .clone()
            .or_else(|| cfg.get(&format!("submodule.{}.update", m.name)))
            .unwrap_or_else(|| "checkout".into());
        if mode == "none" {
            if !o.quiet {
                println!("Skipping submodule '{display}'");
            }
            continue;
        }
        let url = cfg
            .get(&format!("submodule.{}.url", m.name))
            .unwrap_or_else(|| sp.resolve_url(&m.url));
        let abs = sp.work.join(&e.path);
        let (sub, just_cloned) = open_or_clone(sp, m, &e.path, &url, o, &display)?;
        let head = sub.head_oid().ok();
        if o.remote && !o.no_fetch && !just_cloned {
            run_in_submodule(&abs, &["fetch", "-q"]).map_err(|_| {
                CliError::fatal(format!("Unable to fetch in submodule path '{display}'"))
            })?;
        }
        let target = if o.remote {
            remote_tip(sp, &sub, m)?
        } else {
            e.oid
        };
        let sub = open_repo_at(&abs)?;
        if sub.get_object(&target).is_err() && !o.no_fetch {
            run_in_submodule(&abs, &["fetch", "-q"])?;
        }
        let sub = open_repo_at(&abs)?;
        if sub.get_object(&target).is_err() {
            return Err(CliError::fatal(format!(
                "Fetched in submodule path '{display}', but it did not contain {}. Direct fetching of that commit failed.",
                target.to_hex()
            )));
        }
        // A fresh clone is always checked out, whatever the update mode.
        let mode = if just_cloned {
            "checkout".to_string()
        } else {
            mode
        };
        if head != Some(target) || o.force || just_cloned {
            match mode.as_str() {
                "merge" => {
                    let mut merge = vec!["merge"];
                    if o.quiet {
                        merge.push("-q");
                    }
                    let onto = target.to_hex();
                    merge.push(&onto);
                    run_in_submodule(&abs, &merge).map_err(|_| {
                        CliError::fatal(format!(
                            "Unable to merge '{}' in submodule path '{display}'",
                            target.to_hex()
                        ))
                    })?;
                    if !o.quiet {
                        println!(
                            "Submodule path '{display}': merged in '{}'",
                            target.to_hex()
                        );
                    }
                }
                "rebase" => {
                    match (head, sub.head_target()) {
                        // Upstream already in history: git-rebase reports
                        // the branch up to date and changes nothing.
                        (Some(h), Ok(RefTarget::Symbolic(r)))
                            if crate::cmd::shared::is_ancestor(&sub, &target, &h)? =>
                        {
                            if !o.quiet {
                                println!(
                                    "Current branch {} is up to date.",
                                    r.trim_start_matches("refs/heads/")
                                );
                            }
                            Ok(())
                        }
                        _ => run_in_submodule(&abs, &["rebase", &target.to_hex()]),
                    }
                    .map_err(|_| {
                        CliError::fatal(format!(
                            "Unable to rebase '{}' in submodule path '{display}'",
                            target.to_hex()
                        ))
                    })?;
                    if !o.quiet {
                        println!(
                            "Submodule path '{display}': rebased into '{}'",
                            target.to_hex()
                        );
                    }
                }
                _ => {
                    detach_checkout(&sub, &abs, head.as_ref(), &target, o.force || just_cloned)
                        .map_err(|err| {
                            eprintln!("{err}");
                            CliError::fatal(format!(
                                "Unable to checkout '{}' in submodule path '{display}'",
                                target.to_hex()
                            ))
                        })?;
                    if !o.quiet {
                        println!(
                            "Submodule path '{display}': checked out '{}'",
                            target.to_hex()
                        );
                    }
                }
            }
        }
        if o.recursive {
            let nested_outer = format!("{display}/");
            let stopped = format!("Failed to recurse into submodule path '{display}'");
            in_submodule(&abs, &stopped, |inner| {
                if o.init {
                    init_modules(&inner, &[], o.quiet)?;
                }
                update_in(&inner, &[], o, &nested_outer)
            })?;
        }
    }
    Ok(())
}

/// The repository of a submodule that is updated, and whether it was made just now. Files that
/// stand beside a `.git` without a commit belong to something else: nothing is checked out there.
fn open_or_clone(
    sp: &Super,
    m: &Module,
    path: &str,
    url: &str,
    o: &UpdateOpts,
    display: &str,
) -> CliResult<(Repository, bool)> {
    let no_revision = || {
        CliError::fatal(format!(
            "Unable to find current revision in submodule path '{display}'"
        ))
    };
    if let Some(sub) = open_populated(sp, path).map_err(|_| no_revision())? {
        return match sub.head_oid() {
            Ok(_) => Ok((sub, false)),
            Err(_) => Err(no_revision()),
        };
    }
    let taken = fs::symlink_metadata(sp.work.join(path).join(".git")).is_ok();
    if taken && sp.module_dir(&m.name).join("HEAD").is_file() {
        return Err(no_revision());
    }
    clone_submodule(sp, m, path, url, None, o, display)?;
    let sub = open_populated(sp, path)?
        .ok_or_else(|| CliError::fatal(format!("Unable to find submodule '{display}'")))?;
    Ok((sub, true))
}

/// `update --remote`: the submodule's remote-tracking branch named by
/// `submodule.<name>.branch` (config, then `.gitmodules`), default the remote HEAD.
fn remote_tip(sp: &Super, sub: &Repository, m: &Module) -> CliResult<Oid> {
    let cfg = sp.config();
    let branch = cfg
        .get(&format!("submodule.{}.branch", m.name))
        .or_else(|| m.branch.clone())
        .unwrap_or_else(|| "HEAD".into());
    let branch = if branch == "." {
        match sp.repo.head_target()? {
            RefTarget::Symbolic(r) => r.trim_start_matches("refs/heads/").to_string(),
            RefTarget::Direct(_) => "HEAD".into(),
        }
    } else {
        branch
    };
    let scfg = arks_config::ConfigSet::load(Some(sub.common_dir()));
    let remote = match sub.head_target() {
        Ok(RefTarget::Symbolic(r)) => r
            .strip_prefix("refs/heads/")
            .and_then(|b| scfg.get(&format!("branch.{b}.remote"))),
        _ => None,
    }
    .unwrap_or_else(|| "origin".into());
    let full = format!("refs/remotes/{remote}/{branch}");
    crate::cmd::shared::resolve_rev(sub, &full).map_err(|_| {
        CliError::fatal(format!(
            "Unable to find current {remote}/{branch} revision in submodule path '{}'",
            sp.display(&m.path)
        ))
    })
}

/// Detach the submodule's HEAD at `to`, carrying the work tree (forced: overwrite).
fn detach_checkout(
    sub: &Repository,
    abs: &Path,
    from: Option<&Oid>,
    to: &Oid,
    force: bool,
) -> CliResult<()> {
    if force || from.is_none() {
        arks_remote::checkout_commit(sub, abs, to).map_err(|e| CliError::Msg(e.to_string()))?;
    } else {
        crate::cmd::switch_tree::two_way_switch(sub, abs, from, to)?;
    }
    fs::write(sub.git_dir().join("HEAD"), format!("{}\n", to.to_hex()))?;
    Ok(())
}

/// Clone `url` into `.git/modules/<name>` with its work tree at `path`
/// (relative `gitdir:` file and `core.worktree`, as git writes them).
pub(super) fn clone_submodule(
    sp: &Super,
    m: &Module,
    path: &str,
    url: &str,
    branch: Option<&str>,
    o: &UpdateOpts,
    display: &str,
) -> CliResult<()> {
    let abs = sp.work.join(path);
    let gitdir = sp.module_dir(&m.name);
    let failed = || {
        CliError::fatal(format!(
            "clone of '{url}' into submodule path '{}' failed",
            abs.display()
        ))
    };
    if gitdir.join("HEAD").is_file() {
        // Re-activate an existing module directory.
        fs::create_dir_all(&abs)?;
        link_worktree(&abs, &gitdir)?;
        return Ok(());
    }
    if abs.is_dir() && fs::read_dir(&abs)?.next().is_some() {
        return Err(CliError::fatal(format!(
            "destination path '{}' already exists and is not an empty directory.",
            abs.display()
        )));
    }
    let _ = fs::remove_dir(&abs);
    if let Some(parent) = gitdir.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut args: Vec<String> = vec!["--no-checkout".into()];
    if o.quiet {
        args.push("-q".into());
    }
    if let Some(b) = branch {
        args.push("-b".into());
        args.push(b.into());
    }
    if let Some(d) = &o.depth {
        args.push(format!("--depth={d}"));
    }
    if let Some(f) = &o.filter {
        args.push(format!("--filter={f}"));
    }
    match o.single_branch {
        Some(true) => args.push("--single-branch".into()),
        Some(false) => args.push("--no-single-branch".into()),
        None => {}
    }
    args.push(format!("--separate-git-dir={}", gitdir.display()));
    args.push(url.to_string());
    args.push(abs.to_string_lossy().into_owned());
    crate::cmd::clone::clone_new(&args, true).map_err(|e| {
        let msg = e.to_string();
        if !msg.trim().is_empty() {
            eprintln!("{}", msg.trim_end());
        }
        failed()
    })?;
    let _ = display;
    link_worktree(&abs, &gitdir)
}

/// Point `abs/.git` at `gitdir` and `gitdir`'s `core.worktree` back, both
/// relative.
pub(crate) fn link_worktree(abs: &Path, gitdir: &Path) -> CliResult<()> {
    let abs_c = canonical(abs);
    let gd_c = canonical(gitdir);
    fs::write(
        abs.join(".git"),
        format!("gitdir: {}\n", relative_path(&abs_c, &gd_c)),
    )?;
    edit_file(&gitdir.join("config"), |t| {
        cfg_set(t, "core", "worktree", &relative_path(&gd_c, &abs_c))
    })
}

/// `to` written relative to directory `from` with `/` separators.
pub(super) fn relative_path(from: &Path, to: &Path) -> String {
    let a: Vec<_> = from.components().collect();
    let b: Vec<_> = to.components().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<String> = vec!["..".into(); a.len() - common];
    parts.extend(
        b[common..]
            .iter()
            .map(|c| c.as_os_str().to_string_lossy().into_owned()),
    );
    if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    }
}

// ----------------------------------------------------------------- deinit --

pub(super) fn sm_deinit(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet", "-f", "--force", "--all"], &[])?;
    let all = o.on(&["--all"]);
    if all && !o.args.is_empty() {
        return Err(CliError::fatal("paths are ignored with --all"));
    }
    if !all && o.args.is_empty() {
        return Err(CliError::fatal(
            "Use '--all' if you really want to deinitialize all submodules",
        ));
    }
    let quiet = o.on(&["-q", "--quiet"]);
    let force = o.on(&["-f", "--force"]);
    let sp = Super::open()?;
    let list = module_list(&sp, &o.args)?;
    crate::cmd::config::read_to_edit(&sp.config_path())?;
    for e in &list {
        let Some(m) = &e.module else { continue };
        let display = sp.display(&e.path);
        let abs = sp.work.join(&e.path);
        if abs.join(".git").is_dir() {
            return Err(CliError::fatal(format!(
                "Submodule work tree '{display}' contains a .git directory. This will be replaced with a .git file by using absorbgitdirs."
            )));
        }
        if !force
            && let Some(sub) = open_populated(&sp, &e.path)?
            && (sub.head_oid().ok() != Some(e.oid) || submodule_dirty(&sub)?)
        {
            eprintln!(
                "error: the following file has local modifications:\n    {display}\n(use --cached to keep the file, or -f to force removal)"
            );
            return Err(CliError::fatal(format!(
                "Submodule work tree '{display}' contains local modifications; use '-f' to discard them"
            )));
        }
        if abs.is_dir() {
            for entry in fs::read_dir(&abs)? {
                let p = entry?.path();
                if p.is_dir() && !p.is_symlink() {
                    fs::remove_dir_all(&p)?;
                } else {
                    fs::remove_file(&p)?;
                }
            }
            if !quiet {
                println!("Cleared directory '{display}'");
            }
            let mcfg = sp.module_dir(&m.name).join("config");
            match fs::read_to_string(&mcfg) {
                Ok(t) => {
                    if let Some(n) = cfg_unset(&t, "core", "worktree") {
                        fs::write(&mcfg, n)?;
                    }
                }
                Err(_) => {
                    eprintln!(
                        "error: could not lock config file .git/modules/{}/config: No such file or directory",
                        m.name
                    );
                    eprintln!(
                        "warning: Could not unset core.worktree setting in submodule '{display}'"
                    );
                }
            }
        }
        let cfg = sp.config();
        if let Some(url) = cfg.get(&format!("submodule.{}.url", m.name)) {
            let _ = url;
            edit_file(&sp.config_path(), |t| {
                cfg_remove_section(t, &format!("submodule.{}", m.name))
            })?;
            if !quiet {
                println!(
                    "Submodule '{}' ({}) unregistered for path '{display}'",
                    m.name, m.url
                );
            }
        }
    }
    Ok(())
}

/// Tracked or untracked changes in a submodule work tree.
fn submodule_dirty(sub: &Repository) -> CliResult<bool> {
    let Ok(work) = work_tree(sub) else {
        return Ok(false);
    };
    let index = read_index(sub)?;
    let tracked: HashSet<&str> = index.entries.iter().map(|e| e.path.as_str()).collect();
    for e in index.entries.iter().filter(|e| e.stage() == 0) {
        let p = work.join(&e.path);
        if e.mode == 0o160000 {
            continue;
        }
        let Ok(bytes) = fs::read(&p) else {
            return Ok(true);
        };
        let digest = arks_hash::hash_object(arks_hash::ObjectFormat::Sha1, "blob", &bytes)
            .map_err(|err| CliError::Msg(err.to_string()))?;
        let oid = Oid::from_bytes(sub.oid_kind(), digest.as_bytes())
            .map_err(|err| CliError::Msg(err.to_string()))?;
        if oid != e.oid {
            return Ok(true);
        }
    }
    let mut stack = vec![work.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let p = entry?.path();
            if p.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            let rel = p
                .strip_prefix(&work)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if p.is_dir() {
                if !tracked.iter().any(|t| t.starts_with(&format!("{rel}/"))) {
                    return Ok(true);
                }
                stack.push(p);
            } else if !tracked.contains(rel.as_str()) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
