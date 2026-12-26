//! The whitespace errors of `core.whitespace` and of the attribute `whitespace`: which lines
//! have one, and what a line is without it.
//!
//! Cite: <https://git-scm.com/docs/git-config> (`core.whitespace`) and
//! <https://git-scm.com/docs/gitattributes> (`whitespace`). What the documents leave open was
//! measured with git 2.43.0 and 2.56.1.

use crate::cmd::attr::AttrValue;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WhitespaceRules {
    blank_at_eol: bool,
    space_before_tab: bool,
    indent_with_non_tab: bool,
    tab_in_indent: bool,
    pub(crate) blank_at_eof: bool,
    pub(crate) cr_at_eol: bool,
    tab_width: usize,
}

impl Default for WhitespaceRules {
    fn default() -> Self {
        Self {
            blank_at_eol: true,
            space_before_tab: true,
            indent_with_non_tab: false,
            tab_in_indent: false,
            blank_at_eof: true,
            cr_at_eol: false,
            tab_width: 8,
        }
    }
}

/// What the rules say of one line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Judged {
    pub(crate) is_error: bool,
    /// The line without its errors.
    pub(crate) fixed: Vec<u8>,
}

impl WhitespaceRules {
    pub(crate) fn from_config(config: &ConfigSet) -> CliResult<Self> {
        match last_value(config, "core.whitespace")? {
            Some(words) => Self::from_words(&words),
            None => Ok(Self::default()),
        }
    }

    /// The rules for a path with this value of the attribute `whitespace`. Words in the
    /// attribute start from the defaults, not from the setting.
    pub(crate) fn with_attribute(self, value: Option<&AttrValue>) -> CliResult<Self> {
        let all = |on| Self {
            blank_at_eol: on,
            space_before_tab: on,
            indent_with_non_tab: on,
            tab_in_indent: false,
            blank_at_eof: on,
            cr_at_eol: false,
            tab_width: self.tab_width,
        };
        match value {
            None | Some(AttrValue::Unspecified) => Ok(self),
            Some(AttrValue::Set) => Ok(all(true)),
            Some(AttrValue::Unset) => Ok(all(false)),
            Some(AttrValue::Value(words)) => Self::from_words(words),
        }
    }

    /// A list such as `-blank-at-eol,tabwidth=4`. The start of a name is enough, and a word
    /// that names nothing is passed over.
    fn from_words(words: &str) -> CliResult<Self> {
        let mut rules = Self::default();
        for word in words.split([',', ' ', '\t', '\n', '\r']) {
            let (on, name) = match word.strip_prefix('-') {
                Some(name) => (false, name),
                None => (true, word),
            };
            if name.is_empty() {
                continue;
            }
            if let Some(width) = name.strip_prefix("tabwidth=") {
                if let Ok(width @ 1..=63) = width.parse() {
                    rules.tab_width = width;
                }
            } else if "trailing-space".starts_with(name) {
                rules.blank_at_eol = on;
                rules.blank_at_eof = on;
            } else if "space-before-tab".starts_with(name) {
                rules.space_before_tab = on;
            } else if "indent-with-non-tab".starts_with(name) {
                rules.indent_with_non_tab = on;
            } else if "cr-at-eol".starts_with(name) {
                rules.cr_at_eol = on;
            } else if "blank-at-eol".starts_with(name) {
                rules.blank_at_eol = on;
            } else if "blank-at-eof".starts_with(name) {
                rules.blank_at_eof = on;
            } else if "tab-in-indent".starts_with(name) {
                rules.tab_in_indent = on;
            }
        }
        if rules.tab_in_indent && rules.indent_with_non_tab {
            let both = "cannot enforce both tab-in-indent and indent-with-non-tab";
            return Err(CliError::fatal(both));
        }
        Ok(rules)
    }

    /// `line` is a whole line, with its line end where it has one.
    pub(crate) fn judge(&self, line: &[u8]) -> Judged {
        let mut body = line.strip_suffix(b"\n").unwrap_or(line);
        if self.cr_at_eol {
            body = body.strip_suffix(b"\r").unwrap_or(body);
        }
        let text = if self.blank_at_eol {
            let last = body.iter().rposition(|&b| !is_blank(b));
            &body[..last.map_or(0, |last| last + 1)]
        } else {
            body
        };
        let start = text.iter().position(|b| !matches!(b, b' ' | b'\t'));
        let (indent, words) = text.split_at(start.unwrap_or(text.len()));
        let is_wide = |spaces: &[u8]| spaces.len() >= self.tab_width;
        let mut runs = indent.split(|&b| b == b'\t');

        let has_space_before_tab =
            self.space_before_tab && indent.windows(2).any(|pair| pair == b" \t");
        let ends_in_spaces =
            self.indent_with_non_tab && runs.clone().next_back().is_some_and(is_wide);
        // Git names a tab only when no space stands before it.
        let has_tab = self.tab_in_indent && !has_space_before_tab && indent.contains(&b'\t');

        let mut fixed = Vec::with_capacity(line.len());
        if has_space_before_tab || (self.indent_with_non_tab && runs.any(is_wide)) {
            self.write_with_tabs(indent, &mut fixed);
        } else if has_tab {
            self.write_with_spaces(indent, &mut fixed);
        } else {
            fixed.extend_from_slice(indent);
        }
        fixed.extend_from_slice(words);
        fixed.extend_from_slice(&line[body.len()..]);
        Judged {
            is_error: text.len() < body.len() || has_space_before_tab || ends_in_spaces || has_tab,
            fixed,
        }
    }

    fn write_with_tabs(&self, indent: &[u8], fixed: &mut Vec<u8>) {
        let last_tab = indent.iter().rposition(|&b| b == b'\t');
        let (tabbed, spaces) = indent.split_at(last_tab.map_or(0, |at| at + 1));
        for run in tabbed.split_inclusive(|&b| b == b'\t') {
            let tabs = (run.len() - 1) / self.tab_width + 1;
            fixed.extend(std::iter::repeat_n(b'\t', tabs));
        }
        let tabs = if self.indent_with_non_tab {
            spaces.len() / self.tab_width
        } else {
            0
        };
        fixed.extend(std::iter::repeat_n(b'\t', tabs));
        fixed.extend_from_slice(&spaces[tabs * self.tab_width..]);
    }

    fn write_with_spaces(&self, indent: &[u8], fixed: &mut Vec<u8>) {
        let mut column = 0;
        for &b in indent {
            column += match b {
                b'\t' => self.tab_width - column % self.tab_width,
                _ => 1,
            };
        }
        fixed.extend(std::iter::repeat_n(b' ', column));
    }
}

/// A form feed and a vertical tab are text, also at the end of a line.
pub(crate) fn is_blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// The value of `key` that counts, which is the last one. It is an error if that one is only a
/// key.
pub(crate) fn last_value(config: &ConfigSet, key: &str) -> CliResult<Option<String>> {
    let Some(entry) = config.entries().iter().rfind(|entry| entry.key == key) else {
        return Ok(None);
    };
    if let Some(value) = &entry.value {
        return Ok(Some(value.clone()));
    }
    let place = match &entry.shown {
        Some(file) => format!("bad config variable '{key}' in file '{file}'"),
        None => format!("unable to parse '{key}' from command-line config"),
    };
    let error = format!("error: missing value for '{key}'\nfatal: {place}");
    Err(CliError::Exit(128, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(words: &str) -> WhitespaceRules {
        WhitespaceRules::from_words(words).expect(words)
    }

    /// Each line with its rules, whether git 2.43.0 and 2.56.1 name an error in it, and what
    /// `git apply --whitespace=fix` leaves of it.
    #[test]
    fn lines_are_judged_as_git_does() {
        let table = [
            ("", "q", false, "q"),
            ("", "q \t", true, "q"),
            ("", "q\r", true, "q"),
            ("", "q\x0c", false, "q\x0c"),
            ("", "q\x0b", false, "q\x0b"),
            ("", "q\x0c ", true, "q\x0c"),
            ("", " \x0c\tq", false, " \x0c\tq"),
            ("", " \tq", true, "\tq"),
            ("", "        \tq", true, "\t\tq"),
            ("", "\t q", false, "\t q"),
            ("", "        q", false, "        q"),
            ("-blank-at-eol", "q ", false, "q "),
            ("-blank-at-eol", " \tq ", true, "\tq "),
            ("trailing,-trail", "q ", false, "q "),
            ("cr-at-eol", "q\r", false, "q\r"),
            ("cr-at-eol", "q \r", true, "q\r"),
            ("-space-before-tab", " \tq", false, " \tq"),
            ("indent-with-non-tab", "        q", true, "\tq"),
            ("indent-with-non-tab", "         q", true, "\t q"),
            ("indent-with-non-tab,-space", "        \tq", false, "\t\tq"),
            ("indent-with-non-tab,tabwidth=4", "        q", true, "\t\tq"),
            ("indent-with-non-tab,tabwidth=64", "        q", true, "\tq"),
            ("tab-in-indent", "\tq", true, "        q"),
            ("tab-in-indent", "\t q", true, "         q"),
            ("tab-in-indent", " \tq", true, "\tq"),
            ("tab-in-indent,-space", " \tq", true, "        q"),
            ("bogus", "q ", true, "q"),
        ];
        for (words, line, is_error, fixed) in table {
            for end in ["", "\n"] {
                let judged = rules(words).judge(format!("{line}{end}").as_bytes());
                let expected = Judged {
                    is_error,
                    fixed: format!("{fixed}{end}").into_bytes(),
                };
                assert_eq!(judged, expected, "{words:?} {line:?} {end:?}");
            }
        }
    }

    #[test]
    fn the_attribute_goes_before_the_setting() {
        let setting = rules("-trailing-space,tabwidth=2");
        let of = |value: Option<AttrValue>| setting.with_attribute(value.as_ref()).expect("rules");
        assert!(!of(None).judge(b"q ").is_error);
        assert!(of(Some(AttrValue::Set)).judge(b"  q").is_error);
        assert!(!of(Some(AttrValue::Unset)).judge(b" \tq ").is_error);
        let words = AttrValue::Value("cr-at-eol".into());
        assert!(of(Some(words)).judge(b"q ").is_error);
    }

    #[test]
    fn two_rules_exclude_each_other() {
        assert!(WhitespaceRules::from_words("indent-with-non-tab,tab-in-indent").is_err());
    }
}
