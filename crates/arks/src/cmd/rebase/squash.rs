//! The message of a run of `squash` and `fixup` lines, which meld into one
//! commit. The user edits it once, at the end of the run, or when a stop in it
//! is resolved.
//!
//! Cite: git-rebase(1), <https://git-scm.com/docs/git-rebase#_interactive_mode>.

use super::Kind;
use crate::cmd::trailers::{Cleanup, cleanup};
use crate::error::CliResult;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// The run up to the last commit made.
const RUN: &str = "squash-run";
/// The same with the step that stopped.
const STOPPED: &str = "squash-stopped";

/// Where Git keeps a run.
const OF_GIT: [&str; 3] = ["current-fixups", "message-fixup", "message-squash"];

/// The messages of a run, first the one of the commit they meld into.
#[derive(Default)]
pub(super) struct Run {
    /// Does the user edit the result?
    pub edit: bool,
    squashed: bool,
    messages: Vec<Message>,
}

struct Message {
    shown: Shown,
    body: String,
}

/// How much of a message is left when the comments are gone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    Whole,
    /// All but the subject, which only says where the commit belongs.
    WithoutSubject,
    Nothing,
}

impl Run {
    /// The run with one more step; `head` is the message of the commit it
    /// melds into.
    pub(super) fn with_step(dir: &Path, head: &str, kind: Kind, message: &str) -> Self {
        let mut run = Self::load(&dir.join(RUN)).unwrap_or_default();
        if run.messages.is_empty() {
            run.push(Shown::Whole, head);
        }
        match kind {
            Kind::FixupUseMsg | Kind::FixupReword => {
                // It takes the place of what a fixup keeps; a squash keeps all.
                if !run.squashed {
                    run.messages
                        .iter_mut()
                        .for_each(|m| m.shown = Shown::Nothing);
                }
                run.push(shown(message, run.squashed), message);
            }
            Kind::Squash => run.push(shown(message, true), message),
            _ => run.push(Shown::Nothing, message),
        }
        run.squashed |= kind == Kind::Squash;
        run.edit |= matches!(kind, Kind::Squash | Kind::FixupReword);
        run
    }

    /// The run up to the last commit made, which has the template as message.
    pub(super) fn unfinished(dir: &Path) -> Option<Self> {
        Self::load(&dir.join(RUN))
    }

    /// The run of a recorded stop.
    pub(super) fn stopped(dir: &Path) -> Option<Self> {
        Self::load(&dir.join(STOPPED))
    }

    fn push(&mut self, shown: Shown, body: &str) {
        let body = body.trim_end_matches('\n').to_string();
        self.messages.push(Message { shown, body });
    }

    /// The text git offers in the editor.
    pub(super) fn template(&self) -> String {
        let mut out = format!(
            "# This is a combination of {} commits.\n",
            self.messages.len()
        );
        for (i, m) in self.messages.iter().enumerate() {
            let which = if i == 0 {
                "1st commit message".to_string()
            } else {
                format!("commit message #{}", i + 1)
            };
            let gap = if i == 0 { "" } else { "\n" };
            let (subject, rest) = split_subject(&m.body);
            let _ = match m.shown {
                Shown::Nothing => {
                    let body = commented(&m.body);
                    write!(out, "{gap}# The {which} will be skipped:\n\n{body}")
                }
                Shown::WithoutSubject => {
                    let subject = commented(subject);
                    let end = if rest.is_empty() { "" } else { "\n" };
                    write!(out, "{gap}# This is the {which}:\n\n{subject}{rest}{end}")
                }
                Shown::Whole => writeln!(out, "{gap}# This is the {which}:\n\n{}", m.body),
            };
        }
        out
    }

    /// The message without the editor.
    pub(super) fn plain(&self) -> String {
        let mut kept = self.messages.iter().filter(|m| m.shown != Shown::Nothing);
        match (kept.next(), kept.next()) {
            (Some(only), None) if only.shown == Shown::WithoutSubject => {
                let (_, rest) = split_subject(&only.body);
                format!("{}\n", rest.trim_start_matches(['\r', '\n']))
            }
            (Some(only), None) => format!("{}\n", only.body),
            _ => cleanup(&self.template(), Cleanup::Strip, true),
        }
    }

    /// Keep it for the next line of the run.
    pub(super) fn save(&self, dir: &Path) -> CliResult<()> {
        self.store(&dir.join(RUN))
    }

    pub(super) fn save_stopped(&self, dir: &Path) -> CliResult<()> {
        self.store(&dir.join(STOPPED))
    }

    fn store(&self, path: &Path) -> CliResult<()> {
        let mut out = format!("{} {}\n", self.edit, self.squashed);
        for m in &self.messages {
            let shown = m.shown.name();
            let _ = write!(out, "{shown} {}\n{}\n", m.body.len(), m.body);
        }
        Ok(fs::write(path, out)?)
    }

    fn load(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let (flags, mut rest) = text.split_once('\n')?;
        let (edit, squashed) = flags.split_once(' ')?;
        let mut run = Self {
            edit: edit.parse().ok()?,
            squashed: squashed.parse().ok()?,
            messages: Vec::new(),
        };
        while let Some((line, tail)) = rest.split_once('\n') {
            let (shown, len) = line.split_once(' ')?;
            let body = tail.get(..len.parse().ok()?)?;
            run.push(Shown::named(shown)?, body);
            rest = tail.get(body.len() + 1..)?;
        }
        Some(run)
    }
}

impl Shown {
    /// The word in the file of a run.
    fn name(self) -> &'static str {
        match self {
            Self::Whole => "false",
            Self::WithoutSubject => "subject",
            Self::Nothing => "true",
        }
    }

    fn named(name: &str) -> Option<Self> {
        [Self::Whole, Self::WithoutSubject, Self::Nothing]
            .into_iter()
            .find(|shown| shown.name() == name)
    }
}

/// What a step adds to the message. In a run with a `squash` the subject of `squash!`,
/// `fixup!` and `amend!` commits becomes a comment, else only that of `amend!`.
fn shown(message: &str, is_squashed: bool) -> Shown {
    let marks: &[&str] = match is_squashed {
        true => &["squash!", "fixup!", "amend!"],
        false => &["amend!"],
    };
    match marks.iter().any(|mark| message.starts_with(mark)) {
        true => Shown::WithoutSubject,
        false => Shown::Whole,
    }
}

/// The lines before the first empty one, and the rest.
fn split_subject(message: &str) -> (&str, &str) {
    let end: usize = message
        .split_inclusive('\n')
        .take_while(|line| !line.trim().is_empty())
        .map(str::len)
        .sum();
    message.split_at(end)
}

fn commented(text: &str) -> String {
    let gap = |line: &str| if line.is_empty() { "" } else { " " };
    let lines = text.lines();
    lines.map(|l| format!("#{}{l}\n", gap(l))).collect()
}

/// Is there a `squash` in the run?
pub(super) fn squashed(dir: &Path) -> bool {
    Run::load(&dir.join(RUN)).is_some_and(|run| run.squashed)
}

/// The run is over.
pub(super) fn end_run(dir: &Path) {
    for f in [RUN, STOPPED].into_iter().chain(OF_GIT) {
        let _ = fs::remove_file(dir.join(f));
    }
}

/// Does the todo line go on with a run?
pub(super) fn melds(line: &str) -> bool {
    matches!(
        line.split_whitespace().next(),
        Some("squash" | "s" | "fixup" | "f")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_survives_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let first = Run::with_step(dir.path(), "one\n\nbody\n", Kind::Fixup, "two\n\n# x\n");
        assert!(!first.edit);
        assert_eq!(first.plain(), "one\n\nbody\n");
        first.save(dir.path()).unwrap();
        let run = Run::with_step(dir.path(), "ignored", Kind::Squash, "three\n");
        assert!(run.edit);
        assert_eq!(
            run.template(),
            "# This is a combination of 3 commits.\n# This is the 1st commit message:\n\none\n\nbody\n\n# The commit message #2 will be skipped:\n\n# two\n#\n# # x\n\n# This is the commit message #3:\n\nthree\n"
        );
        assert_eq!(run.plain(), "one\n\nbody\n\nthree\n");
    }

    #[test]
    fn a_message_that_replaces_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let run = Run::with_step(
            dir.path(),
            "one\n",
            Kind::FixupUseMsg,
            "amend! one\n\ntwo\n",
        );
        assert_eq!(run.plain(), "two\n");
        let text = run.template();
        assert!(text.contains("# The 1st commit message will be skipped:\n\n# one\n"));
        assert!(text.contains("commit message #2:\n\n# amend! one\n\ntwo\n"));
        run.save(dir.path()).unwrap();
        assert_eq!(Run::unfinished(dir.path()).unwrap().template(), text);
    }

    #[test]
    fn a_squash_drops_the_subject_that_names_the_commit() {
        let dir = tempfile::tempdir().unwrap();
        for (message, left) in [
            ("squash! one\n\nmore\n", "one\n\nmore\n"),
            ("fixup!one\nsecond line\n\nmore\n", "one\n\nmore\n"),
            ("squash! one\n", "one\n"),
            ("Squash! one\n", "one\n\nSquash! one\n"),
        ] {
            let run = Run::with_step(dir.path(), "one\n", Kind::Squash, message);
            assert_eq!(run.plain(), left, "{message}");
        }
    }
}
