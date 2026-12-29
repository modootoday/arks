//! The actions of `config` that change a file, under its lock.

use super::bytes::{to_bytes, to_text};
use super::edit::read_as_text;
use super::loc::{Loc, common_dir, from_the_top, git_dir, io_reason, shown};
use super::types::{parse_key, typed_in, value_matcher};
use super::{Ctx, text, usage};
use crate::cmd::mail::plain_io;
use crate::error::{CliError, CliResult};
use arks_config::ConfigLock;
use std::fs;
use std::path::PathBuf;

struct Target {
    path: PathBuf,
}

fn write_target(loc: &Loc) -> CliResult<Target> {
    let path = match loc {
        Loc::File { path, .. } => path.clone(),
        Loc::Blob(_) => return Err(CliError::fatal("writing config blobs is not supported")),
        Loc::Merged => {
            let gd = git_dir()?.ok_or_else(|| CliError::fatal("not in a git directory"))?;
            common_dir(&gd).join("config")
        }
    };
    // WT-006 (M20 Cx-4): a held config.worktree.lock refuses worktree config writes.
    if let Loc::File { scope: "local", .. } = loc
        && let Some(gd) = git_dir()?
    {
        let wt_lock = gd.join("config.worktree.lock");
        if wt_lock.is_file() {
            return Err(CliError::Exit(
                255,
                format!(
                    "error: could not lock config file {}: File exists (WT-006 — config.worktree.lock held; concurrent worktree config edits refuse)",
                    shown(&gd.join("config.worktree"))
                ),
            ));
        }
    }
    Ok(Target { path })
}

/// Take `<file>.lock` before the file is read, so two writers cannot both
/// start from the same text and drop each other's key (#1015).
fn lock_target(t: &Target) -> CliResult<ConfigLock> {
    if let Some(parent) = t.path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent)?;
    }
    // Never replace a device or directory (for example GIT_CONFIG_GLOBAL=/dev/null).
    if t.path.exists() && !t.path.is_file() {
        return Err(CliError::Exit(
            255,
            format!(
                "error: could not lock config file {}: not a regular file",
                shown(&t.path)
            ),
        ));
    }
    ConfigLock::behind_links(&t.path).map_err(|e| {
        let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
            "File exists"
        } else {
            io_reason(&e)
        };
        CliError::Exit(
            255,
            format!(
                "error: could not lock config file {}: {why}",
                shown(&t.path)
            ),
        )
    })
}

/// `--rename-section` and `--remove-section`, which git handles in a way of its own.
fn is_for_a_section(action: &str) -> bool {
    matches!(action, "rename-section" | "remove-section")
}

/// Refuses a file that is there and cannot be read, before the lock is taken.
fn refuse_unreadable(t: &Target, action: &str) -> CliResult<()> {
    let why = match fs::read(&t.path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => plain_io(&e),
        _ => return Ok(()),
    };
    let name = from_the_top(&t.path);
    let warning = format!("warning: unable to access '{name}': {why}");
    Err(match (is_for_a_section(action), t.path.is_dir()) {
        (true, _) => CliError::Exit(255, warning),
        (_, true) => CliError::Exit(3, format!("{warning}\nerror: invalid config file {name}")),
        _ => CliError::Exit(3, format!("error: opening {name}: {why}")),
    })
}

fn read_target(t: &Target, action: &str) -> CliResult<String> {
    let text = read_as_text(&t.path)?;
    // Measured: git changes a section header also beside a line that it cannot read.
    if !is_for_a_section(action)
        && let Err(e) = arks_config::parse_config_text(&text)
    {
        return Err(CliError::fatal(format!(
            "bad config line {} in file {}",
            e.line,
            from_the_top(&t.path)
        )));
    }
    Ok(text)
}

pub(super) fn write_action(loc: &Loc, action: &str, pos: &[String], ctx: &Ctx) -> CliResult<()> {
    let t = write_target(loc)?;
    refuse_unreadable(&t, action)?;
    let lock = lock_target(&t)?;
    let text = read_target(&t, action)?;
    let pos: Vec<String> = pos.iter().map(|word| to_text(word.as_bytes())).collect();
    let new_text = match action {
        "rename-section" | "remove-section" => section_edit(&text, action, &pos)?,
        _ => edit_key(&text, action, &pos, ctx)?,
    };
    Ok(lock.replace(&to_bytes(&new_text))?)
}

fn edit_key(text: &str, action: &str, pos: &[String], ctx: &Ctx) -> CliResult<String> {
    let k = parse_key(&pos[0])?;
    let pat_idx = match action {
        "unset" | "unset-all" => 1,
        "replace-all" | "set-pattern" => 2,
        _ => usize::MAX,
    };
    let vm = pos.get(pat_idx).map(|p| value_matcher(p, ctx.fixed));
    match action {
        "unset" | "unset-all" => match text::unset(text, &k, vm.as_ref()) {
            (_, 0) => Err(CliError::silent(5)),
            (_, many) if action == "unset" && many > 1 => Err(CliError::Exit(
                5,
                format!("warning: {} has multiple values", pos[0]),
            )),
            (text, _) => Ok(text),
        },
        "add" => Ok(text::add(text, &k, &typed_in(ctx.ty, &k.canon, &pos[1])?)),
        "replace-all" => {
            let v = typed_in(ctx.ty, &k.canon, &pos[1])?;
            Ok(text::replace_all(text, &k, &v, vm.as_ref()))
        }
        "set" | "set-pattern" => {
            let v = typed_in(ctx.ty, &k.canon, &pos[1])?;
            text::set(text, &k, &v, vm.as_ref()).map_err(|text::ManyValues| {
                CliError::Exit(
                    5,
                    format!(
                        "warning: {0} has multiple values\nerror: cannot overwrite multiple values with a single value\n       Use a regexp, --add or --replace-all to change {0}.",
                        pos[0]
                    ),
                )
            })
        }
        _ => Err(usage("")),
    }
}

fn section_edit(text: &str, action: &str, pos: &[String]) -> CliResult<String> {
    let old = &pos[0];
    let new = (action == "rename-section").then(|| pos[1].as_str());
    if let Some(new) = new {
        let (section, sub) = match new.split_once('.') {
            Some((section, sub)) => (section, Some(sub)),
            None => (new, None),
        };
        if section.is_empty()
            || !section
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || sub.is_some_and(|sub| sub.contains('\n'))
        {
            return Err(CliError::Exit(
                255,
                format!("error: invalid section name: {new}"),
            ));
        }
    }
    text::edit_section(text, old, new)
        .ok_or_else(|| CliError::fatal(format!("no such section: {old}")))
}
