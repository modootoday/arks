//! Columns and wrapped text in a pretty format: `%<(…)`, `%>(…)`, `%><(…)` and `%w(…)`.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats> (behaviour, not code).

use crate::cmd::char_width::{pieces, width};
use std::iter::Peekable;
use std::str::Chars;

/// The widest column and the deepest indent; a larger number is no placeholder.
const LIMIT: usize = 16384;

/// What `%<(…)` and the like ask of the next placeholder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Column {
    side: Side,
    /// `%>>`: take spaces that stand before the column.
    takes_spaces: bool,
    /// `%<|`: `width` is a column of the line.
    to_column: bool,
    width: usize,
    cut: Option<Cut>,
}

/// Where the text stands.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Side {
    Left,
    Right,
    Middle,
}

/// What `..` replaces in text that is too long.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    End,
    Start,
    Middle,
}

impl Column {
    /// Read a column behind its `%`. The second value is false when the placeholder is not
    /// complete: it is shown as text, and a column that was read counts all the same.
    pub(super) fn parse(chars: &mut Peekable<Chars<'_>>) -> (Option<Self>, bool) {
        let first = chars.next();
        let (side, takes_spaces) = match (first, chars.peek()) {
            (Some('<'), _) => (Side::Left, false),
            (Some('>'), Some('<')) => (Side::Middle, false),
            (Some('>'), Some('>')) => (Side::Right, true),
            (Some('>'), _) => (Side::Right, false),
            _ => return (None, false),
        };
        if takes_spaces || side == Side::Middle {
            chars.next();
        }
        let to_column = chars.next_if_eq(&'|').is_some();
        if chars.next() != Some('(') {
            return (None, false);
        }
        let mut number = String::new();
        let end = loop {
            match chars.next() {
                Some(c @ (')' | ',')) => break c,
                Some(c) => number.push(c),
                None => return (None, false),
            }
        };
        let Some(width) = columns(&number, to_column) else {
            return (None, false);
        };
        let column = |cut| Column {
            side,
            takes_spaces,
            to_column,
            width,
            cut,
        };
        if end == ')' {
            return (Some(column(None)), true);
        }
        let mut name = String::new();
        for c in chars.by_ref() {
            name.push(c);
            if c == ')' {
                break;
            }
        }
        let cut = match name.as_str() {
            "trunc)" => Some(Cut::End),
            "ltrunc)" => Some(Cut::Start),
            "mtrunc)" => Some(Cut::Middle),
            _ => None,
        };
        (Some(column(cut)), cut.is_some())
    }

    /// Fit what `out` has from `start` on; `indent` columns stand in front of each line.
    /// Returns where it starts now.
    pub(super) fn fit(self, out: &mut Vec<u8>, mut start: usize, indent: usize) -> usize {
        let line = out[..start].iter().rposition(|b| *b == b'\n');
        let mut room = if self.to_column {
            let before = width(&out[line.map_or(0, |end| end + 1)..start]);
            self.width.saturating_sub(before + indent)
        } else {
            self.width
        };
        let len = width(&out[start..]);
        if self.takes_spaces && len > room {
            // The first byte of the text stays.
            let spaces = out[..start].iter().skip(1).rev();
            let spaces = spaces.take_while(|b| **b == b' ').count();
            let taken = spaces.min(len - room);
            out.drain(start - taken..start);
            start -= taken;
            room += taken;
        }
        if len > room {
            if let Some(cut) = self.cut {
                let text = out.split_off(start);
                out.extend(shorten(&text, len, room, cut));
            }
            return start;
        }
        let free = room - len;
        let before = match self.side {
            Side::Left => 0,
            Side::Right => free,
            Side::Middle => free / 2,
        };
        out.splice(start..start, std::iter::repeat_n(b' ', before));
        out.resize(out.len() + free - before, b' ');
        start
    }
}

/// The number in front of a `)` or `,`; what follows its digits does not count. In `%<|(-3)` it
/// is counted from the right edge of the terminal.
fn columns(text: &str, to_column: bool) -> Option<usize> {
    let text = text.trim_start();
    let (minus, digits) = match text.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit());
    let number: usize = digits[..end.unwrap_or(digits.len())].parse().ok()?;
    if number == 0 || number > LIMIT {
        return None;
    }
    if !minus {
        return Some(number);
    }
    let edge: Option<usize> = std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok());
    let edge = edge.filter(|edge| *edge > 0).unwrap_or(80);
    to_column.then(|| edge.checked_sub(number)).flatten()
}

/// `text`, which has `len` columns, with `..` for as many that `room` is left.
fn shorten(text: &[u8], len: usize, room: usize, cut: Cut) -> Vec<u8> {
    let kept = room.saturating_sub(2);
    let gone = match cut {
        Cut::End => kept..len,
        Cut::Start => 0..len - kept,
        Cut::Middle => {
            let from = (room / 2).saturating_sub(1);
            from..from + len - kept
        }
    };
    let mut out = Vec::new();
    let (mut at, mut dots) = (0, false);
    for (piece, columns) in pieces(text) {
        if columns == 0 || !gone.contains(&at) {
            out.extend_from_slice(piece);
        } else if !dots {
            out.extend_from_slice(b"..");
            dots = true;
        }
        at += columns;
    }
    out
}

/// `%w(<width>,<first indent>,<indent>)` and the place in the output from which it counts.
#[derive(Clone, Copy, Default)]
pub(super) struct Wrap {
    width: usize,
    first: usize,
    other: usize,
    from: usize,
}

impl Wrap {
    /// Read what is behind `%w`.
    pub(super) fn parse(chars: &mut Peekable<Chars<'_>>) -> Option<Self> {
        if chars.next() != Some('(') {
            return None;
        }
        let mut inner = String::new();
        loop {
            match chars.next()? {
                ')' => break,
                c => inner.push(c),
            }
        }
        let mut wrap = Self::default();
        if inner.is_empty() {
            return Some(wrap);
        }
        let mut numbers = inner.split(',').map(|text| {
            let text = text.trim_start();
            let digits = text.strip_prefix('+').unwrap_or(text);
            let is_number = digits.bytes().all(|b| b.is_ascii_digit());
            match digits {
                "" => Some(0),
                _ if is_number => digits.parse().ok().filter(|n| *n <= LIMIT),
                _ => None,
            }
        });
        wrap.width = numbers.next()??;
        wrap.first = numbers.next().unwrap_or(Some(0))?;
        wrap.other = numbers.next().unwrap_or(Some(0))?;
        numbers.next().is_none().then_some(wrap)
    }

    /// Wrap the output up to here, and go on with `next`.
    pub(super) fn change(&mut self, out: &mut Vec<u8>, next: Self) {
        if (self.width, self.first, self.other) != (0, 0, 0) {
            let text = out.split_off(self.from.min(out.len()));
            out.extend(wrap(&text, self.width, self.first, self.other));
        }
        *self = Self {
            from: out.len(),
            ..next
        };
    }
}

/// `text` up to its first NUL in lines of `width` columns. With `width` 0 only the indents are
/// added. A line end before a letter or a digit is a space; an empty line and the spaces between
/// the words stay.
fn wrap(text: &[u8], width: usize, first: usize, other: usize) -> Vec<u8> {
    let text = text.split(|b| *b == 0).next().unwrap_or_default();
    let mut out = Vec::new();
    let indent = |out: &mut Vec<u8>, columns| out.resize(out.len() + columns, b' ');
    if width == 0 {
        for (i, line) in text.split_inclusive(|b| *b == b'\n').enumerate() {
            indent(&mut out, if i == 0 { first } else { other });
            out.extend_from_slice(line);
        }
        return out;
    }
    let is_utf8 = std::str::from_utf8(text).is_ok();
    let is_space = |at: usize| matches!(text.get(at), Some(b' ' | b'\t' | b'\n' | b'\r'));
    // `line` is where the line begins, `space` the last place at which it can end.
    let (mut line, mut space, mut at) = (0, None, 0);
    let (mut column, mut columns) = (first, first);
    loop {
        if at < text.len() && !is_space(at) {
            let (len, wide) = match pieces(&text[at..]).next() {
                Some((piece, wide)) if is_utf8 => (piece.len(), wide),
                _ => (1, 1),
            };
            at += len;
            column += wide;
            continue;
        }
        let end = if column <= width || space.is_none() {
            let from = space.unwrap_or(line);
            if from == text.len() {
                return out;
            }
            if space.is_none() {
                indent(&mut out, columns);
            }
            out.extend_from_slice(&text[from..at]);
            match text.get(at) {
                None => return out,
                Some(b'\n') => {
                    let next = at + 1;
                    if text.get(next).is_some_and(u8::is_ascii_alphanumeric) {
                        out.push(b' ');
                        space = Some(next);
                        None
                    } else {
                        if text.get(next) == Some(&b'\n') {
                            out.push(b'\n');
                        }
                        Some(next)
                    }
                }
                Some(c) => {
                    if *c == b'\t' {
                        column |= 7;
                    }
                    space = Some(at);
                    None
                }
            }
        } else {
            space
        };
        if let Some(end) = end {
            out.push(b'\n');
            line = end + usize::from(is_space(end));
            (space, at) = (None, line);
            (column, columns) = (other, other);
        } else {
            column += 1;
            at += 1;
        }
    }
}
