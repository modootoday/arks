//! The text of a configuration file, after git-config(1), "CONFIGURATION FILE".
//! "Measured" marks what runs of git 2.43.0 and 2.56.1 add to that page.

/// git-config(1), "integer": `k`, `M` and `G` stand for these factors.
const UNITS: [(u8, i128); 3] = [(b'k', 1 << 10), (b'm', 1 << 20), (b'g', 1 << 30)];

const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

/// One key of a configuration file, in the order of the file.
/// Not for keys whose subsection names something (`remote`, `url`, `branch`,
/// `submodule`): bytes that are not UTF-8 are replaced, two names may become one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Lower case; empty for a key before the first section.
    pub section: String,
    /// As written; lower case in the old form `[section.subsection]`.
    pub subsection: Option<String>,
    /// Lower case.
    pub key: String,
    /// The bytes of the value; `None` for a key without `=`.
    pub value: Option<Vec<u8>>,
    /// The line of the key, counted from 1.
    pub line: usize,
}

/// All keys of `text`, or the number of the line that git calls bad.
pub(crate) fn entries(text: &[u8]) -> Result<Vec<Entry>, usize> {
    Entries::new(text).collect()
}

/// The keys of a text one by one, so that a caller can refuse a key before a
/// bad line further down is found, as git does.
pub(crate) struct Entries<'a> {
    rest: &'a [u8],
    line: usize,
    /// What stands before the key in its full name, with the last dot.
    prefix: Vec<u8>,
    failed: bool,
}

impl Iterator for Entries<'_> {
    type Item = Result<Entry, usize>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        let item = self.next_entry().transpose();
        self.failed = matches!(item, Some(Err(_)));
        item
    }
}

impl<'a> Entries<'a> {
    pub(crate) fn new(text: &'a [u8]) -> Self {
        let mut list = Self {
            rest: text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(text),
            line: 1,
            prefix: Vec::new(),
            failed: false,
        };
        // Measured: a first line that is only a part of the mark is bad, and
        // the error names line 2.
        let first = match text.iter().position(|&b| b == b'\n') {
            Some(end) => text[..end].strip_suffix(b"\r").unwrap_or(&text[..end]),
            None => text,
        };
        if matches!(first.len(), 1 | 2) && BYTE_ORDER_MARK.starts_with(first) {
            list.line = 2;
        }
        list
    }

    /// The next byte, `None` at the end. A `\r\n` counts as `\n`.
    fn peek(&self) -> Option<u8> {
        match self.rest {
            [b'\r', b'\n', ..] => Some(b'\n'),
            [byte, ..] => Some(*byte),
            [] => None,
        }
    }

    fn step(&mut self) {
        if self.peek() == Some(b'\n') {
            self.line += 1;
        }
        let width = if self.rest.starts_with(b"\r\n") { 2 } else { 1 };
        self.rest = self.rest.get(width..).unwrap_or_default();
    }

    /// The line of an error at the next byte in a section header. Measured: at
    /// a line end and at the end of the text, git names the line after it.
    fn bad_line(&self) -> usize {
        self.line + usize::from(matches!(self.peek(), None | Some(b'\n')))
    }

    fn next_entry(&mut self) -> Result<Option<Entry>, usize> {
        while let Some(byte) = self.peek() {
            match byte {
                b'\n' => self.step(),
                _ if is_blank(byte) => self.step(),
                b'#' | b';' => self.skip_comment(),
                b'[' => {
                    self.step();
                    self.read_section()?;
                }
                _ if byte.is_ascii_alphabetic() => return self.read_key().map(Some),
                _ => return Err(self.line),
            }
        }
        Ok(None)
    }

    fn skip_comment(&mut self) {
        while !matches!(self.peek(), None | Some(b'\n')) {
            self.step();
        }
    }

    /// Reads a section header after its `[`.
    fn read_section(&mut self) -> Result<(), usize> {
        self.prefix.clear();
        loop {
            match self.peek() {
                Some(b']') if !self.prefix.is_empty() => break,
                Some(b) if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.') => {
                    self.prefix.push(b.to_ascii_lowercase());
                    self.step();
                }
                // Measured: `[ "b"]` has an empty section name.
                Some(b) if is_blank(b) || b == b'\n' => {
                    self.read_subsection()?;
                    break;
                }
                _ => return Err(self.bad_line()),
            }
        }
        if self.peek() != Some(b']') {
            return Err(self.bad_line());
        }
        self.step();
        self.prefix.push(b'.');
        Ok(())
    }

    /// Reads ` "subsection"`. Measured: a line end or the end of the text in
    /// here is bad in its own line.
    fn read_subsection(&mut self) -> Result<(), usize> {
        while self.peek().is_some_and(is_blank) {
            self.step();
        }
        if self.peek() != Some(b'"') {
            return Err(self.line);
        }
        self.step();
        self.prefix.push(b'.');
        loop {
            let mut byte = self.peek();
            if byte == Some(b'"') {
                self.step();
                return Ok(());
            }
            // git-config(1), "Syntax": a backslash is dropped before any byte.
            if byte == Some(b'\\') {
                self.step();
                byte = self.peek();
            }
            match byte {
                None | Some(b'\n') => return Err(self.line),
                Some(byte) => self.prefix.push(byte),
            }
            self.step();
        }
    }

    fn read_key(&mut self) -> Result<Entry, usize> {
        let line = self.line;
        let mut name = self.prefix.clone();
        while let Some(byte) = self.peek() {
            if !byte.is_ascii_alphanumeric() && byte != b'-' {
                break;
            }
            name.push(byte.to_ascii_lowercase());
            self.step();
        }
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.step();
        }
        let value = match self.peek() {
            None | Some(b'\n') => None,
            Some(b'=') => {
                self.step();
                Some(self.read_value()?)
            }
            Some(_) => return Err(self.line),
        };
        Ok(entry_of(&name, value, line))
    }

    /// Reads a value up to the end of its last line.
    fn read_value(&mut self) -> Result<Vec<u8>, usize> {
        let mut value = Vec::new();
        // The length without the blanks at the end that are to be dropped.
        let mut kept = 0;
        let mut quoted = false;
        loop {
            match self.peek() {
                None | Some(b'\n') if quoted => return Err(self.line),
                None | Some(b'\n') => break,
                // Measured: blanks before a quote stay, even before `""`.
                Some(b'"') => {
                    quoted = !quoted;
                    kept = value.len();
                }
                Some(b'#' | b';') if !quoted => {
                    self.skip_comment();
                    break;
                }
                Some(b'\\') => {
                    self.step();
                    value.extend(self.escaped()?);
                    kept = value.len();
                }
                // git-config(1), "Syntax": blanks around a value are dropped,
                // those inside are kept as they are (2.43.0: as spaces).
                Some(byte) if !quoted && is_blank(byte) => {
                    if !value.is_empty() {
                        value.push(byte);
                    }
                }
                Some(byte) => {
                    value.push(byte);
                    kept = value.len();
                }
            }
            self.step();
        }
        value.truncate(kept);
        Ok(until_nul(&value).to_vec())
    }

    /// What a backslash and the next byte stand for; `None` for a line that
    /// goes on. Measured: at the end of the text it counts as a line end.
    fn escaped(&mut self) -> Result<Option<u8>, usize> {
        Ok(match self.peek() {
            None => {
                self.line += 1;
                None
            }
            Some(b'\n') => None,
            Some(b't') => Some(b'\t'),
            Some(b'b') => Some(0x08),
            Some(b'n') => Some(b'\n'),
            Some(byte @ (b'"' | b'\\')) => Some(byte),
            Some(_) => return Err(self.line),
        })
    }
}

/// Splits a full name at its first and its last dot.
/// Measured: a NUL in a subsection ends the whole name, and one in a value
/// ends the value.
fn entry_of(name: &[u8], value: Option<Vec<u8>>, line: usize) -> Entry {
    let name = until_nul(name);
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let first = name.iter().position(|&b| b == b'.');
    let last = name.iter().rposition(|&b| b == b'.');
    let (section, subsection, key) = match (first, last) {
        (Some(first), Some(last)) => (
            text(&name[..first]),
            name.get(first + 1..last).map(text),
            text(&name[last + 1..]),
        ),
        _ => (String::new(), None, text(name)),
    };
    Entry {
        section,
        subsection,
        key,
        value,
        line,
    }
}

/// What git takes a value for as a boolean, `None` where it refuses it.
/// git-config(1), "boolean": the words in any case, no `=` for true, an empty
/// value for false. Measured: any number of 32 bits as well, 0 for false.
pub fn config_bool(value: Option<&[u8]>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    let is = |words: [&str; 3]| {
        words
            .iter()
            .any(|w| value.eq_ignore_ascii_case(w.as_bytes()))
    };
    if value.is_empty() || is(["false", "no", "off"]) {
        return Some(false);
    }
    if is(["true", "yes", "on"]) {
        return Some(true);
    }
    let number = i32::try_from(config_number(value).ok()?).ok()?;
    Some(number != 0)
}

/// The number that git reads for an integer key, or its reason to refuse it.
/// Measured: white space and one sign may come first; a number too large is
/// out of range whatever follows it.
pub fn config_number(value: &[u8]) -> Result<i64, &'static str> {
    let space = |b: u8| matches!(b, b' ' | b'\t'..=b'\r');
    let start = value.iter().position(|&b| !space(b));
    let value = &value[start.unwrap_or(value.len())..];
    let (sign, digits) = match value {
        [b'-', rest @ ..] => (-1, rest),
        [b'+', rest @ ..] => (1, rest),
        _ => (1, value),
    };
    let (size, unit) = leading_number(digits).ok_or("invalid unit")?;
    let in_range = |n: i128| i64::try_from(n).map_err(|_| "out of range");
    let number = i128::from(in_range(sign * size)?);
    let factor = match unit {
        [] => 1,
        [unit] => UNITS
            .iter()
            .find(|(name, _)| unit.eq_ignore_ascii_case(name))
            .map(|&(_, factor)| factor)
            .ok_or("invalid unit")?,
        _ => return Err("invalid unit"),
    };
    in_range(number * factor)
}

/// The number at the start of `text` and what follows it.
/// Measured: `0x` is base 16, `0b` base 2, `0` base 8; without a digit after
/// them, `0x` and `0b` are the number 0 and a rest.
fn leading_number(text: &[u8]) -> Option<(i128, &[u8])> {
    let (base, digits) = match text {
        [b'0', b'x' | b'X', d, ..] if d.is_ascii_hexdigit() => (16, &text[2..]),
        [b'0', b'b' | b'B', b'0' | b'1', ..] => (2, &text[2..]),
        [b'0', ..] => (8, text),
        _ => (10, text),
    };
    let digit = |b: &u8| char::from(*b).to_digit(base);
    let count = digits.iter().take_while(|b| digit(b).is_some()).count();
    let (digits, rest) = digits.split_at(count);
    // Far above 64 bits is enough to be out of range.
    let size = digits.iter().filter_map(digit).fold(0i128, |sum, d| {
        (sum * i128::from(base) + i128::from(d)).min(1 << 70)
    });
    (count > 0).then_some((size, rest))
}

/// A blank of the grammar. git-config(1) names space and tab; measured for
/// each byte: a lone `\r` as well, but no vertical tab and no form feed.
fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r')
}

fn until_nul(text: &[u8]) -> &[u8] {
    text.split(|&b| b == 0).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full names and values, for short comparisons.
    fn read(text: &str) -> Result<Vec<(String, Option<String>)>, usize> {
        let name = |e: &Entry| match &e.subsection {
            Some(sub) => format!("{}|{sub}|{}", e.section, e.key),
            None => format!("{}|{}", e.section, e.key),
        };
        let value = |e: &Entry| Some(String::from_utf8_lossy(e.value.as_ref()?).into_owned());
        let list = entries(text.as_bytes())?;
        Ok(list.iter().map(|e| (name(e), value(e))).collect())
    }

    fn one(text: &str) -> (String, Option<String>) {
        let mut list = read(text).unwrap();
        assert_eq!(list.len(), 1, "{text:?}");
        list.remove(0)
    }

    fn value(text: &str) -> String {
        one(&format!("[a]\nk = {text}")).1.unwrap()
    }

    #[test]
    fn names() {
        for (text, name) in [
            ("[A]\nKey\n", "a|key"),
            ("[a \"B.c\"]k", "a|B.c|k"),
            ("[a \"B\\\"\\x\"]\nk", "a|B\"x|k"),
            ("[a \"\"]\nk", "a||k"),
            ("[a.B]\nk", "a|b|k"),
            ("[a.b \"C\"]\nk", "a|b.C|k"),
            ("[.a]\nk", "|a|k"),
            ("[ \"a\"]\nk", "|a|k"),
            ("k", "|k"),
            ("\u{feff}[a] # c\r\nk\r\n", "a|k"),
        ] {
            assert_eq!(one(text), (name.to_string(), None), "{text:?}");
        }
    }

    #[test]
    fn values() {
        for (text, want) in [
            ("", ""),
            (" v  w \t\r\n", "v  w"),
            ("v\tw", "v\tw"),
            ("\" v \" ", " v "),
            ("a\"b c\"d ; e", "ab cd"),
            ("\"v # c\" # d", "v # c"),
            ("v \\\n w", "v  w"),
            ("v\\\r\nw", "vw"),
            ("v\\", "v"),
            ("\\t\\n\\\"\\\\", "\t\n\"\\"),
            ("v\0w", "v"),
            ("v \"\" ", "v "),
            ("\x0bv\x0c", "\x0bv\x0c"),
            ("=v", "=v"),
        ] {
            assert_eq!(value(text), want, "{text:?}");
        }
    }

    #[test]
    fn bad_lines() {
        for (text, line) in [
            ("[a\n]\nk", 1),
            ("[a", 2),
            ("[a \"", 1),
            ("[a \"b\"", 2),
            ("[a \"b\"\n]", 2),
            ("[a \"b\nc\"]", 1),
            ("[]\nk", 1),
            ("[a_b]", 1),
            ("[a]\nk # c\n", 2),
            ("[a]\n1k", 2),
            ("[a]\nk\n = v", 3),
            ("[a]\nk = \"v\n", 2),
            ("[a]\nk = \"v\\", 3),
            ("[a]\nk = \\q\n", 2),
            ("[a]\n\n\n%", 4),
        ] {
            assert_eq!(read(text), Err(line), "{text:?}");
        }
        assert_eq!(entries(b"\xef\xbb"), Err(2));
        assert_eq!(entries(b"\xef\nk"), Err(2));
        assert_eq!(entries(b"\xefk"), Err(1));
    }

    #[test]
    fn keys_before_a_bad_line_and_their_lines() {
        let mut list = Entries::new(b"[a]\nk = v\\\nw\n\nj\n%");
        assert_eq!(list.next().unwrap().unwrap().line, 2);
        assert_eq!(list.next().unwrap().unwrap().line, 5);
        assert_eq!(list.next(), Some(Err(6)));
        assert_eq!(list.next(), None);
    }

    #[test]
    fn booleans() {
        for text in ["true", "YES", "On", "1", "-1", "0x10", "1k", "-2147483648"] {
            assert_eq!(config_bool(Some(text.as_bytes())), Some(true), "{text}");
        }
        for text in ["", "False", "no", "OFF", "0", "0x0", "00"] {
            assert_eq!(config_bool(Some(text.as_bytes())), Some(false), "{text}");
        }
        for text in ["t", " true", "maybe", "08", "2147483648", "2g", "\u{ff}"] {
            assert_eq!(config_bool(Some(text.as_bytes())), None, "{text}");
        }
        assert_eq!(config_bool(None), Some(true));
    }

    #[test]
    fn numbers() {
        for (text, want) in [
            ("0", 0),
            (" +1", 1),
            ("-0x1F", -31),
            ("010", 8),
            ("0b11", 3),
            ("2G", 1 << 31),
            ("-8589934592g", i64::MIN),
            ("9223372036854775807", i64::MAX),
        ] {
            assert_eq!(config_number(text.as_bytes()), Ok(want), "{text}");
        }
        for text in ["", "-", "k", "08", "0x", "0b2", "1kb", "1 ", "--1", "1.0"] {
            assert_eq!(
                config_number(text.as_bytes()),
                Err("invalid unit"),
                "{text}"
            );
        }
        for text in [
            "9223372036854775808",
            "8589934592g",
            "99999999999999999999x",
        ] {
            assert_eq!(
                config_number(text.as_bytes()),
                Err("out of range"),
                "{text}"
            );
        }
        assert_eq!(config_number(&[b'9'; 5000]), Err("out of range"));
    }
}
