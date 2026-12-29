//! The path arguments of a command line, read with [`super::pathspec`]: this module adds
//! the current directory, the four `--*-pathspecs` options and the attributes.

use super::attr::{AttrValue, Attributes};
use super::config::bool_value;
use super::pathspec::{Everything, Pathspec, Place, Settings, below};
use crate::error::{CliError, CliResult};
use crate::util::{cwd, open_repo, work_tree};
use arks_index::Index;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// The environment variables that the global options of this process stand for (git(1):
/// an option is "equivalent to setting" its variable to 1).
static OPTIONS: Mutex<BTreeMap<&'static str, &'static str>> = Mutex::new(BTreeMap::new());

const LITERAL: &str = "GIT_LITERAL_PATHSPECS";
const GLOB: &str = "GIT_GLOB_PATHSPECS";
const NOGLOB: &str = "GIT_NOGLOB_PATHSPECS";
const ICASE: &str = "GIT_ICASE_PATHSPECS";

/// Take a global option of git(1). False when `arg` is not one of these. git(1) does not
/// list `--no-literal-pathspecs`, but stock git 2.43.0 takes it (measured); the other
/// three have no such form.
pub(crate) fn take_global_option(arg: &str) -> bool {
    let (name, value) = match arg {
        "--literal-pathspecs" => (LITERAL, "1"),
        "--no-literal-pathspecs" => (LITERAL, "0"),
        "--glob-pathspecs" => (GLOB, "1"),
        "--noglob-pathspecs" => (NOGLOB, "1"),
        "--icase-pathspecs" => (ICASE, "1"),
        _ => return false,
    };
    options().insert(name, value);
    true
}

/// Give the options to a program that this process starts, a hook for example.
pub(crate) fn export_options(command: &mut Command) {
    command.envs(options().iter());
}

fn options() -> std::sync::MutexGuard<'static, BTreeMap<&'static str, &'static str>> {
    OPTIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn setting(name: &'static str) -> CliResult<bool> {
    let given = options().get(name).copied();
    let value = match given {
        Some(value) => value.to_string(),
        None => match std::env::var_os(name) {
            Some(value) => value.to_string_lossy().into_owned(),
            None => return Ok(false),
        },
    };
    bool_value(Some(&value)).ok_or_else(|| {
        CliError::fatal(format!(
            "bad boolean environment value '{value}' for '{name}'"
        ))
    })
}

/// Whether all arguments are names, so that nothing of them is a pattern or magic. The options of
/// git(1) that change what an argument means count too.
pub(crate) fn are_names(args: &[&String]) -> CliResult<bool> {
    if setting(GLOB)? || setting(NOGLOB)? || setting(ICASE)? {
        return Ok(false);
    }
    let is_special = |c| matches!(c, '*' | '?' | '[') || cfg!(unix) && c == '\\';
    let is_name = |arg: &&String| !arg.starts_with(':') && !arg.contains(is_special);
    Ok(setting(LITERAL)? || args.iter().all(is_name))
}

/// Read the path arguments of a command that runs in the work tree `work`.
pub(crate) fn read(work: &Path, args: &[String], everything: Everything) -> CliResult<Pathspec> {
    read_in(work, &cwd()?, args, everything)
}

/// [`read`] for the second time, now at the top of the work tree. `git stash push` records the
/// entry with the arguments as read in the directory where it was started; for the removal they
/// count from the top. Only an argument under `--literal-pathspecs` differs, since any other
/// keeps its directory. So in `d`, `a` records `d/a` and takes the edit of `a` away, which no
/// entry holds (measured with git 2.43.0 and 2.56.1).
pub(crate) fn read_again_at_top(
    work: &Path,
    args: &[String],
    everything: Everything,
) -> CliResult<Pathspec> {
    if setting(LITERAL)? {
        return read_in(work, work, args, everything);
    }
    read(work, args, everything)
}

/// [`read`] for a command that counts its arguments from the top, wherever it runs.
pub(crate) fn read_at_top(
    work: &Path,
    args: &[String],
    everything: Everything,
) -> CliResult<Pathspec> {
    read_in(work, work, args, everything)
}

fn read_in(
    work: &Path,
    cwd: &Path,
    args: &[String],
    everything: Everything,
) -> CliResult<Pathspec> {
    for arg in args {
        super::core::refuse_empty_pathspec(arg)?;
    }
    let settings = Settings {
        literal: setting(LITERAL)?,
        glob: setting(GLOB)?,
        noglob: setting(NOGLOB)?,
        icase: setting(ICASE)?,
    };
    in_place(work, cwd, args, everything, |place, args| {
        Pathspec::parse(args, place, &settings).map_err(|e| CliError::fatal(e.to_string()))
    })
}

/// The paths below the top of the work tree that `args` name, for a command that takes
/// paths and no patterns. They end before the first path outside of the work tree; the
/// error for that one is the second value.
pub(crate) fn plain_paths(
    work: &Path,
    typed: &[String],
) -> CliResult<(Vec<String>, Option<CliError>)> {
    in_place(work, &cwd()?, typed, Everything::WorkTree, |place, args| {
        let mut paths = Vec::new();
        for (arg, typed) in args.iter().zip(typed) {
            let Some((path, _)) = below(arg, place) else {
                let top = place.top;
                let refused = format!("'{typed}' is outside repository at '{top}'");
                return Ok((paths, Some(CliError::fatal(refused))));
            };
            paths.push(path);
        }
        Ok((paths, None))
    })
}

fn in_place<T>(
    work: &Path,
    cwd: &Path,
    args: &[String],
    everything: Everything,
    read: impl FnOnce(&Place<'_>, &[String]) -> CliResult<T>,
) -> CliResult<T> {
    let top = real(work);
    // Outside of the work tree (`--work-tree`), stock git reads the arguments at its top.
    let cwd = real(cwd);
    let cwd = cwd.strip_prefix(&top).map(slashed).unwrap_or_default();
    let place = Place {
        everything,
        cwd: &cwd,
        top: &shown(&top),
        below_top: &|path| below_top(&top, path),
    };
    // On Windows a `\` in an argument separates names, as in the other commands here.
    #[cfg(windows)]
    let args = &args
        .iter()
        .map(|a| a.replace('\\', "/"))
        .collect::<Vec<_>>()[..];
    read(&place, args)
}

/// The directory as Git for Windows writes it in a message and in a `.git` file, `C:/r`;
/// elsewhere as it is.
pub(crate) fn shown(directory: &Path) -> String {
    let text = directory.display().to_string();
    if cfg!(windows) {
        super::diffcore::strip_windows_verbatim_str(&text).replace('\\', "/")
    } else {
        text
    }
}

/// Whether a command without `--` takes `arg` as a path and not as a mistyped revision
/// (gitcli(7)): something with that name is there, or it has wildcards or long magic. Then
/// `:/x` is `x` at the top (outside of the work tree: `x` in the current directory), `:!x`
/// and `:^x` are `x`, and the `--*-pathspecs` options change nothing (measured with `reset`,
/// git 2.43.0 and 2.56.1).
pub(crate) fn may_be_path(arg: &str) -> CliResult<bool> {
    if arg.starts_with(":(") || arg.contains(['*', '?', '[']) {
        return Ok(true);
    }
    let path = match arg.strip_prefix(":/") {
        Some("") => return Ok(true),
        Some(name) => {
            let work = work_tree(&open_repo()?)?;
            let top = if is_outside(&work)? { cwd()? } else { work };
            top.join(name)
        }
        None => {
            let name = arg.strip_prefix(":!").or_else(|| arg.strip_prefix(":^"));
            match name.unwrap_or(arg) {
                "" => return Ok(false),
                name => cwd()?.join(name),
            }
        }
    };
    Ok(path.symlink_metadata().is_ok())
}

/// Whether the command was started outside of the work tree.
pub(crate) fn is_outside(work: &Path) -> CliResult<bool> {
    Ok(!real(&cwd()?).starts_with(real(work)))
}

/// The attributes of a path. gitattributes(5): "If the .gitattributes file is missing from
/// the work tree, the one in the index is used as a fall-back."
pub(crate) fn attributes<'a>(
    repo: &'a Repository,
    work: &'a Path,
    index: &'a Index,
) -> impl Fn(&str) -> BTreeMap<String, AttrValue> + 'a {
    let texts: RefCell<BTreeMap<String, Option<String>>> = RefCell::default();
    let read = move |name: &str| {
        let mut texts = texts.borrow_mut();
        let text = texts
            .entry(name.to_string())
            .or_insert_with(|| attribute_text(repo, work, index, name));
        text.clone()
    };
    move |path| Attributes::load_with(repo.git_dir(), path, &read).for_path(path)
}

/// Measured with git 2.43.0: a link in place of the file counts as missing, a directory as
/// an empty file, and during a conflict the version of `HEAD`'s side is the one in the index.
fn attribute_text(repo: &Repository, work: &Path, index: &Index, name: &str) -> Option<String> {
    let path = work.join(name);
    let bytes = match path.symlink_metadata() {
        Ok(meta) if !meta.file_type().is_symlink() => std::fs::read(path).ok()?,
        _ => {
            let at = |stage| {
                let mut entries = index.entries.iter();
                entries.find(|e| e.path == name && e.stage() == stage)
            };
            let entry = at(0).or_else(|| at(2))?;
            repo.store().get(&entry.oid).ok()?.payload.to_vec()
        }
    };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn slashed(path: &Path) -> String {
    let names = path.components().map(|c| c.as_os_str().to_string_lossy());
    names.collect::<Vec<_>>().join("/")
}

/// The part of an absolute path below `top`, which may be written through links. Only the
/// way to `top` is resolved: a link below it is an entry of its own.
fn below_top(top: &Path, path: &str) -> Option<String> {
    let mut plain = PathBuf::new();
    for part in Path::new(path).components() {
        match part {
            Component::ParentDir => {
                plain.pop();
            }
            Component::CurDir => {}
            _ => plain.push(part),
        }
    }
    let rest = plain.strip_prefix(top).ok().or_else(|| {
        let above: Vec<&Path> = plain.ancestors().collect();
        let root = above.into_iter().rev().find(|a| real(a) == top)?;
        plain.strip_prefix(root).ok()
    })?;
    // The end of the argument may ask for a directory.
    let end = match path.rsplit('/').next() {
        Some("" | "." | "..") => "/",
        _ => "",
    };
    Some(slashed(rest) + end)
}

/// The message for path arguments that match only files outside of the sparse checkout.
pub(crate) fn sparse_path_message(paths: &[&str]) -> String {
    format!(
        "The following paths and/or pathspecs matched paths that exist\n\
         outside of your sparse-checkout definition, so will not be\n\
         updated in the index:\n\
         {}\n\
         hint: If you intend to update such entries, try one of the following:\n\
         hint: * Use the --sparse option.\n\
         hint: * Disable or modify the sparsity rules.\n\
         hint: Disable this message with \"git config advice.updateSparsePath false\"",
        paths.join("\n")
    )
}
