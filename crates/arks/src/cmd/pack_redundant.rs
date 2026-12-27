//! `arks pack-redundant` names the packs that may be deleted.
//!
//! Cite: <https://git-scm.com/docs/git-pack-redundant>.

use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use std::fs;

const USAGE: &str =
    "usage: git pack-redundant [--verbose] [--alt-odb] (--all | <pack-filename>...)";

/// What the user asked for.
#[derive(Default)]
struct Asked {
    all: bool,
    still_used: bool,
    names: Vec<String>,
}

fn read_arguments(args: &[String]) -> CliResult<Asked> {
    let mut asked = Asked::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--all" => asked.all = true,
            "--alt-odb" | "--verbose" => {}
            "--i-still-use-this" => asked.still_used = true,
            "--" => asked.names.extend(rest.by_ref().cloned()),
            option if option.starts_with('-') => {
                return Err(CliError::Exit(129, USAGE.into()));
            }
            name => asked.names.push(name.into()),
        }
    }
    Ok(asked)
}

/// The command as Git has it: without `--i-still-use-this` it refuses to run. Its output goes
/// to `xargs rm`, so it names no pack that is not proven redundant. That proof is not there
/// yet, so two packs or more are refused.
pub fn cmd_pack_redundant(args: &[String]) -> CliResult<()> {
    if args == ["-h"] {
        println!("{USAGE}");
        return Ok(());
    }
    let repo = open_repo()?;
    let asked = read_arguments(args)?;
    if !asked.still_used {
        return Err(CliError::fatal(
            "refusing to run without --i-still-use-this",
        ));
    }
    let mut packs = 0;
    if asked.all {
        for entry in fs::read_dir(repo.store().objects_dir().join("pack"))? {
            packs += usize::from(entry?.path().extension().is_some_and(|e| e == "pack"));
        }
    }
    match packs {
        1 => Ok(()),
        0 if asked.names.is_empty() || asked.all => Err(CliError::fatal("Zero packs found!")),
        _ => Err(CliError::fatal(
            "arks cannot tell yet which packs are redundant; 'arks repack -a -d' puts the objects into one pack",
        )),
    }
}
