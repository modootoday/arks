//! The marks of a `fast-import` stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, section "mark". Which numbers count is in
//! [[sot:root/cli-surface]].

use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Marks(BTreeMap<u64, Oid>);

impl Marks {
    /// `mark :<number>` of an object. Nothing is kept under the mark 0.
    pub(super) fn declare(&mut self, mark: Option<u64>, oid: Oid) {
        if let Some(mark) = mark.filter(|&mark| mark != 0) {
            self.0.insert(mark, oid);
        }
    }

    /// The object of `:<number>`, which is all that comes after `command`.
    pub(super) fn object(&self, command: &str, text: &str) -> CliResult<Oid> {
        let line = || format!("{command} {text}");
        let (oid, rest) = self.first(text).ok_or_else(|| no_value(&line()))?;
        if rest.is_empty() {
            return oid;
        }
        Err(CliError::fatal(format!("garbage after mark: {}", line())))
    }

    /// The object of the `:<number>` that `text`, a part of `line`, begins with, and what comes
    /// after the space behind it.
    pub(super) fn object_and_rest<'a>(
        &self,
        text: &'a str,
        line: &str,
    ) -> CliResult<(Oid, &'a str)> {
        let (oid, rest) = self.first(text).ok_or_else(|| no_value(line))?;
        let rest = rest
            .strip_prefix(' ')
            .ok_or_else(|| CliError::fatal(format!("missing space after mark: {line}")))?;
        Ok((oid?, rest))
    }

    fn first<'a>(&self, text: &'a str) -> Option<(CliResult<Oid>, &'a str)> {
        let (mark, rest) = leading_number(text.strip_prefix(':')?)?;
        let oid = self.0.get(&mark).copied();
        let undeclared = || CliError::fatal(format!("mark :{mark} not declared"));
        Some((oid.ok_or_else(undeclared), rest))
    }
}

fn no_value(line: &str) -> CliError {
    CliError::fatal(format!("no value after ':' in mark: {line}"))
}

/// The number that `text` begins with, and what follows it. One that is too large counts as the
/// largest, and one below 0 is counted back from there.
pub(super) fn leading_number(text: &str) -> Option<(u64, &str)> {
    let digits = text.trim_ascii_start();
    let (digits, is_negative) = match digits.strip_prefix('-') {
        Some(digits) => (digits, true),
        None => (digits.strip_prefix('+').unwrap_or(digits), false),
    };
    let end = digits.bytes().position(|b| !b.is_ascii_digit());
    let (digits, rest) = digits.split_at(end.unwrap_or(digits.len()));
    if digits.is_empty() {
        return None;
    }
    let number = match digits.parse::<u64>() {
        Ok(number) if is_negative => number.wrapping_neg(),
        Ok(number) => number,
        Err(_) => u64::MAX,
    };
    Some((number, rest))
}
