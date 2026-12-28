//! The exit status of the commands that show diffs (`--exit-code`, `--check`).

use super::options::DiffOptions;
use crate::error::{CliError, CliResult};

/// What the exit status tells about the diffs that were written.
pub(super) const FOUND: u8 = 1;
pub(super) const BAD_WHITESPACE: u8 = 2;

thread_local! {
    static NOTED: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

pub(super) fn note(what: u8) {
    NOTED.with(|n| n.set(n.get() | what));
}

/// The exit status after the last diff: 1 for a difference with `--exit-code`, 2 for an error in
/// white space with `--check`, 3 for both.
pub fn exit_status(o: &DiffOptions) -> CliResult<()> {
    match noted(o) {
        0 => Ok(()),
        code => Err(CliError::silent(code)),
    }
}

/// As [`exit_status`], for `show` and `log`: an error in white space goes before a difference.
pub fn walk_status(o: &DiffOptions) -> CliResult<()> {
    match noted(o) {
        0 => Ok(()),
        FOUND => Err(CliError::silent(FOUND)),
        _ => Err(CliError::silent(BAD_WHITESPACE)),
    }
}

fn noted(o: &DiffOptions) -> u8 {
    let asked = u8::from(o.exit_code) * FOUND + u8::from(o.check) * BAD_WHITESPACE;
    NOTED.with(|n| n.take()) & asked
}
