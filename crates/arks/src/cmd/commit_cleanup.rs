//! `commit.cleanup`: how `commit` and `merge` clean up a message without `--cleanup`, and what a
//! command that stops writes for it below the message.
//!
//! Primary: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-commitcleanup>,
//! <https://git-scm.com/docs/git-merge>, `--cleanup`. Measured with git 2.43.0 and 2.56.1.

use super::trailers::{Cleanup, SCISSORS, parse_cleanup};
use super::whitespace::last_value;
use crate::error::CliResult;
use arks_config::ConfigSet;
use std::fmt::Display;

const KEY: &str = "commit.cleanup";

/// The mode of the option, else that of the configuration. A key without a value is an error
/// with an option too.
pub(crate) fn mode(config: &ConfigSet, option: Option<&str>) -> CliResult<Cleanup> {
    let configured = last_value(config, KEY)?;
    let chosen = option.or(configured.as_deref());
    chosen.map_or(Ok(Cleanup::Default), parse_cleanup)
}

/// Whether a message is cut at a line with scissors, for the commands that commit without `mode`.
pub(crate) fn cuts(config: &ConfigSet, option: Option<&str>) -> bool {
    let configured = config.get(KEY);
    option.or(configured.as_deref()) == Some("scissors")
}

/// The line with the scissors, and what it is for.
pub(crate) fn cut_line() -> String {
    format!(
        "{SCISSORS}\n# Do not modify or remove the line above.\n\
         # Everything below it will be ignored.\n"
    )
}

/// `text` up to its line with the scissors, and the rest.
pub(crate) fn at_the_cut(text: &str) -> (&str, &str) {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == SCISSORS {
            break;
        }
        at += line.len();
    }
    text.split_at(at)
}

/// What `MERGE_MSG` says of the files with a conflict. These lines begin with `#`, which stays in
/// a message that is `cut`, so the line for the cut stands above them.
pub(crate) fn conflicts<P: Display>(paths: impl IntoIterator<Item = P>, cut: bool) -> String {
    let above = match cut {
        true => cut_line() + "#\n",
        false => String::new(),
    };
    let lines = paths.into_iter().map(|path| format!("#\t{path}\n"));
    format!("\n{above}# Conflicts:\n{}", lines.collect::<String>())
}
