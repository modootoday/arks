//! `git config` (classic option interface of git 2.39).
//!
//! Locations (`--global`/`--system`/`--local`/`--worktree`/`--file`/`--blob`),
//! every action (`--get[-all|-regexp|-urlmatch]`, `--add`, `--replace-all`,
//! `--unset[-all]`, `--rename-section`, `--remove-section`, `--list`, `--edit`,
//! `--get-color[bool]`), types (`--type`, `--bool`, `--int`, `--bool-or-int`,
//! `--bool-or-str`, `--path`, `--expiry-date`, `color`) and output options
//! (`-z`, `--name-only`, `--show-origin`, `--show-scope`, `--includes`,
//! `--default`, `--fixed-value`). Exit codes follow git-config §DESCRIPTION
//! (1 invalid key / missing, 2 no section, 5 unset missing / multiple values).
//! Cite: <https://git-scm.com/docs/git-config>.

mod branch;
mod bytes;
mod edit;
mod loc;
mod query;
mod text;
mod types;
mod writer;

pub(crate) use branch::{move_branch_settings, remove_branch_settings};
pub(crate) use edit::{
    Change, read_as_text, read_to_edit, shared_config, then, then_for_a_section,
};
pub(crate) use text::ManyValues;
pub(crate) use types::{Key, bool_value, value_matcher};

#[cfg(test)]
mod tests;

pub(crate) use types::{expiry_date, parse_color, parse_int};

use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
use crate::error::{CliError, CliResult};
use loc::{Loc, find, load, resolve_loc};
use query::{colorbool, edit, get, get_urlmatch, list};
use std::path::Path;
use types::canonical_lookup;
use writer::write_action;

const SPEC: &[OptDef] = &[
    o("global", ' ', No, true),
    o("system", ' ', No, true),
    o("local", ' ', No, true),
    o("worktree", ' ', No, true),
    o("file", 'f', Req, true),
    o("blob", ' ', Req, true),
    o("get", ' ', No, true),
    o("get-all", ' ', No, true),
    o("get-regexp", ' ', No, true),
    o("get-urlmatch", ' ', No, true),
    o("replace-all", ' ', No, true),
    o("add", ' ', No, true),
    o("unset", ' ', No, true),
    o("unset-all", ' ', No, true),
    o("rename-section", ' ', No, true),
    o("remove-section", ' ', No, true),
    o("list", 'l', No, true),
    o("fixed-value", ' ', No, true),
    o("edit", 'e', No, true),
    o("get-color", ' ', No, true),
    o("get-colorbool", ' ', No, true),
    o("type", 't', Req, true),
    o("bool", ' ', No, false),
    o("int", ' ', No, false),
    o("bool-or-int", ' ', No, false),
    o("bool-or-str", ' ', No, false),
    o("path", ' ', No, false),
    o("expiry-date", ' ', No, false),
    o("null", 'z', No, true),
    o("name-only", ' ', No, true),
    o("includes", ' ', No, true),
    o("show-origin", ' ', No, true),
    o("show-scope", ' ', No, true),
    o("default", ' ', Req, true),
];

const ACTIONS: &[&str] = &[
    "get",
    "get-all",
    "get-regexp",
    "get-urlmatch",
    "replace-all",
    "add",
    "unset",
    "unset-all",
    "rename-section",
    "remove-section",
    "list",
    "edit",
    "get-color",
    "get-colorbool",
];

pub(super) fn usage(msg: &str) -> CliError {
    let mut m = String::new();
    if !msg.is_empty() {
        m.push_str("error: ");
        m.push_str(msg);
        m.push('\n');
    }
    m.push_str("usage: git config [<options>]");
    CliError::Exit(129, m)
}

pub(super) fn err(code: u8, msg: impl Into<String>) -> CliError {
    CliError::Exit(code, format!("error: {}", msg.into()))
}

/// Writes what `branch` follows. Measured: when the file is locked, git says so, then this, and
/// ends with 1 (`branch`, `checkout`, `switch`) or goes on (`push`, `fetch`, `pull`). The advice
/// comes with `advice.setUpstreamFailure=false` too, and names the whole ref after the remote.
pub(crate) fn set_upstream(branch: &str, remote: &str, merge: &str) -> CliResult<()> {
    let upstream = match remote {
        "." => merge.to_string(),
        _ => format!("{remote}/{merge}"),
    };
    let next = format!(
        "error: unable to write upstream branch configuration\n\
         hint:\n\
         hint: After fixing the error cause you may try to fix up\n\
         hint: the remote tracking information by invoking:\n\
         hint:   git branch --set-upstream-to={upstream}"
    );
    for (name, value) in [("remote", remote), ("merge", merge)] {
        cmd_config(&[format!("branch.{branch}.{name}"), value.to_string()])
            .map_err(|why| then(why, 1, &next))?;
    }
    Ok(())
}

/// The words of `args` that are options: they end at the first word that is none, so a value may
/// begin with `-`.
pub(crate) fn options(args: &[String]) -> &[String] {
    let mut end = 0;
    while let Some(word) = args
        .get(end)
        .filter(|w| w.len() > 1 && w.starts_with('-') && *w != "--")
    {
        let mut with_value = SPEC.iter().filter(|def| matches!(def.takes, Req));
        let value_is_next = match word.strip_prefix("--") {
            Some(long) => with_value.any(|def| def.long == long),
            // The rest of the word behind the first such letter is the value.
            None => {
                let letters: Vec<char> = with_value.filter_map(|def| def.short).collect();
                word.find(&letters[..]) == Some(word.len() - 1)
            }
        };
        end += 1 + usize::from(value_is_next);
    }
    &args[..end.min(args.len())]
}

pub fn cmd_config(args: &[String]) -> CliResult<()> {
    let mode = opt_parse::Mode {
        stop_at_non_option: true,
        ..Default::default()
    };
    let items = opt_parse::parse("config", args, SPEC, mode)?;
    let pos = items.operands();

    // Location (last-wins per flag; more than one is an error).
    let mut locs: Vec<&str> = Vec::new();
    for l in ["global", "system", "local", "worktree"] {
        if items.on(l) {
            locs.push(l);
        }
    }
    let file = items.value("file");
    let blob = items.value("blob");
    if file.is_some() {
        locs.push("file");
    }
    if blob.is_some() {
        locs.push("blob");
    }
    if locs.len() > 1 {
        return Err(usage("only one config file at a time"));
    }

    // Action.
    let acts: Vec<&str> = ACTIONS.iter().copied().filter(|a| items.on(a)).collect();
    if acts.len() > 1 {
        return Err(usage("only one action at a time"));
    }
    let mut action = acts.first().copied().unwrap_or("");

    // Type: the last of --type / --bool / ... wins; --no-type resets.
    let mut ty: Option<String> = None;
    for (name, value, neg) in items.opts() {
        match name {
            "type" if neg => ty = None,
            "type" => ty = value.map(str::to_string),
            "bool" | "int" | "bool-or-int" | "bool-or-str" | "path" | "expiry-date" => {
                ty = Some(name.to_string())
            }
            _ => {}
        }
    }
    if let Some(t) = &ty
        && !matches!(
            t.as_str(),
            "bool" | "int" | "bool-or-int" | "bool-or-str" | "path" | "expiry-date" | "color"
        )
    {
        return Err(CliError::fatal(format!(
            "unrecognized --type argument, {t}"
        )));
    }
    let null = items.on("null");
    let name_only = items.on("name-only");
    let show_origin = items.on("show-origin");
    let show_scope = items.on("show-scope");
    let fixed = items.on("fixed-value");
    let default = items.value("default");
    let includes = items.flag("includes");

    if action.is_empty() {
        action = match pos.len() {
            0 => return Err(usage("")),
            1 => "get",
            2 => "set",
            3 => "set-pattern",
            _ => return Err(usage("wrong number of arguments, should be from 1 to 3")),
        };
    } else {
        let (lo, hi) = match action {
            "get" | "get-all" | "get-regexp" | "unset" | "unset-all" | "get-color"
            | "get-colorbool" => (1, 2),
            "get-urlmatch" | "add" | "rename-section" => (2, 2),
            "replace-all" => (2, 3),
            "remove-section" => (1, 1),
            _ => (0, 0),
        };
        if pos.len() < lo || pos.len() > hi {
            let m = if lo == hi {
                format!("wrong number of arguments, should be {lo}")
            } else {
                format!("wrong number of arguments, should be from {lo} to {hi}")
            };
            return Err(usage(&m));
        }
    }
    if name_only && !matches!(action, "list" | "get-regexp") {
        return Err(usage(
            "--name-only is only applicable to --list or --get-regexp",
        ));
    }
    if (show_origin || show_scope) && !matches!(action, "get" | "get-all" | "get-regexp" | "list") {
        let which = if show_origin {
            "--show-origin"
        } else {
            "--show-scope"
        };
        return Err(usage(&format!(
            "{which} is only applicable to --get, --get-all, --get-regexp, and --list"
        )));
    }
    if default.is_some() && action != "get" {
        return Err(usage("--default is only applicable to --get"));
    }
    let has_pattern = match action {
        "get" | "get-all" | "get-regexp" | "unset" | "unset-all" => pos.len() == 2,
        "replace-all" | "set-pattern" => pos.len() == 3,
        _ => false,
    };
    if fixed && !has_pattern {
        return Err(usage("--fixed-value only applies with 'value-pattern'"));
    }

    // Measured: git looks at the repository first, whichever file the command is for.
    loc::git_dir()?;
    let loc = resolve_loc(locs.first().copied(), file, blob)?;
    let out = Out {
        null,
        name_only,
        show_origin,
        show_scope,
    };
    let ctx = Ctx {
        ty: ty.as_deref(),
        fixed,
    };
    match action {
        "get" | "get-all" | "get-regexp" => {
            let inc = includes.unwrap_or(matches!(loc, Loc::Merged));
            let entries = load(&loc, inc)?;
            get(&entries, action, &pos, &ctx, &out, default.as_deref())
        }
        "list" => {
            let inc = includes.unwrap_or(matches!(loc, Loc::Merged));
            let found = find(&loc, inc)?;
            list(&found.entries, &out)?;
            found.end
        }
        "get-urlmatch" => {
            let entries = load(&loc, includes.unwrap_or(true))?;
            get_urlmatch(&entries, &pos[0], &pos[1], &ctx)
        }
        "get-color" => {
            let entries = load(&loc, true)?;
            let v = entries
                .iter()
                .rev()
                .find(|e| e.key == canonical_lookup(&pos[0]))
                .and_then(|e| e.value.clone())
                .or_else(|| pos.get(1).cloned())
                .unwrap_or_default();
            let esc = parse_color(&v)
                .ok_or_else(|| CliError::fatal("unable to parse default color value"))?;
            print!("{esc}");
            Ok(())
        }
        "get-colorbool" => {
            let entries = load(&loc, true)?;
            colorbool(&entries, &pos)
        }
        "edit" => edit(&loc),
        _ => write_action(&loc, action, &pos, &ctx),
    }
}

/// Set `key` in the configuration file `path`, without a look at the repository of the current
/// directory: that one can be another.
pub(crate) fn set_in_file(path: &Path, key: &str, value: &str) -> CliResult<()> {
    let loc = Loc::File {
        path: path.to_path_buf(),
        scope: "command",
    };
    let ctx = Ctx {
        ty: None,
        fixed: false,
    };
    write_action(&loc, "set", &[key.into(), value.into()], &ctx)
}

pub(super) struct Out {
    pub(super) null: bool,
    pub(super) name_only: bool,
    pub(super) show_origin: bool,
    pub(super) show_scope: bool,
}

pub(super) struct Ctx<'a> {
    pub(super) ty: Option<&'a str>,
    pub(super) fixed: bool,
}
