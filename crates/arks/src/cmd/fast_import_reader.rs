//! The lines and the `data` of a `fast-import` stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, sections "Input Format", "Commands" and
//! "data". Which empty lines a stream may have is in [[sot:root/cli-surface]].

use crate::error::{CliError, CliResult};

pub(super) struct StreamReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> StreamReader<'a> {
    pub(super) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// The next line as it stands, comments too, and where the one after it begins.
    fn line(&self) -> Option<(String, usize)> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let rest = &self.buf[self.pos..];
        let length = rest.iter().position(|&b| b == b'\n');
        let line = &rest[..length.unwrap_or(rest.len())];
        let next = self.pos + length.map_or(rest.len(), |at| at + 1);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        Some((String::from_utf8_lossy(line).into_owned(), next))
    }

    /// Comments may stand before every line of a command.
    fn skip_comments(&mut self) {
        while self.buf.get(self.pos) == Some(&b'#') {
            let Some((_, next)) = self.line() else { return };
            self.pos = next;
        }
    }

    /// The next line of a command, which stays the next one.
    pub(super) fn peek_line(&mut self) -> Option<String> {
        self.skip_comments();
        self.line().map(|(line, _)| line)
    }

    /// The line at the start of a command. A comment is one, because `feature` cannot follow it.
    pub(super) fn first_line(&mut self) -> Option<String> {
        let (line, next) = self.line()?;
        self.pos = next;
        Some(line)
    }

    /// What comes after `word` in the next line, if the line begins with it.
    pub(super) fn after(&mut self, word: &str) -> Option<String> {
        self.skip_comments();
        let (line, next) = self.line()?;
        let rest = line.strip_prefix(word)?.to_owned();
        self.pos = next;
        Some(rest)
    }

    /// An empty line right here.
    pub(super) fn skip_empty_line(&mut self) {
        if self.buf.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
    }

    /// The empty line that may end a command, also after comments.
    pub(super) fn end_command(&mut self) {
        self.skip_comments();
        self.skip_empty_line();
    }

    /// `mark :<number>`
    pub(super) fn mark(&mut self) -> CliResult<Option<u32>> {
        let Some(text) = self.after("mark :") else {
            return Ok(None);
        };
        let mark = u32::try_from(number(&text)?);
        mark.map(Some)
            .map_err(|_| CliError::fatal(format!("mark :{text} is too large")))
    }

    /// `data <count>` or `data <<<delimiter>`, with the line end that may follow the contents.
    pub(super) fn data(&mut self) -> CliResult<Vec<u8>> {
        let Some(spec) = self.after("data ") else {
            let found = self.peek_line().unwrap_or_default();
            let why = format!("expected 'data n' command, found: {found}");
            return Err(CliError::fatal(why));
        };
        if let Some(delimiter) = spec.strip_prefix("<<") {
            return self.delimited(delimiter);
        }
        let count = usize::try_from(number(&spec)?).unwrap_or(usize::MAX);
        let there = self.buf.len() - self.pos;
        if count > there {
            let missing = count - there;
            let why = format!("EOF in data ({missing} bytes remaining)");
            return Err(CliError::fatal(why));
        }
        let data = self.buf[self.pos..self.pos + count].to_vec();
        self.pos += count;
        if self.buf[self.pos..].starts_with(b"\r\n") {
            self.pos += 1;
        }
        self.skip_empty_line();
        Ok(data)
    }

    fn delimited(&mut self, delimiter: &str) -> CliResult<Vec<u8>> {
        let mut data = Vec::new();
        loop {
            let (line, next) = self.line().ok_or_else(|| {
                CliError::fatal(format!("EOF in data (terminator '{delimiter}' not found)"))
            })?;
            self.pos = next;
            if line == delimiter {
                break;
            }
            data.extend_from_slice(line.as_bytes());
            data.push(b'\n');
        }
        self.skip_empty_line();
        Ok(data)
    }
}

/// The number at the start of `text`. What follows it does not count, and no digit at all is 0,
/// as in git.
fn number(text: &str) -> CliResult<u64> {
    let digits = text.trim_ascii_start();
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    let end = digits.bytes().position(|b| !b.is_ascii_digit());
    let digits = &digits[..end.unwrap_or(digits.len())];
    if digits.is_empty() && !text.contains('-') {
        return Ok(0);
    }
    digits
        .parse()
        .map_err(|_| CliError::fatal(format!("number out of range: {text}")))
}
