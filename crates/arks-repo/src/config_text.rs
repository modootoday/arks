//! The git config file syntax, as stock git's `config.c` parses it, for the few keys this
//! crate reads while opening a repository (`core.repositoryformatversion`, `core.bare`,
//! `core.worktree`, `extensions.*`). The full reader is `arks-config`, which sits above
//! this crate in the crate graph and cannot be used here; this module follows the same
//! grammar (git-config(1) "SYNTAX"; config.c `git_parse_source`, `get_base_var`,
//! `get_value`, `parse_value`): section headers with optional quoted subsections, keys
//! that may follow a header on the same line, `#` and `;` comments, double quotes, the
//! escapes `\\`, `\"`, `\n`, `\t`, `\b`, and a backslash before a newline continuing the
//! value. A value outside quotes keeps one space for each white-space character between
//! words and drops leading and trailing white space.
//!
//! The text is bytes, as git reads it: a value that is not UTF-8 is decoded lossily in
//! `value` and does not hide the other keys; `raw` keeps its bytes for a value that names
//! a path (`core.worktree`), which git uses unchanged. A UTF-8 byte order mark at the start is skipped (a
//! partial one is a bad line 1). White space is git's `isspace` (`sane_ctype`): space,
//! tab, LF and CR; a form feed or a vertical tab is an ordinary byte.

/// One `key = value` line. `section` and `key` are lowercase; `subsection` keeps its case;
/// `value` is `None` for a key with no `=`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub section: String,
    pub subsection: Option<String>,
    pub key: String,
    pub value: Option<String>,
    /// The value's bytes, before any decoding.
    pub raw: Option<Vec<u8>>,
    /// 1-based line of the key.
    pub line: usize,
}

/// git's `isspace` (`sane_ctype` `GIT_SPACE`): space, tab, LF and CR only.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

/// Parse a config file's bytes. `Err(n)` is the line git names in
/// `bad config line <n> in file <path>`.
pub(crate) fn parse(text: &[u8]) -> Result<Vec<Entry>, usize> {
    const BOM: &[u8] = b"\xef\xbb\xbf";
    let mut p = Parser {
        bytes: text,
        pos: if text.starts_with(BOM) { BOM.len() } else { 0 },
        line: 1,
        last_line: 1,
        eof: false,
    };
    let mut entries = Vec::new();
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    let mut comment = false;
    loop {
        let c = p.next();
        if p.eof {
            return Ok(entries);
        }
        if c == b'\n' {
            comment = false;
            continue;
        }
        if comment || is_space(c) {
            continue;
        }
        if c == b'#' || c == b';' {
            comment = true;
            continue;
        }
        if c == b'[' {
            let (name, sub) = p.base_var()?;
            section = name;
            subsection = sub;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            return Err(p.last_line);
        }
        let line = p.line;
        let (key, raw) = p.key_value(c)?;
        entries.push(Entry {
            section: section.clone(),
            subsection: subsection.clone(),
            key,
            value: raw
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned()),
            raw,
            line,
        });
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// Line of the next byte to read.
    line: usize,
    /// Line of the byte read last (a newline belongs to the line it ends).
    last_line: usize,
    eof: bool,
}

impl Parser<'_> {
    /// `get_next_char`: `\r\n` reads as `\n`; the end of the text reads as `\n` once.
    fn next(&mut self) -> u8 {
        self.last_line = self.line;
        let Some(&c) = self.bytes.get(self.pos) else {
            self.eof = true;
            return b'\n';
        };
        self.pos += 1;
        let c = if c == b'\r' && self.bytes.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
            b'\n'
        } else {
            c
        };
        if c == b'\n' {
            self.line += 1;
        }
        c
    }

    /// `get_base_var`, after `[`: the section name (lowercased) and an optional quoted
    /// subsection.
    fn base_var(&mut self) -> Result<(String, Option<String>), usize> {
        let mut name = String::new();
        loop {
            let c = self.next();
            if self.eof || c == b'\n' {
                return Err(self.last_line);
            }
            if c == b']' {
                return Ok((name, None));
            }
            if is_space(c) {
                return self.extended_base_var(name);
            }
            if !c.is_ascii_alphanumeric() && c != b'-' && c != b'.' {
                return Err(self.last_line);
            }
            name.push(c.to_ascii_lowercase() as char);
        }
    }

    /// `get_extended_base_var`: `"subsection"]`, with `\` taking the next byte as is.
    fn extended_base_var(&mut self, name: String) -> Result<(String, Option<String>), usize> {
        let mut c = self.next();
        while c == b' ' || c == b'\t' {
            c = self.next();
        }
        if c != b'"' {
            return Err(self.last_line);
        }
        let mut sub = Vec::new();
        loop {
            let mut c = self.next();
            if self.eof || c == b'\n' {
                return Err(self.last_line);
            }
            if c == b'"' {
                break;
            }
            if c == b'\\' {
                c = self.next();
                if self.eof || c == b'\n' {
                    return Err(self.last_line);
                }
            }
            sub.push(c);
        }
        if self.next() != b']' {
            return Err(self.last_line);
        }
        Ok((name, Some(String::from_utf8_lossy(&sub).into_owned())))
    }

    /// `get_value`: the rest of the key name, then nothing (no value) or `=` and a value.
    fn key_value(&mut self, first: u8) -> Result<(String, Option<Vec<u8>>), usize> {
        let mut key = String::from(first.to_ascii_lowercase() as char);
        let mut c;
        loop {
            c = self.next();
            if self.eof || !(c.is_ascii_alphanumeric() || c == b'-') {
                break;
            }
            key.push(c.to_ascii_lowercase() as char);
        }
        while c == b' ' || c == b'\t' {
            c = self.next();
        }
        if c == b'\n' {
            return Ok((key, None));
        }
        if c != b'=' {
            return Err(self.last_line);
        }
        let value = self.value()?;
        Ok((key, Some(value)))
    }

    /// `parse_value`.
    fn value(&mut self) -> Result<Vec<u8>, usize> {
        let (mut quote, mut comment, mut space) = (false, false, 0usize);
        let mut out = Vec::new();
        loop {
            let c = self.next();
            if c == b'\n' {
                if quote {
                    return Err(self.last_line);
                }
                return Ok(out);
            }
            if comment {
                continue;
            }
            if is_space(c) && !quote {
                if !out.is_empty() {
                    space += 1;
                }
                continue;
            }
            if !quote && (c == b';' || c == b'#') {
                comment = true;
                continue;
            }
            out.extend(std::iter::repeat_n(b' ', space));
            space = 0;
            if c == b'\\' {
                let e = self.next();
                let lit = match e {
                    b'\n' => continue,
                    b't' => b'\t',
                    b'b' => 0x08,
                    b'n' => b'\n',
                    b'\\' | b'"' => e,
                    _ => return Err(self.last_line),
                };
                out.push(lit);
                continue;
            }
            if c == b'"' {
                quote = !quote;
                continue;
            }
            out.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core(text: &str, key: &str) -> Result<Option<Option<String>>, usize> {
        Ok(parse(text.as_bytes())?
            .into_iter()
            .rfind(|e| e.section == "core" && e.subsection.is_none() && e.key == key)
            .map(|e| e.value))
    }

    /// Readings stock git 2.43.0 gives for the same text (measured, host, advisory, with
    /// `rev-parse --show-toplevel` over `core.worktree`).
    #[test]
    fn values_read_as_git_reads_them() {
        let v = |t: &str| core(t, "worktree").unwrap().unwrap().unwrap();
        assert_eq!(v("[core]\n\tworktree = ../w\\\\x\n"), "../w\\x");
        assert_eq!(v("[core]\n\tworktree = \"../w y\"\n"), "../w y");
        assert_eq!(v("[core]\n\tworktree = ../w  y\n"), "../w  y");
        assert_eq!(v("[core]\n\tworktree = ../w y   \n"), "../w y");
        assert_eq!(v("[core]\n\tworktree = ../w # comment\n"), "../w");
        assert_eq!(v("[core]\n\tworktree = ../w ; comment\n"), "../w");
        assert_eq!(v("[core]\n\tworktree = ../w#x\n"), "../w");
        assert_eq!(v("[core]\n\tworktree = \"../w#x\"\n"), "../w#x");
        assert_eq!(v("[core]\n\tworktree = ../\"w\" y\n"), "../w y");
        assert_eq!(v("[core]\n\tworktree = ../w\\\nx\n"), "../wx");
        assert_eq!(v("[core]\n\tworktree = ../w\\tt\n"), "../w\tt");
        assert_eq!(v("[core]\n\tworktree = \"../w\\\"q\"\n"), "../w\"q");
        assert_eq!(v("[core]\r\n\tWorkTree=../w\r\n"), "../w");
        assert_eq!(v("[core] worktree = ../w"), "../w");
        assert_eq!(v("[Core]\n\tworktree = a\n\tworktree = ../w\n"), "../w");
        assert_eq!(core("[core]\n\tbare\n", "bare").unwrap(), Some(None));
        assert_eq!(core("[core \"x\"]\n\tbare = true\n", "bare").unwrap(), None);
    }

    #[test]
    fn bad_lines_are_numbered_as_git_numbers_them() {
        assert_eq!(parse(b"[core]\n\tx = 1\n\tworktree = ../w\\q\n"), Err(3));
        assert_eq!(parse(b"[core]\n\tx = 1\n\tworktree = \"../w\n"), Err(3));
        assert_eq!(parse(b"[core]\n\tx = 1\n\tworktree = \"../w"), Err(3));
        assert_eq!(parse(b"[core\n"), Err(1));
        assert_eq!(parse(b"[core]\n\t1x = 2\n"), Err(2));
        assert_eq!(parse(b"[core]\n\tx y = 2\n"), Err(2));
    }

    /// Stock git 2.43.0 (measured, host, advisory): a BOM is skipped, a partial one is
    /// line 1; a form feed is not white space (bad line 2) and a vertical tab stays in
    /// the value (`bad boolean config value '\vtrue'`).
    #[test]
    fn bom_and_white_space_are_read_as_git_reads_them() {
        let bare = |t: &[u8]| {
            parse(t).map(|es| {
                es.into_iter()
                    .find(|e| e.key == "bare")
                    .and_then(|e| e.value)
            })
        };
        assert_eq!(
            bare(b"\xef\xbb\xbf[core]\n\tbare = false\n"),
            Ok(Some("false".into()))
        );
        assert_eq!(bare(b"\xef\xbb[core]\n\tbare = false\n"), Err(1));
        assert_eq!(bare(b"\xef[core]\n"), Err(1));
        assert_eq!(bare(b"[core]\n\xef\xbb\xbf\tbare = false\n"), Err(2));
        assert_eq!(bare(b"[core]\n\x0c\tbare = false\n"), Err(2));
        assert_eq!(
            bare(b"[core]\n\tbare =\x0btrue\n"),
            Ok(Some("\x0btrue".into()))
        );
        assert_eq!(
            bare(b"[core]\n\tbare = true\x0c\n"),
            Ok(Some("true\x0c".into()))
        );
        assert_eq!(
            bare(b"[core]\r\n\tbare = true\r\n"),
            Ok(Some("true".into()))
        );
    }

    /// A value that is not UTF-8 is decoded lossily; the keys around it still count.
    #[test]
    fn a_value_that_is_not_utf8_keeps_the_other_keys() {
        let es = parse(b"[core]\n\tbare = false\n[user]\n\tname = \xff\n").unwrap();
        assert_eq!(es[0].value.as_deref(), Some("false"));
        assert_eq!(es[1].value.as_deref(), Some("\u{fffd}"));
        assert_eq!(es[1].raw.as_deref(), Some(&b"\xff"[..]));
    }
}
