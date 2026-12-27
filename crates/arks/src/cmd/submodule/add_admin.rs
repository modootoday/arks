//! Submodule administration and creation subcommands (`sync`, `set-branch`, `set-url`, `absorbgitdirs`, `add`).

use super::context::{
    Module, Opts, Super, canonical, cfg_set, cfg_unset, check_address, in_submodule,
    is_relative_url, module_list, normalize, open_populated,
};
use super::lifecycle::{UpdateOpts, clone_submodule, link_worktree};
use super::usage;
use super::written::{edit_gitmodules, edit_settings, not_in_gitmodules, register_added};
use crate::cmd::config::{shared_config, then};
use crate::cmd::written_file::{entry_of_gitmodules, entry_without_times};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, open_repo_at, read_index, write_index};
use arks_config::ConfigFile;
use arks_index::sort_entries;
use arks_object::{ObjectKind, RawObject};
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
        edit_settings(&shared_config(&sp.repo), |t| {
            cfg_set(t, &format!("submodule.{}", m.name), "url", &url)
        })
        .map_err(|why| {
            let next = format!("fatal: failed to register url for submodule path '{display}'");
            then(why, 128, &next)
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
            let config = ConfigFile::at(sub.common_dir().join("config"));
            edit_settings(&config, |t| {
                cfg_set(t, &format!("remote.{remote}"), "url", &url)
            })
            .map_err(|why| {
                let next = format!("fatal: failed to update remote for submodule '{display}'");
                then(why, 128, &next)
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
        Some(b) => edit_gitmodules(&gm, |t| cfg_set(t, &sec, "branch", &b)),
        None if cfg_unset(&text, &sec, "branch").is_none() => Err(CliError::silent(1)),
        None => edit_gitmodules(&gm, |t| {
            cfg_unset(t, &sec, "branch").unwrap_or_else(|| t.to_string())
        }),
    }
    .map_err(|why| not_in_gitmodules(why, &sec, "branch"))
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
    let sec = format!("submodule.{name}");
    edit_gitmodules(&sp.gitmodules_path(), |t| cfg_set(t, &sec, "url", url))
        .map_err(|why| not_in_gitmodules(why, &sec, "url"))?;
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
    check_address(&repo_arg, !sp.prefix.is_empty())?;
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
    // git asks for the lock before it clones, and takes it when the submodule is there.
    drop(crate::index_lock::hold(&sp.repo)?);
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
            let config = ConfigFile::at(sub.common_dir().join("config"));
            edit_settings(&config, |t| {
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
        edit_settings(&shared_config(&sp.repo), |t| cfg_set(t, &sec, "url", &real))?;
    }
    crate::cmd::other_format::refuse_submodule(&sp.repo, &sub, &path, existing)?;

    register_added(&sp, &module, &path, &real, &repo_arg)?;

    // Stage the gitlink and .gitmodules.
    let mut repo = open_repo()?;
    let _lock = crate::index_lock::hold(&repo)?;
    let mut index = read_index(&repo)?;
    index
        .entries
        .retain(|e| e.path != path && e.path != ".gitmodules");
    let gm_bytes = fs::read(sp.gitmodules_path())?;
    let format = repo.object_format();
    let gm_oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, gm_bytes))?;
    index
        .entries
        .push(entry_without_times(&path, head, 0o160000, 0));
    index
        .entries
        .push(entry_of_gitmodules(&repo, &sp.work, gm_oid)?);
    sort_entries(&mut index.entries);
    write_index(&repo, &index)?;
    Ok(())
}
