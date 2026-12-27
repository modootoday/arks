//! The file names in the header of a patch.
//!
//! A name with a quote mark, a backslash or a control character stands in double quotes with
//! escapes, and with `core.quotePath` also one with bytes above 0x7f:
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corequotePath>,
//! <https://git-scm.com/docs/diff-format>. `-p<n>` and `--directory`:
//! <https://git-scm.com/docs/git-apply>. What the pages leave open was measured with
//! git 2.43.0 and 2.56.1.

/// What becomes of a name in a patch: `-p<n>` and `--directory`.
#[derive(Debug, Clone, Copy)]
pub struct NameRules<'a> {
    /// Leading directories that are taken off.
    pub strip: usize,
    /// The directory that is put in front afterwards.
    pub directory: Option<&'a str>,
}

impl Default for NameRules<'_> {
    fn default() -> Self {
        Self {
            strip: 1,
            directory: None,
        }
    }
}

/// The name on a `--- ` or `+++ ` line.
pub(crate) enum Side {
    /// `/dev/null`: there is no such file on this side.
    Null,
    Name(String),
    /// It has fewer directories than are to be taken off.
    TooShort,
}

impl NameRules<'_> {
    pub(crate) fn side(&self, raw: &[u8]) -> Side {
        let name = match quoted(raw) {
            Some((name, _)) => name,
            None => {
                let text = String::from_utf8_lossy(raw);
                // A tab ends the name: a time, or nothing, comes behind it.
                let name = match text.split_once('\t') {
                    Some((name, _)) => name,
                    None => text.strip_suffix('\r').unwrap_or(&text),
                };
                if name.trim_end() == "/dev/null" {
                    return Side::Null;
                }
                name.to_string()
            }
        };
        match self.strip {
            // With `-p1` such a name has no `a/`, but git takes it only without `--directory`.
            1 if !name.contains('/') && self.directory.is_none_or(str::is_empty) => {
                Side::Name(name)
            }
            n => self.without(&name, n).map_or(Side::TooShort, Side::Name),
        }
    }

    /// The name on a `rename` or `copy` line. It has no `a/` or `b/`, so it loses one directory
    /// less.
    pub(crate) fn moved(&self, raw: &[u8]) -> Option<String> {
        let name = match quoted(raw) {
            Some((name, _)) => name,
            None => String::from_utf8_lossy(raw.strip_suffix(b"\r").unwrap_or(raw)).into_owned(),
        };
        self.without(&name, self.strip.saturating_sub(1))
    }

    /// The name on a `diff --git ` line, if both sides have the same one. Without quotes only
    /// that tells where the first name ends.
    pub(crate) fn header(&self, raw: &[u8]) -> Option<String> {
        let same = |a: &str, b: &str| {
            let name = self.without(a, self.strip)?;
            (self.without(b, self.strip).as_ref() == Some(&name)).then_some(name)
        };
        if raw.starts_with(b"\"") {
            let (old, rest) = quoted(raw)?;
            let (new, _) = quoted(rest.trim_ascii_start())?;
            return same(&old, &new);
        }
        let mut blanks = (0..raw.len()).filter(|&at| raw[at] == b' ');
        blanks.find_map(|at| {
            let old = String::from_utf8_lossy(&raw[..at]);
            let new = &raw[at + 1..];
            let new = quoted(new).map(|(name, _)| name);
            same(
                &old,
                &new.unwrap_or_else(|| String::from_utf8_lossy(&raw[at + 1..]).into()),
            )
        })
    }

    /// `name` without its first `count` directories, below `directory`.
    fn without(&self, name: &str, count: usize) -> Option<String> {
        let mut rest = name;
        for _ in 0..count {
            rest = rest.split_once('/')?.1;
        }
        Some(self.below(rest))
    }

    fn below(&self, name: &str) -> String {
        match self.directory.map(|dir| dir.trim_end_matches('/')) {
            Some(dir) if !dir.is_empty() => format!("{dir}/{name}"),
            _ => name.to_string(),
        }
    }
}

/// The name in double quotes that `raw` begins with, and what is behind it. With an escape that
/// does not exist, or without the closing quote, it is no quoted name.
///
/// A name that is not UTF-8 stays as it is written.
fn quoted(raw: &[u8]) -> Option<(String, &[u8])> {
    let text = raw.strip_prefix(b"\"")?;
    let mut name = Vec::new();
    let mut at = 0;
    loop {
        let byte = *text.get(at)?;
        at += 1;
        match byte {
            b'"' => break,
            b'\\' => {
                let escape = *text.get(at)?;
                at += 1;
                name.push(match escape {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => escape,
                    b'0'..=b'3' => {
                        let low = text.get(at..at + 2)?;
                        if !low.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                            return None;
                        }
                        at += 2;
                        (escape - b'0') << 6 | (low[0] - b'0') << 3 | (low[1] - b'0')
                    }
                    _ => return None,
                });
            }
            byte => name.push(byte),
        }
    }
    // No file name goes on behind a zero byte.
    if let Some(end) = name.iter().position(|byte| *byte == 0) {
        name.truncate(end);
    }
    let name = String::from_utf8(name)
        .unwrap_or_else(|_| String::from_utf8_lossy(&text[..at - 1]).into_owned());
    Some((name, &text[at..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(raw: &str) -> Option<String> {
        quoted(raw.as_bytes()).map(|(name, _)| name)
    }

    #[test]
    fn escapes_of_a_quoted_name() {
        let all = r#""\a\b\t\n\v\f\r\"\\\303\251z" 2026"#;
        let (text, rest) = quoted(all.as_bytes()).unwrap();
        assert_eq!(text, "\x07\x08\t\n\x0b\x0c\r\"\\\u{e9}z");
        assert_eq!(rest, b" 2026");
        for wrong in [
            r#""\q""#,
            r#""\8""#,
            r#""\40""#,
            r#""\400""#,
            r#""\"#,
            r#""x"#,
            "x",
        ] {
            assert_eq!(name(wrong), None, "{wrong}");
        }
        assert_eq!(name(r#""a\000b""#).as_deref(), Some("a"));
        assert_eq!(name(r#""a\377""#).as_deref(), Some(r"a\377"));
    }

    #[test]
    fn where_a_name_ends() {
        let side = |raw: &str| match NameRules::default().side(raw.as_bytes()) {
            Side::Name(name) => name,
            Side::Null => "null".into(),
            Side::TooShort => "too short".into(),
        };
        assert_eq!(side("a/e "), "e ");
        assert_eq!(side("a/e \t2026-01-01"), "e ");
        assert_eq!(side("a/a b\r"), "a b");
        assert_eq!(side("\"a/a\\tb\" 2026\r"), "a\tb");
        assert_eq!(side("/dev/null\t1970-01-01"), "null");
        let deep = NameRules {
            strip: 2,
            directory: Some("d/"),
        };
        assert_eq!(deep.moved(b"x/a b\r").as_deref(), Some("d/a b"));
        assert_eq!(deep.moved(b"plain"), None);
        assert!(matches!(deep.side(b"a/x"), Side::TooShort));
        let empty = NameRules {
            strip: 1,
            directory: Some(""),
        };
        assert!(matches!(empty.side(b"a/x"), Side::Name(name) if name == "x"));
        assert!(matches!(empty.side(b"x"), Side::Name(name) if name == "x"));
    }

    #[test]
    fn the_name_both_sides_of_the_header_have() {
        let header = |raw: &str| NameRules::default().header(raw.as_bytes());
        let is = |raw: &str, name: &str| assert_eq!(header(raw).as_deref(), Some(name), "{raw}");
        is("a/x b/x", "x");
        is("a/x b/y b/x b/y", "x b/y");
        is("a/e  b/e ", "e ");
        is(r#""a/\303\251" "b/\303\251""#, "\u{e9}");
        is("a/\u{e9} \"b/\\303\\251\"", "\u{e9}");
        for raw in [
            "a/x b/y",
            "x x",
            r#""a/x" b/x"#,
            r#""a/x" "b/x"#,
            r#""a/\q" "b/\q""#,
        ] {
            assert_eq!(header(raw), None, "{raw}");
        }
    }
}
