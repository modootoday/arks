//! `apply`: what happens to added lines with a whitespace error.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--whitespace`) and
//! <https://git-scm.com/docs/git-config> (`apply.whitespace`). When git refuses and how it
//! counts was measured with git 2.43.0 and 2.56.1.

use super::whitespace::{WhitespaceRules, is_blank, last_value};
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_object::{FilePatch, Hunk, HunkLine, apply_hunks};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Action {
    #[default]
    Warn,
    Ignore,
    Fix,
    Refuse,
}

impl Action {
    pub(crate) fn from_config(config: &ConfigSet) -> CliResult<Self> {
        match last_value(config, "apply.whitespace")? {
            Some(word) => Self::from_word(&word).map_err(|e| CliError::Exit(128, e)),
            None => Ok(Self::default()),
        }
    }

    pub(crate) fn from_word(word: &str) -> Result<Self, String> {
        match word {
            "warn" => Ok(Self::Warn),
            "nowarn" => Ok(Self::Ignore),
            "fix" | "strip" => Ok(Self::Fix),
            "error" | "error-all" => Ok(Self::Refuse),
            _ => Err(format!("error: unrecognized whitespace option '{word}'")),
        }
    }
}

/// The whitespace errors of a run.
pub(crate) struct Whitespace {
    action: Action,
    errors: usize,
    fixed: usize,
}

impl Whitespace {
    pub(crate) fn new(action: Action) -> Self {
        Self {
            action,
            errors: 0,
            fixed: 0,
        }
    }

    /// Count the added lines of `patch` that have an error, and mend them if that is asked for.
    /// When the patch has an old line with a carriage return at its end, that is no error in the
    /// lines after it, and every added line of the file keeps its own.
    pub(crate) fn check_lines(&mut self, patch: &mut FilePatch, rules: &mut WhitespaceRules) {
        if self.action == Action::Ignore {
            return;
        }
        for line in patch.hunks.iter().flat_map(|hunk| &hunk.lines) {
            match line {
                HunkLine::Add(line) => self.errors += usize::from(rules.judge(line).is_error),
                HunkLine::Context(line) | HunkLine::Del(line) => {
                    rules.cr_at_eol |= line.ends_with(b"\r\n");
                }
            }
        }
        if self.action != Action::Fix {
            return;
        }
        for line in patch.hunks.iter_mut().flat_map(|hunk| &mut hunk.lines) {
            let HunkLine::Add(line) = line else { continue };
            let fixed = rules.judge(line).fixed;
            if fixed != *line {
                *line = fixed;
                self.fixed += 1;
            }
        }
    }

    /// Count the blank lines that `patch` adds at the end of the file, once for all, and give
    /// the file without them if they are to be mended. `new` is `old` with the patch.
    pub(crate) fn check_end(
        &mut self,
        old: &[u8],
        patch: &FilePatch,
        new: Vec<u8>,
        rules: &WhitespaceRules,
    ) -> Vec<u8> {
        let Some((last, others)) = patch.hunks.split_last() else {
            return new;
        };
        if self.action == Action::Ignore || !rules.blank_at_eof || !is_at_end(old, last, &new) {
            return new;
        }
        let Some(shorter) = without_blank_end(last) else {
            return new;
        };
        self.errors += 1;
        if self.action != Action::Fix {
            return new;
        }
        let mut hunks = others.to_vec();
        hunks.push(shorter);
        let mended = FilePatch {
            hunks,
            ..patch.clone()
        };
        apply_hunks(old, &mended).unwrap_or(new)
    }

    /// Git writes nothing then.
    pub(crate) fn refusal(&self, is_quiet: bool) -> Option<CliError> {
        if self.action != Action::Refuse || self.errors == 0 {
            return None;
        }
        let words = format!("error: {}", self.added());
        Some(CliError::Exit(
            128,
            if is_quiet { String::new() } else { words },
        ))
    }

    pub(crate) fn warn(&self, is_applied: bool) {
        if self.errors == 0 {
            return;
        }
        if is_applied && self.fixed > 0 {
            let s = if self.fixed == 1 { "" } else { "s" };
            let fixed = self.fixed;
            eprintln!("warning: {fixed} line{s} applied after fixing whitespace errors.");
        } else {
            eprintln!("warning: {}", self.added());
        }
    }

    fn added(&self) -> String {
        match self.errors {
            1 => "1 line adds whitespace errors.".into(),
            n => format!("{n} lines add whitespace errors."),
        }
    }
}

/// Whether `hunk`, the last one of a patch, reaches the end of the file.
fn is_at_end(old: &[u8], hunk: &Hunk, new: &[u8]) -> bool {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for line in &hunk.lines {
        match line {
            HunkLine::Context(line) => {
                before.extend_from_slice(line);
                after.extend_from_slice(line);
            }
            HunkLine::Del(line) => before.extend_from_slice(line),
            HunkLine::Add(line) => after.extend_from_slice(line),
        }
    }
    old.ends_with(&before) && new.ends_with(&after)
}

/// `hunk` without the blank lines it adds at its end; `None` if there are none.
fn without_blank_end(hunk: &Hunk) -> Option<Hunk> {
    let mut lines = hunk.lines.clone();
    for at in (0..lines.len()).rev() {
        let is_blank_line =
            |line: &[u8]| line.ends_with(b"\n") && line.iter().all(|&b| is_blank(b));
        match &lines[at] {
            HunkLine::Del(_) => {}
            HunkLine::Context(line) if is_blank_line(line) => {}
            HunkLine::Add(line) if is_blank_line(line) => {
                lines.remove(at);
            }
            _ => break,
        }
    }
    (lines.len() < hunk.lines.len()).then(|| Hunk {
        lines,
        ..hunk.clone()
    })
}
