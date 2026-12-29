//! The changed words of a hunk, as `--word-diff` and `--color-words` show them.
//!
//! Primary: <https://git-scm.com/docs/git-diff> (`--word-diff`, `--word-diff-regex`).

use super::emit::{NEW, OLD, Out, RESET};
use super::options::{DiffOptions, WordDiff};
use super::xdiff::{self, Op};
use crate::error::CliResult;
use std::io::Write;

/// Words of a text: maximal runs of non-whitespace (default word regex)
/// as byte ranges.
fn words(t: &[u8], re: Option<&crate::cmd::bre::Bre>) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    match re {
        Some(r) => {
            let mut from = 0;
            while from < t.len() {
                match r.find_from(t, from) {
                    Some((s, e)) if e > s => {
                        // Words never span a newline.
                        let e = t[s..e]
                            .iter()
                            .position(|c| *c == b'\n')
                            .map_or(e, |k| s + k);
                        if e > s {
                            v.push((s, e));
                        }
                        from = e.max(s + 1);
                    }
                    Some((s, _)) => from = s + 1,
                    None => break,
                }
            }
        }
        None => {
            let mut i = 0;
            while i < t.len() {
                if xdiff::is_space(&t[i]) {
                    i += 1;
                    continue;
                }
                let s = i;
                while i < t.len() && !xdiff::is_space(&t[i]) {
                    i += 1;
                }
                v.push((s, i));
            }
        }
    }
    v
}

/// Word-diff rendering of one hunk (`--word-diff`, `--color-words`).
pub(super) fn word_hunk<W: Write>(
    out: &mut Out<'_, W>,
    o: &DiffOptions,
    mode: &WordDiff,
    ops: &[Op],
    pos: &[(usize, usize)],
    al: &[&[u8]],
    bl: &[&[u8]],
) -> CliResult<()> {
    let re = o
        .word_regex
        .as_ref()
        .map(|r| crate::cmd::bre::Bre::with_mode(r, false, true));
    let mut i = 0;
    while i < ops.len() {
        if ops[i] == Op::Eq {
            let line = bl[pos[i].1];
            match mode {
                // The line prefix starts each logical line only (not `~`).
                WordDiff::Porcelain => {
                    out.raw(out.prefix.as_bytes())?;
                    out.raw(b" ")?;
                    out.raw(line.strip_suffix(b"\n").unwrap_or(line))?;
                    out.raw(b"\n~\n")?;
                }
                _ => {
                    let body = line.strip_suffix(b"\n").unwrap_or(line);
                    out.raw(out.prefix.as_bytes())?;
                    out.raw(body)?;
                    if out.color && !body.is_empty() {
                        out.raw(RESET.as_bytes())?;
                    }
                    out.raw(b"\n")?;
                }
            }
            i += 1;
            continue;
        }
        let mut minus = Vec::new();
        let mut plus = Vec::new();
        while i < ops.len() && ops[i] != Op::Eq {
            match ops[i] {
                Op::Del => minus.extend_from_slice(al[pos[i].0]),
                Op::Ins => plus.extend_from_slice(bl[pos[i].1]),
                Op::Eq => {}
            }
            i += 1;
        }
        word_block(out, mode, &minus, &plus, re.as_ref())?;
    }
    Ok(())
}

fn word_block<W: Write>(
    out: &mut Out<'_, W>,
    mode: &WordDiff,
    minus: &[u8],
    plus: &[u8],
    re: Option<&crate::cmd::bre::Bre>,
) -> CliResult<()> {
    let mw = words(minus, re);
    let pw = words(plus, re);
    let mlines: Vec<&[u8]> = mw.iter().map(|(s, e)| &minus[*s..*e]).collect();
    let plines: Vec<&[u8]> = pw.iter().map(|(s, e)| &plus[*s..*e]).collect();
    let ops = xdiff::diff_lines(&mlines, &plines, &Default::default());
    let mut text: Vec<u8> = Vec::new();
    let color = out.color || *mode == WordDiff::Color;
    let porcelain = *mode == WordDiff::Porcelain;
    let emit_seg = |text: &mut Vec<u8>, kind: char, seg: &[u8]| {
        if seg.is_empty() {
            return;
        }
        for (k, part) in seg.split(|c| *c == b'\n').enumerate() {
            if k > 0 {
                text.extend_from_slice(if porcelain { b"~\n" } else { b"\n" });
            }
            if part.is_empty() {
                continue;
            }
            match (kind, porcelain, color) {
                (_, true, _) => {
                    text.push(kind as u8);
                    text.extend_from_slice(part);
                    text.push(b'\n');
                }
                (' ', false, _) => text.extend_from_slice(part),
                ('-', false, true) => {
                    text.extend_from_slice(OLD.as_bytes());
                    text.extend_from_slice(part);
                    text.extend_from_slice(RESET.as_bytes());
                }
                ('+', false, true) => {
                    text.extend_from_slice(NEW.as_bytes());
                    text.extend_from_slice(part);
                    text.extend_from_slice(RESET.as_bytes());
                }
                ('-', false, false) => {
                    text.extend_from_slice(b"[-");
                    text.extend_from_slice(part);
                    text.extend_from_slice(b"-]");
                }
                (_, false, false) => {
                    text.extend_from_slice(b"{+");
                    text.extend_from_slice(part);
                    text.extend_from_slice(b"+}");
                }
                _ => {}
            }
        }
    };
    // Walk the word script: common text is taken from the plus side.
    let (mut mi, mut pi) = (0usize, 0usize);
    let mut plus_at = 0usize;
    let mut k = 0;
    while k < ops.len() {
        if ops[k] == Op::Eq {
            mi += 1;
            pi += 1;
            k += 1;
            continue;
        }
        let (ms, ps) = (mi, pi);
        while k < ops.len() && ops[k] != Op::Eq {
            match ops[k] {
                Op::Del => mi += 1,
                Op::Ins => pi += 1,
                Op::Eq => {}
            }
            k += 1;
        }
        // Common text up to the change.
        let upto = if ps < pw.len() {
            pw[ps].0
        } else if ps > 0 {
            pw[ps - 1].1
        } else {
            0
        };
        emit_seg(&mut text, ' ', &plus[plus_at..upto.max(plus_at)]);
        plus_at = upto.max(plus_at);
        if mi > ms {
            emit_seg(&mut text, '-', &minus[mw[ms].0..mw[mi - 1].1]);
        }
        if pi > ps {
            emit_seg(&mut text, '+', &plus[pw[ps].0..pw[pi - 1].1]);
            plus_at = pw[pi - 1].1;
        }
    }
    let tail = &plus[plus_at.min(plus.len())..];
    if porcelain {
        if !tail.is_empty() {
            emit_seg(&mut text, ' ', tail);
        }
        if !text.ends_with(b"~\n") {
            text.extend_from_slice(b"~\n");
        }
        // The line prefix starts each logical line (after a `~`) only.
        let mut line_start = true;
        for line in text.split_inclusive(|c| *c == b'\n') {
            if line == b"~\n" {
                line_start = true;
            } else if line_start {
                out.raw(out.prefix.as_bytes())?;
                line_start = false;
            }
            out.raw(line)?;
        }
        return Ok(());
    }
    emit_seg(&mut text, ' ', tail);
    if plus.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    for line in text.split_inclusive(|c| *c == b'\n') {
        out.raw(out.prefix.as_bytes())?;
        out.raw(line)?;
    }
    if !text.ends_with(b"\n") {
        out.raw(b"\n")?;
    }
    Ok(())
}
