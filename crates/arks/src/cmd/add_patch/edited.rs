//! Hunks that the user edits (`e`), and whether they fit the file.
//!
//! An edited hunk is taken when it applies together with all the other hunks of the file, also
//! those that the user refused.
//! Else the user is asked whether to edit it again, and nothing changes.
//! Primary: <https://git-scm.com/docs/git-add#_editing_patches>.

use super::{FileDiff, Hunk, Input, Line, PatchMode, Side, Use, file_header, parse_hunks};
use crate::cmd::bridge::proc;
use crate::cmd::unified_diff::{HunkStyle, write_hunks};
use crate::error::CliResult;
use crate::util::work_tree;
use arks_object::{FilePatch, HunkLine, apply_hunks};
use arks_repo::Repository;
use std::fs;
use std::io::{self, Write};

const FILE: &str = "addp-hunk-edit.diff";

enum Answer {
    /// Nothing is left of the hunk: it stays as it was.
    Same,
    Changed(Hunk),
    /// It cannot be taken, for this reason.
    Refused(String),
}

/// Let the user edit hunk `at` until it fits or they leave it. `None`: the hunk is as before.
pub(super) fn edit(
    repo: &Repository,
    mode: PatchMode,
    f: &FileDiff,
    at: usize,
    input: &mut Input,
) -> CliResult<Option<Hunk>> {
    loop {
        match edit_once(repo, mode, f, at)? {
            Answer::Same => return Ok(None),
            Answer::Changed(hunk) => return Ok(Some(hunk)),
            Answer::Refused(why) => eprintln!("{why}"),
        }
        loop {
            let mut out = io::stdout().lock();
            out.write_all(
                b"Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ",
            )?;
            out.flush()?;
            let answer = input.read();
            match answer.as_deref().and_then(|a| a.chars().next()) {
                Some('y' | 'Y') => break,
                Some('n' | 'N') => return Ok(None),
                _ if answer.is_none() => return Ok(None),
                _ => {}
            }
        }
    }
}

/// Whether the hunks change the old side; in the other modes they are taken out of the new one.
fn is_forward(mode: PatchMode) -> bool {
    mode.applies_selected() || mode == PatchMode::Stash
}

fn edit_once(repo: &Repository, mode: PatchMode, f: &FileDiff, at: usize) -> CliResult<Answer> {
    let path = repo.git_dir().join(FILE);
    let mut text = b"# Manual hunk edit mode -- see bottom for a quick guide.\n".to_vec();
    f.hunks[at].render(&mut text);
    text.extend_from_slice(guide(mode).as_bytes());
    fs::write(&path, &text)?;
    let editor = proc::editor(&arks_config::ConfigSet::load(Some(repo.git_dir())));
    let ended = proc::edit(&editor, &path);
    let edited = fs::read(&path).unwrap_or_default();
    let _ = fs::remove_file(&path);
    if ended.is_err() {
        let shown = work_tree(repo)
            .ok()
            .and_then(|work| path.strip_prefix(work).ok().map(|p| p.to_path_buf()))
            .unwrap_or(path);
        return Ok(Answer::Refused(format!(
            "error: there was a problem with the editor '{editor}'\nerror: could not edit '{}': Success",
            shown.display()
        )));
    }
    let kept: Vec<u8> = edited
        .split_inclusive(|c| *c == b'\n')
        .filter(|l| !l.starts_with(b"#"))
        .flatten()
        .copied()
        .collect();
    if kept.iter().all(u8::is_ascii_whitespace) {
        return Ok(Answer::Same);
    }
    let mut before = file_header(repo, f, false)?;
    for before_it in &f.hunks[..at] {
        before_it.render(&mut before);
    }
    let lines = before.iter().filter(|c| **c == b'\n').count();
    let failed =
        |why: String| Answer::Refused(format!("{why}\nerror: 'git apply --cached' failed"));
    let forward = is_forward(mode);
    let is_last = at + 1 == f.hunks.len();
    let hunk = match read_hunk(&kept, &f.hunks[at], lines, is_last) {
        Ok(hunk) => hunk,
        Err(NoHunk::Header(why)) => return Ok(Answer::Refused(why)),
        Err(NoHunk::Line(n)) => {
            return Ok(failed(format!("error: corrupt patch at <stdin>:{n}")));
        }
        Err(NoHunk::Cut(hunk)) => {
            let line = if forward {
                hunk.old_start
            } else {
                hunk.new_start
            };
            return Ok(failed(does_not_fit(&f.path, line)));
        }
    };
    if f.old.is_none() && hunk.lines.iter().any(|l| l.sign != b'+') {
        let why = format!("error: new file {} depends on old contents", f.path);
        return Ok(failed(why));
    }
    let hunks = f.hunks.iter().enumerate();
    let hunks = hunks.map(|(i, other)| if i == at { &hunk } else { other });
    let base = if forward { &f.old } else { &f.new };
    let fits = applied(&f.path, bytes_of(base), hunks, !forward).and_then(|bytes| {
        if forward {
            Ok(())
        } else {
            leaves_nothing_new(f, &bytes)
        }
    });
    Ok(match fits {
        Ok(()) => Answer::Changed(hunk),
        Err(why) => failed(why),
    })
}

fn guide(mode: PatchMode) -> String {
    let (minus, plus) = if is_forward(mode) {
        ("'-'", "'+'")
    } else {
        ("'+'", "'-'")
    };
    let verb = match mode {
        PatchMode::Stage => "staging",
        PatchMode::Stash => "stashing",
        PatchMode::ResetHead => "unstaging",
        PatchMode::ResetNothead | PatchMode::CheckoutNothead | PatchMode::WorktreeNothead => {
            "applying"
        }
        _ => "discarding",
    };
    format!(
        "# ---\n# To remove {minus} lines, make them ' ' lines (context).\n# To remove {plus} lines, delete them.\n# Lines starting with # will be removed.\n# If the patch applies cleanly, the edited hunk will immediately be marked for {verb}.\n# If it does not apply cleanly, you will be given an opportunity to\n# edit again.  If all lines of the hunk are removed, then the edit is\n# aborted and the hunk is left unchanged.\n"
    )
}

/// Why an edited text is no hunk.
enum NoHunk {
    Header(String),
    /// This line of the whole patch cannot be read.
    Line(usize),
    /// Its last line has no line end, and so it runs into the hunk behind it.
    Cut(Hunk),
}

/// The hunk in `text`. Without a line of ranges it has those of `was`; what the ranges count is
/// taken from the lines. `before` lines of the patch stand in front of it, and other hunks behind
/// it if it is not the last one.
fn read_hunk(text: &[u8], was: &Hunk, before: usize, is_last: bool) -> Result<Hunk, NoHunk> {
    let mut lines = text.split_inclusive(|c| *c == b'\n').peekable();
    let mut hunk = was.clone();
    hunk.lines.clear();
    hunk.edited = true;
    hunk.use_ = Use::Yes;
    if let Some(first) = lines.next_if(|l| l.starts_with(b"@@")) {
        let header = String::from_utf8_lossy(first.strip_suffix(b"\n").unwrap_or(first));
        let Some((old, new)) = starts(&header) else {
            return Err(NoHunk::Header(format!(
                "error: could not parse hunk header '{header}'\nerror: could not parse hunk header"
            )));
        };
        (hunk.old_start, hunk.new_start) = (old, new);
    }
    // The line of ranges is always written, as the first one.
    let mut number = before + 1;
    for raw in lines {
        number += 1;
        let line = raw.strip_suffix(b"\n");
        let is_whole = line.is_some();
        let line = line.unwrap_or(raw);
        let (sign, text) = match line.split_first() {
            None => (b' ', line),
            Some((&sign, text)) if matches!(sign, b' ' | b'+' | b'-') => (sign, text),
            Some((&b'\\', _)) if !hunk.lines.is_empty() => {
                if let Some(last) = hunk.lines.last_mut() {
                    last.no_eol = true;
                }
                continue;
            }
            Some(_) => return Err(NoHunk::Line(number)),
        };
        // Some editors leave out the last line end. The line of the file still has one.
        if !is_whole {
            return Err(if is_last {
                NoHunk::Line(number)
            } else {
                NoHunk::Cut(hunk)
            });
        }
        hunk.lines.push(Line {
            sign,
            text: text.to_vec(),
            no_eol: false,
        });
    }
    if hunk.lines.iter().all(|l| l.sign == b' ') {
        return Err(NoHunk::Line(number + 1));
    }
    hunk.old_count = hunk.lines.iter().filter(|l| l.sign != b'+').count();
    hunk.new_count = hunk.lines.iter().filter(|l| l.sign != b'-').count();
    Ok(hunk)
}

/// The first line of both sides in `@@ -<old>[,<n>] +<new>[,<n>] @@`.
fn starts(header: &str) -> Option<(usize, usize)> {
    let (ranges, _) = header.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let start = |range: &str| {
        let (start, count) = range.split_once(',').unwrap_or((range, "1"));
        count.parse::<usize>().ok()?;
        start.parse::<usize>().ok()
    };
    Some((start(old)?, start(new)?))
}

fn bytes_of(side: &Side) -> &[u8] {
    side.as_ref().map_or(&[], |(_, bytes)| bytes.as_slice())
}

/// `base` with `hunks`, or with what they change taken out of it (`reverse`). Each must fit, also
/// at another line. The error is what git says of the first one that does not.
pub(super) fn applied<'a>(
    path: &str,
    base: &[u8],
    hunks: impl Iterator<Item = &'a Hunk>,
    reverse: bool,
) -> Result<Vec<u8>, String> {
    // A place behind the end is as good as the end.
    let end = base.split_inclusive(|c| *c == b'\n').count() + 1;
    let hunks = joined(hunks)
        .into_iter()
        .map(|h| arks_object::Hunk {
            old_start: if reverse {
                h.old_start
            } else {
                h.old_start.min(end)
            },
            old_count: h.old_count,
            new_start: if reverse {
                h.new_start.min(end)
            } else {
                h.new_start
            },
            new_count: h.new_count,
            lines: h.lines.into_iter().map(unified_line).collect(),
            text: Vec::new(),
        })
        .collect();
    let mut patch = FilePatch {
        old_path: None,
        new_path: None,
        new_mode: None,
        old_mode: None,
        hunks,
        binary: false,
        index_oids: None,
        quoted_copy: false,
        unidiff_zero: false,
    };
    if reverse {
        patch = patch.reversed();
    }
    apply_hunks(base, &patch).map_err(|line| does_not_fit(path, line))
}

fn does_not_fit(path: &str, line: usize) -> String {
    format!("error: patch failed: {path}:{line}\nerror: {path}: patch does not apply")
}

fn unified_line(line: Line) -> HunkLine {
    let mut text = line.text;
    if !line.no_eol {
        text.push(b'\n');
    }
    match line.sign {
        b' ' => HunkLine::Context(text),
        b'-' => HunkLine::Del(text),
        _ => HunkLine::Add(text),
    }
}

/// The hunks with those put together that share lines, or that follow each other without a line
/// between them, on the old side. Neighbours of a split do, and an edit can make a hunk so long:
/// then it must fit the other side in one piece too, as in git. Says so and leaves them apart when
/// an edit changed the lines that they share.
fn joined<'a>(hunks: impl Iterator<Item = &'a Hunk>) -> Vec<Hunk> {
    let mut out: Vec<Hunk> = Vec::new();
    for hunk in hunks.filter(|h| h.mode.is_none()) {
        let shared = out.last().and_then(|last| {
            let end = last.old_start.saturating_add(last.old_count);
            let is_behind = hunk.old_start > last.old_start;
            end.checked_sub(hunk.old_start).filter(|_| is_behind)
        });
        let (Some(shared), Some(last)) = (shared, out.last_mut()) else {
            out.push(hunk.clone());
            continue;
        };
        match join(last, hunk, shared) {
            Ok(()) => {}
            Err(why) => {
                eprintln!("{why}");
                out.push(hunk.clone());
            }
        }
    }
    out
}

/// Add `hunk` to `last`, which ends with its first `shared` lines.
fn join(last: &mut Hunk, hunk: &Hunk, shared: usize) -> Result<(), String> {
    let text = |lines: &[Line]| {
        let mut text = Vec::new();
        for line in lines {
            text.push(line.sign);
            text.extend_from_slice(&line.text);
            text.push(b'\n');
        }
        String::from_utf8_lossy(&text).into_owned()
    };
    let own = hunk.lines.iter().take(shared);
    let context = own.take_while(|l| l.sign == b' ').count();
    if context < shared {
        return Err(format!(
            "error: expected context line #{} in\n{}",
            context + 1,
            text(&hunk.lines)
        ));
    }
    let (first, rest) = hunk.lines.split_at(shared);
    let same = last.lines.len() >= shared
        && last.lines[last.lines.len() - shared..]
            .iter()
            .zip(first)
            .all(|(a, b)| a.sign == b.sign && a.text == b.text && a.no_eol == b.no_eol);
    if !same {
        return Err(format!(
            "error: hunks do not overlap:\n{}\n\tdoes not end with:\n{}",
            text(&last.lines),
            text(first)
        ));
    }
    last.lines.extend_from_slice(rest);
    last.old_count += hunk.old_count - shared;
    last.new_count += hunk.new_count - shared;
    Ok(())
}

/// A file that the old side does not have goes as a whole, or the hunks do not fit: `left` is
/// what they leave of it.
fn leaves_nothing_new(f: &FileDiff, left: &[u8]) -> Result<(), String> {
    if f.old.is_some() || left.is_empty() {
        return Ok(());
    }
    let path = &f.path;
    Err(format!(
        "error: removal patch leaves file contents\nerror: {path}: patch does not apply"
    ))
}

/// Whether the user edited a hunk of this file.
pub(super) fn is_in(f: &FileDiff) -> bool {
    f.hunks.iter().any(|h| h.edited)
}

/// The file after the chosen hunks: the old side with them, or the new side without them.
pub(super) fn result(f: &FileDiff, mode: PatchMode) -> Result<Side, String> {
    let forward = is_forward(mode);
    let (base, other) = if forward {
        (&f.old, &f.new)
    } else {
        (&f.new, &f.old)
    };
    let chosen = || f.hunks.iter().filter(|h| h.use_ == Use::Yes);
    let bytes = applied(&f.path, bytes_of(base), chosen(), !forward)?;
    if !forward && f.old.is_none() {
        return leaves_nothing_new(f, &bytes).map(|()| None);
    }
    let takes_mode = chosen().any(|h| h.mode.is_some());
    let from = if takes_mode || base.is_none() {
        other
    } else {
        base
    };
    let mode = from.as_ref().map_or(0o100644, |(mode, _)| *mode);
    Ok(Some((mode, bytes)))
}

/// The file in the work tree without the changes that are in the stash now.
pub(super) fn rest(f: &FileDiff, stashed: &Side) -> CliResult<Result<Side, String>> {
    let mut text = Vec::new();
    let (old, new) = (bytes_of(&f.old), bytes_of(&f.new));
    write_hunks(&mut text, old, bytes_of(stashed), 1, HunkStyle::default())?;
    let hunks = parse_hunks(&text);
    let mode_of = |side: &Side| side.as_ref().map(|(mode, _)| *mode);
    let from = if mode_of(stashed) == mode_of(&f.old) {
        &f.new
    } else {
        &f.old
    };
    let mode = mode_of(from).unwrap_or(0o100644);
    Ok(applied(&f.path, new, hunks.iter(), true).and_then(|bytes| {
        leaves_nothing_new(f, &bytes)?;
        Ok(f.old.is_some().then_some((mode, bytes)))
    }))
}
