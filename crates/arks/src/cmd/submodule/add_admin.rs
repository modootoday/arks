//! Submodule administration and creation subcommands (`sync`, `set-branch`, `set-url`, `absorbgitdirs`, `add`).

use super::context::{
    Module, Opts, Super, canonical, cfg_set, cfg_unset, edit_file, in_submodule, is_relative_url,
    module_list, normalize, open_populated,
};
use super::lifecycle::{UpdateOpts, clone_submodule, link_worktree};
use super::usage;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, open_repo_at, read_index, write_index};
use arks_index::{IndexEntry, sort_entries};
use arks_object::{ObjectKind, RawObject};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;

// ------------------------------------------------------------------- sync --

pub(super) fn sm_sync(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet", "--recursive"], &[])?;
    let sp = Super::open()?;
    sync_in(
        &sp,
        &o.args,
        o.on(&["-q", "--quiet"]),
        o.on(&["--recursive"]),
        "",
    )
}

/// Copy `.gitmodules` URLs (resolved) into the repository config of
/// initialised submodules and into each checkout's default remote.
fn sync_in(
    sp: &Super,
    specs: &[String],
    quiet: bool,
    recursive: bool,
    outer: &str,
) -> CliResult<()> {
    for e in module_list(sp, specs)? {
        let Some(m) = &e.module else { continue };
        if m.url.is_empty() {
            continue;
        }
        let display = format!("{outer}{}", sp.display(&e.path));
        let url = sp.resolve_url(&m.url);
        let cfg = sp.config();
        if cfg.get(&format!("submodule.{}.url", m.name)).is_none() {
            continue;
        }
        if !quiet {
            println!("Synchronizing submodule url for '{display}'");
        }
        edit_file(&sp.config_path(), |t| {
            cfg_set(t, &format!("submodule.{}", m.name), "url", &url)
        })?;
        if let Some(sub) = open_populated(sp, &e.path)? {
            let scfg = arks_config::ConfigSet::load(Some(sub.common_dir()));
            let remote = match sub.head_target() {
                Ok(RefTarget::Symbolic(r)) => r
                    .strip_prefix("refs/heads/")
                    .and_then(|b| scfg.get(&format!("branch.{b}.remote"))),
                _ => None,
            }
            .unwrap_or_else(|| "origin".into());
            edit_file(&sub.common_dir().join("config"), |t| {
                cfg_set(t, &format!("remote.{remote}"), "url", &url)
            })?;
            if recursive {
                let abs = sp.work.join(&e.path);
                let nested_outer = format!("{display}/");
                let stopped = format!("failed to recurse into submodule '{display}'");
                in_submodule(&abs, &stopped, |inner| {
                    sync_in(&inner, &[], quiet, true, &nested_outer)
                })?;
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------- set-branch / url --

/// The `.gitmodules` section name for `path`. Pin 2.39.5 `set-branch` and
/// `set-url` do not require a mapping: an unmapped path names the section
/// itself (observed: `[submodule "<path>"]` is written, exit 0).
fn section_name_for_path(sp: &Super, path: &str) -> (String, bool) {
    let full = normalize(&format!("{}{path}", sp.prefix));
    match sp.gitmodules().into_iter().find(|m| m.path == full) {
        Some(m) => (m.name, true),
        None => (full, false),
    }
}

pub(super) fn sm_set_branch(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(
        args,
        &["-q", "--quiet", "-d", "--default"],
        &["-b", "--branch"],
    )?;
    let helper_usage = || {
        CliError::Exit(
            129,
            "usage: git submodule set-branch [-q|--quiet] (-d|--default) <path>\n   or: git submodule set-branch [-q|--quiet] (-b|--branch) <branch> <path>".into(),
        )
    };
    let [path] = o.args.as_slice() else {
        return Err(helper_usage());
    };
    let default = o.on(&["-d", "--default"]);
    let branch = o.value(&["-b", "--branch"]);
    if default && branch.is_some() {
        return Err(CliError::fatal(
            "--branch and --default are mutually exclusive",
        ));
    }
    if !default && branch.is_none() {
        return Err(CliError::fatal("--branch or --default required"));
    }
    let sp = Super::open()?;
    let (name, _) = section_name_for_path(&sp, path);
    let gm = sp.gitmodules_path();
    let sec = format!("submodule.{name}");
    let text = fs::read_to_string(&gm).unwrap_or_default();
    match branch {
        Some(b) => edit_file(&gm, |t| cfg_set(t, &sec, "branch", &b)),
        None if cfg_unset(&text, &sec, "branch").is_none() => Err(CliError::silent(1)),
        None => edit_file(&gm, |t| {
            cfg_unset(t, &sec, "branch").unwrap_or_else(|| t.to_string())
        }),
    }
}

pub(super) fn sm_set_url(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet"], &[])?;
    let [path, url] = o.args.as_slice() else {
        return Err(CliError::Exit(
            129,
            "usage: git submodule set-url [--quiet] <path> <newurl>".into(),
        ));
    };
    let sp = Super::open()?;
    let (name, mapped) = section_name_for_path(&sp, path);
    edit_file(&sp.gitmodules_path(), |t| {
        cfg_set(t, &format!("submodule.{name}"), "url", url)
    })?;
    if !mapped {
        return Ok(());
    }
    sync_in(
        &sp,
        std::slice::from_ref(path),
        o.on(&["-q", "--quiet"]),
        false,
        "",
    )
}

// --------------------------------------------------------- absorbgitdirs --

pub(super) fn sm_absorbgitdirs(args: &[String]) -> CliResult<()> {
    let mut specs: Vec<String> = Vec::new();
    let mut opts_done = false;
    for a in args {
        if !opts_done && a == "--" {
            opts_done = true;
        } else if !opts_done && a.starts_with("--") {
            return Err(CliError::Exit(
                129,
                format!(
                    "error: unknown option `{}'\nusage: git submodule absorbgitdirs [<options>] [<path>...]",
                    &a[2..]
                ),
            ));
        } else if !opts_done && a.starts_with('-') && a.len() > 1 {
            return Err(CliError::Exit(
                129,
                format!(
                    "error: unknown switch `{}'\nusage: git submodule absorbgitdirs [<options>] [<path>...]",
                    &a[1..2]
                ),
            ));
        } else {
            specs.push(a.clone());
        }
    }
    let sp = Super::open()?;
    for e in module_list(&sp, &specs)? {
        let Some(m) = &e.module else { continue };
        let abs = sp.work.join(&e.path);
        let inner = abs.join(".git");
        if !inner.is_dir() {
            continue;
        }
        let dest = sp.module_dir(&m.name);
        if dest.exists() {
            return Err(CliError::fatal(format!(
                "could not migrate git directory from '{}' to '{}'",
                inner.display(),
                dest.display()
            )));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        eprintln!(
            "Migrating git directory of '{}' from '{}' to '{}'",
            sp.display(&e.path),
            canonical(&inner).display(),
            dest.display()
        );
        fs::rename(&inner, &dest)?;
        link_worktree(&abs, &dest)?;
    }
    Ok(())
}

// -------------------------------------------------------------------- add --

pub(super) fn sm_add(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(
        args,
        &[
            "-q",
            "--quiet",
            "-f",
            "--force",
            "--progress",
            "--dissociate",
        ],
        &[
            "-b",
            "--branch",
            "--reference",
            "--reference=",
            "--name",
            "--depth",
            "--depth=",
        ],
    )?;
    let quiet = o.on(&["-q", "--quiet"]);
    let (repo_arg, path_arg) = match o.args.as_slice() {
        [r] => (r.clone(), None),
        [r, p] => (r.clone(), Some(p.clone())),
        _ => return Err(usage()),
    };
    if let Some(d) = o.value(&["--depth"])
        && (!d.chars().all(|c| c.is_ascii_digit()) || d.is_empty())
    {
        return Err(CliError::fatal(format!("'{d}' is not a valid depth")));
    }
    let sp = Super::open()?;
    // Both files change at the end; find out first whether they can.
    crate::cmd::config::read_to_edit(&sp.config_path())?;
    crate::cmd::config::read_to_edit(&sp.gitmodules_path())?;
    let real = if is_relative_url(&repo_arg) {
        sp.resolve_url(&repo_arg)
    } else if arks_remote::is_local_remote(&repo_arg) && !repo_arg.contains("://") {
        let p = Path::new(&repo_arg);
        if p.is_absolute() {
            repo_arg.clone()
        } else {
            std::env::current_dir()?
                .join(p)
                .to_string_lossy()
                .into_owned()
        }
    } else {
        repo_arg.clone()
    };
    let path = match path_arg {
        Some(p) => normalize(&format!("{}{p}", sp.prefix)),
        None => {
            let base = repo_arg
                .trim_end_matches('/')
                .rsplit(['/', ':'])
                .next()
                .unwrap_or("")
                .trim_end_matches(".git")
                .to_string();
            normalize(&format!("{}{base}", sp.prefix))
        }
    };
    if path.is_empty() {
        return Err(usage());
    }
    let index = read_index(&sp.repo)?;
    if index.entries.iter().any(|e| e.path == path) {
        return Err(CliError::fatal(format!(
            "'{}' already exists in the index",
            sp.display(&path)
        )));
    }
    let name = o.value(&["--name"]).unwrap_or_else(|| path.clone());
    let abs = sp.work.join(&path);
    let module = Module {
        name: name.clone(),
        path: path.clone(),
        url: repo_arg.clone(),
        branch: o.value(&["-b", "--branch"]),
        update: None,
    };
    let existing = abs.join(".git").exists();
    if existing {
        if !quiet {
            println!(
                "Adding existing repo at '{}' to the index",
                sp.display(&path)
            );
        }
    } else {
        let src = Path::new(&real);
        if arks_remote::is_local_remote(&real)
            && !real.contains("://")
            && !src.join("HEAD").is_file()
            && !src.join(".git").exists()
        {
            eprintln!("fatal: repository '{real}' does not exist");
            return Err(CliError::fatal(format!(
                "clone of '{real}' into submodule path '{}' failed",
                abs.display()
            )));
        }
        let uo = UpdateOpts {
            quiet,
            init: false,
            force: false,
            remote: false,
            no_fetch: false,
            mode: None,
            recursive: false,
            depth: o.value(&["--depth"]),
            filter: None,
            single_branch: None,
        };
        clone_submodule(&sp, &module, &path, &real, None, &uo, &path)?;
        // `add` leaves the submodule on a branch with the work tree checked
        // out; `-b <branch>` makes a local branch tracking origin/<branch>.
        let mut sub = open_repo_at(&abs)?;
        if let Some(b) = &module.branch {
            let tip = crate::cmd::shared::resolve_rev(&sub, &format!("refs/remotes/origin/{b}"))
                .map_err(|_| {
                    CliError::fatal(format!(
                        "'origin/{b}' is not a commit and a branch '{b}' cannot be created from it"
                    ))
                })?;
            sub.refs_mut()
                .update(&format!("refs/heads/{b}"), &tip, None)?;
            fs::write(sub.git_dir().join("HEAD"), format!("ref: refs/heads/{b}\n"))?;
            let sec = format!("branch.{b}");
            edit_file(&sub.common_dir().join("config"), |t| {
                let t = cfg_set(t, &sec, "remote", "origin");
                cfg_set(&t, &sec, "merge", &format!("refs/heads/{b}"))
            })?;
        }
        let sub = open_repo_at(&abs)?;
        let head = sub.head_oid()?;
        arks_remote::checkout_commit(&sub, &abs, &head)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    let sub = open_repo_at(&abs)?;
    let head = sub.head_oid()?;
    let sec = format!("submodule.{name}");
    if sub.oid_kind() != sp.repo.oid_kind() && !existing {
        // git has written the URL by the time it refuses; the clone stays as well.
        edit_file(&sp.repo.common_dir().join("config"), |t| {
            cfg_set(t, &sec, "url", &real)
        })?;
    }
    crate::cmd::other_format::refuse_submodule(&sp.repo, &sub, &path, existing)?;

    // .gitmodules: path, url (as given), branch.
    edit_file(&sp.gitmodules_path(), |t| {
        let t = cfg_set(t, &sec, "path", &path);
        let t = cfg_set(&t, &sec, "url", &repo_arg);
        match &module.branch {
            Some(b) => cfg_set(&t, &sec, "branch", b),
            None => t,
        }
    })?;
    // Repository config: url (resolved) and active.
    edit_file(&sp.config_path(), |t| {
        let t = cfg_set(t, &sec, "url", &real);
        cfg_set(&t, &sec, "active", "true")
    })?;

    // Stage the gitlink and .gitmodules.
    let mut repo = open_repo()?;
    let mut index = read_index(&repo)?;
    index
        .entries
        .retain(|e| e.path != path && e.path != ".gitmodules");
    let gm_bytes = fs::read(sp.gitmodules_path())?;
    let format = repo.object_format();
    let gm_oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, gm_bytes.clone()))?;
    let gm_meta = fs::metadata(sp.gitmodules_path())?;
    index
        .entries
        .push(index_entry(&path, 0o160000, head, 0, None));
    index.entries.push(index_entry(
        ".gitmodules",
        0o100644,
        gm_oid,
        gm_bytes.len(),
        Some(&gm_meta),
    ));
    sort_entries(&mut index.entries);
    write_index(&repo, &index)?;
    Ok(())
}

fn index_entry(
    path: &str,
    mode: u32,
    oid: Oid,
    size: usize,
    meta: Option<&fs::Metadata>,
) -> IndexEntry {
    let (mtime_sec, mtime_nsec, ctime_sec, ctime_nsec, dev, ino, uid, gid) = stat_fields(meta);
    IndexEntry {
        ctime_sec,
        ctime_nsec,
        mtime_sec,
        mtime_nsec,
        dev,
        ino,
        mode,
        uid,
        gid,
        size: size.min(u32::MAX as usize) as u32,
        oid,
        flags: path.len().min(0x0fff) as u16,
        flags_extended: None,
        path: path.to_string(),
    }
}

#[cfg(unix)]
fn stat_fields(meta: Option<&fs::Metadata>) -> (u32, u32, u32, u32, u32, u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    match meta {
        Some(m) => (
            m.mtime() as u32,
            m.mtime_nsec() as u32,
            m.ctime() as u32,
            m.ctime_nsec() as u32,
            m.dev() as u32,
            m.ino() as u32,
            m.uid(),
            m.gid(),
        ),
        None => (0, 0, 0, 0, 0, 0, 0, 0),
    }
}

#[cfg(not(unix))]
fn stat_fields(_meta: Option<&fs::Metadata>) -> (u32, u32, u32, u32, u32, u32, u32, u32) {
    (0, 0, 0, 0, 0, 0, 0, 0)
}
