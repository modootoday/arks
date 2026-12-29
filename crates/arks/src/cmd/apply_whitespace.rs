//! `apply`: what happens to lines with a whitespace error.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--whitespace`) and
//! <https://git-scm.com/docs/git-config> (`apply.whitespace`). When git refuses and how it
//! counts was measured with git 2.43.0 and 2.56.1.

use super::whitespace::{WhitespaceRules, is_blank, last_value};
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_object::{Applied, FilePatch, Hunk, HunkLine, Mending, apply_mending};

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
    ignores_blanks: bool,
    errors: usize,
    fixed: usize,
}

impl Whitespace {
    /// `ignores_blanks` is `--ignore-whitespace`, which has a comparison of its own.
    pub(crate) fn new(action: Action, ignores_blanks: bool) -> Self {
        Self {
            action,
            ignores_blanks,
            errors: 0,
            fixed: 0,
        }
    }

    /// Count the lines of `patch` that have an error, and give the rules for its file: when the
    /// patch has an old line with a carriage return at its end, that is no error from there on.
    pub(crate) fn check_lines(
        &mut self,
        patch: &FilePatch,
        rules: WhitespaceRules,
        is_reversed: bool,
    ) -> WhitespaceRules {
        let mut rules = rules;
        let lines = patch.hunks.iter().flat_map(|hunk| &hunk.lines);
        let mut added = Vec::new();
        for line in lines {
            let (text, counts) = match line {
                HunkLine::Add(text) => {
                    added.push(text);
                    (text, true)
                }
                HunkLine::Context(text) => (text, self.action == Action::Fix && !is_reversed),
                HunkLine::Del(text) => (text, false),
            };
            if !matches!(line, HunkLine::Add(_)) && text.ends_with(b"\r\n") {
                rules.cr_at_eol = true;
            }
            if counts && self.action != Action::Ignore {
                self.errors += usize::from(rules.judge(text).is_error);
            }
        }
        if self.action == Action::Fix {
            // Git does not count a line that loses only its carriage return.
            let is_mended = |line: &&&Vec<u8>| {
                let mended = rules.judge(line).fixed;
                mended != ***line && Some(mended) != without_return(line)
            };
            self.fixed += added.iter().filter(is_mended).count();
        }
        rules
    }

    /// Apply `patch` to `old`, and mend the lines if that is asked for.
    pub(crate) fn apply(&self, old: &[u8], patch: &FilePatch, rules: &WhitespaceRules) -> Applied {
        let mending = Mending {
            mend: &|line| rules.judge(line).fixed,
            has_mended_context: !self.ignores_blanks,
            has_blank_end: rules.blank_at_eof,
        };
        apply_mending(old, patch, (self.action == Action::Fix).then_some(&mending))
    }

    /// Count the blank lines that `patch` adds at the end of the file, once for all, and give
    /// the file without them if they are to be mended. `applied` is `old` with the patch.
    pub(crate) fn check_end(
        &mut self,
        old: &[u8],
        patch: &FilePatch,
        applied: Applied,
        rules: &WhitespaceRules,
    ) -> Vec<u8> {
        let new = applied.content;
        let Some((last, others)) = patch.hunks.split_last() else {
            return new;
        };
        if self.action == Action::Ignore || !rules.blank_at_eof || !applied.is_at_end {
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
        let mended = self.apply(old, &mended, rules);
        if mended.rejected.is_empty() {
            mended.content
        } else {
            new
        }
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

/// `line` without a carriage return at its end, if it has one.
fn without_return(line: &[u8]) -> Option<Vec<u8>> {
    let end: &[u8] = if line.ends_with(b"\n") { b"\n" } else { b"" };
    let body = line[..line.len() - end.len()].strip_suffix(b"\r")?;
    Some([body, end].concat())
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
