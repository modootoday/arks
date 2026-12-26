//! The keys of a configuration file by their full names. [`crate::Entries`] reads the text.

use crate::text::{Entries, Entry};
use std::fmt;

/// One `key = value` occurrence; `key` is normalized to `section[.subsection].name`
/// with section and name lowercased and subsection kept case-sensitive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub key: String,
    /// `None` for a bare `name` line (boolean true per git-config).
    pub value: Option<String>,
    /// The line of the key, counted from 1.
    pub line: usize,
}

impl From<Entry> for RawEntry {
    fn from(entry: Entry) -> Self {
        let Entry {
            section,
            subsection,
            key,
            value,
            line,
        } = entry;
        Self {
            key: match subsection {
                _ if section.is_empty() => key,
                Some(subsection) => format!("{section}.{subsection}.{key}"),
                None => format!("{section}.{key}"),
            },
            value: value.map(|v| String::from_utf8_lossy(&v).into_owned()),
            line,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad config line {}", self.line)
    }
}

impl std::error::Error for ParseError {}

/// Parse one config file body. A key before the first section is left out, as git does.
pub fn parse_config_text(text: &str) -> Result<Vec<RawEntry>, ParseError> {
    parse_config_bytes(text.as_bytes())
}

/// [`parse_config_text`] for the bytes of a file. What is not UTF-8 is replaced.
pub(crate) fn parse_config_bytes(text: &[u8]) -> Result<Vec<RawEntry>, ParseError> {
    let mut out = Vec::new();
    for entry in Entries::new(text) {
        let entry = entry.map_err(|line| ParseError { line })?;
        if !entry.section.is_empty() {
            out.push(RawEntry::from(entry));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kv(text: &str) -> Vec<(String, Option<String>)> {
        parse_config_text(text)
            .unwrap()
            .into_iter()
            .map(|e| (e.key, e.value))
            .collect()
    }

    #[test]
    fn sections_subsections_and_case() {
        let got = kv("[User]\n\tName = A B\n[remote \"Origin\"]\n url = x # c\n[a.B]\nk\n");
        assert_eq!(
            got,
            vec![
                ("user.name".into(), Some("A B".into())),
                ("remote.Origin.url".into(), Some("x".into())),
                ("a.b.k".into(), None),
            ]
        );
    }

    #[test]
    fn quotes_escapes_continuation() {
        let got = kv("[s]\nv = \"  a;b \" c\\tq\nw = one \\\n two\n");
        assert_eq!(got[0].1.as_deref(), Some("  a;b  c\tq"));
        assert_eq!(got[1].1.as_deref(), Some("one  two"));
    }

    #[test]
    fn errors_are_reported() {
        for (text, line) in [
            ("[s]\nv = \"open\n", 2),
            ("[s]\nv = 1\n%\n", 3),
            ("[s\n", 1),
        ] {
            assert_eq!(
                parse_config_text(text),
                Err(ParseError { line }),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_key_before_the_first_section_is_left_out() {
        assert_eq!(kv("k = v\n[s]\nw\n"), vec![("s.w".into(), None)]);
    }
}
