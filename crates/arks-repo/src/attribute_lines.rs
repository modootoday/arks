//! The lines of an attributes file, and what several files say about a path.
//!
//! Primary: <https://git-scm.com/docs/gitattributes>. The documentation does not say what
//! happens to a line that is not allowed; that is measured with git 2.43.0 and 2.56.1.

use crate::wildmatch;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

/// One attribute state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrValue {
    Set,
    Unset,
    Unspecified,
    Value(String),
}

impl AttrValue {
    pub fn display(&self) -> &str {
        match self {
            Self::Set => "set",
            Self::Unset => "unset",
            Self::Unspecified => "unspecified",
            Self::Value(v) => v,
        }
    }
}

type Assigns = Vec<(String, AttrValue)>;

struct Line {
    pattern: String,
    assigns: Assigns,
}

/// Git passes over a line of this many bytes.
const TOO_LONG: usize = 2048;

/// White space between the words of a line: no form feed and no vertical tab.
const BLANK: [char; 4] = [' ', '\t', '\r', '\n'];

/// The rules of one attributes file.
#[derive(Default)]
pub struct AttributeLines {
    /// Directory (from the top of the work tree, `""` = top) the patterns are relative to.
    base: String,
    lines: Vec<Line>,
    macros: BTreeMap<String, Assigns>,
    names: Vec<String>,
}

impl AttributeLines {
    /// Read `text`, the attributes file of the directory `base`. `source` is its name in a
    /// message. `[attr]` lines count only with `macros_ok`; such a file is at the top.
    pub fn read(text: &str, base: &str, source: &str, macros_ok: bool) -> Self {
        let mut file = Self {
            base: base.to_string(),
            ..Self::default()
        };
        for (at, raw) in text.split('\n').enumerate() {
            let number = at + 1;
            let line = raw.trim_start_matches(BLANK);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if raw.len() >= TOO_LONG {
                say_once(format!(
                    "warning: ignoring overly long attributes line {number}"
                ));
                continue;
            }
            if let Err(problem) = file.add(line, macros_ok) {
                say_once(match problem {
                    Problem::Name(name) => {
                        format!("{name} is not a valid attribute name: {source}:{number}")
                    }
                    Problem::Macro(line) => format!("{line} not allowed: {source}:{number}"),
                    Problem::Negative => "warning: Negative patterns are ignored in git \
                         attributes\nUse '\\!' for literal leading exclamation."
                        .to_string(),
                });
            }
        }
        file
    }

    fn add(&mut self, line: &str, macros_ok: bool) -> Result<(), Problem> {
        let quoted = unquoted(line);
        let is_quoted = quoted.is_some();
        let (first, rest) = quoted.unwrap_or_else(|| {
            let end = line.find(BLANK).unwrap_or(line.len());
            (line[..end].to_string(), &line[end..])
        });
        // `[attr]` alone is a pattern: one of the letters `a`, `t` and `r`.
        let macro_name = first.strip_prefix("[attr]").filter(|name| !name.is_empty());
        if let Some(name) = macro_name {
            if !macros_ok {
                let shown = if is_quoted { &first } else { line };
                return Err(Problem::Macro(shown.trim_end_matches('\r').to_string()));
            }
            if !is_attribute_name(name) {
                return Err(Problem::Name(name.to_string()));
            }
        }
        let words = rest.split(BLANK).filter(|word| !word.is_empty());
        let assigns: Assigns = words.map(assign).collect::<Result<_, _>>()?;
        let names = assigns.iter().map(|(name, _)| name.as_str());
        for name in macro_name.into_iter().chain(names) {
            if !self.names.iter().any(|known| known == name) {
                self.names.push(name.to_string());
            }
        }
        match macro_name {
            Some(name) => {
                self.macros.insert(name.to_string(), assigns);
            }
            None if first.starts_with('!') => return Err(Problem::Negative),
            None => self.lines.push(Line {
                pattern: first,
                assigns,
            }),
        }
        Ok(())
    }

    /// The names of macros and attributes in the order of the file.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The state of every attribute that `files` name for `rel`, macros included. The last file
    /// comes first, and in a file the last line; within a line, the last word.
    pub fn states(
        files: &[&Self],
        rel: &str,
        is_directory: bool,
        ignore_case: bool,
    ) -> BTreeMap<String, AttrValue> {
        let mut out = BTreeMap::new();
        for file in files.iter().rev() {
            let Some(sub) = file.below(rel) else { continue };
            for line in file.lines.iter().rev() {
                if matches(&line.pattern, sub, is_directory, ignore_case) {
                    fill(&mut out, &line.assigns, files);
                }
            }
        }
        out
    }

    /// `rel` from the directory of this file.
    fn below<'a>(&self, rel: &'a str) -> Option<&'a str> {
        if self.base.is_empty() {
            return Some(rel);
        }
        rel.strip_prefix(&self.base)?.strip_prefix('/')
    }
}

enum Problem {
    Name(String),
    Macro(String),
    Negative,
}

/// The text of an attributes file on disk, without a byte order mark.
pub fn read_attribute_file(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(match text.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_string(),
        None => text,
    })
}

/// Give the attributes of `assigns` that have no state yet theirs. A macro that is set brings
/// its own list along, in which there can be other macros.
fn fill(
    out: &mut BTreeMap<String, AttrValue>,
    assigns: &[(String, AttrValue)],
    files: &[&AttributeLines],
) {
    for (name, value) in assigns.iter().rev() {
        if out.contains_key(name) {
            continue;
        }
        out.insert(name.clone(), value.clone());
        if *value != AttrValue::Set {
            continue;
        }
        let own = files.iter().rev().find_map(|file| file.macros.get(name));
        if let Some(own) = own {
            fill(out, own, files);
        } else if name == "binary" {
            for name in ["diff", "merge", "text"] {
                out.entry(name.to_string()).or_insert(AttrValue::Unset);
            }
        }
    }
}

fn matches(pattern: &str, sub: &str, is_directory: bool, ignore_case: bool) -> bool {
    // `name/` is for directories, and is found at any depth as `name` is.
    let pattern = match pattern.strip_suffix('/') {
        Some(_) if !is_directory => return false,
        Some(pattern) => pattern,
        None => pattern,
    };
    let (pattern, name) = if pattern.contains('/') {
        (pattern.strip_prefix('/').unwrap_or(pattern), sub)
    } else {
        (pattern, sub.rsplit('/').next().unwrap_or(sub))
    };
    if ignore_case {
        let [pattern, name] = [pattern, name].map(str::to_ascii_lowercase);
        return wildmatch(pattern.as_bytes(), name.as_bytes());
    }
    wildmatch(pattern.as_bytes(), name.as_bytes())
}

fn assign(word: &str) -> Result<(String, AttrValue), Problem> {
    let (state, rest) = match word.as_bytes()[0] {
        b'-' => (Some(AttrValue::Unset), &word[1..]),
        b'!' => (Some(AttrValue::Unspecified), &word[1..]),
        _ => (None, word),
    };
    let (name, value) = match rest.split_once('=') {
        Some((name, value)) => (name, AttrValue::Value(value.to_string())),
        None => (rest, AttrValue::Set),
    };
    if !is_attribute_name(name) {
        return Err(Problem::Name(name.to_string()));
    }
    Ok((name.to_string(), state.unwrap_or(value)))
}

/// Letters, digits, `-`, `.` and `_`, without `-` at the start (gitattributes(5)). Git 2.56
/// keeps the names that begin with `builtin_` for itself.
fn is_attribute_name(name: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_');
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with("builtin_")
        && name.bytes().all(allowed)
}

/// A pattern in double quotes, as C writes a string, and what stands behind it. `None` without
/// quotes, or when they are not in order: then the quote is a character of the pattern.
fn unquoted(line: &str) -> Option<(String, &str)> {
    let inner = line.strip_prefix('"')?;
    let bytes = inner.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        match *bytes.get(at)? {
            b'"' => return Some((String::from_utf8_lossy(&out).into_owned(), &inner[at + 1..])),
            b'\\' => {
                let escaped = *bytes.get(at + 1)?;
                at += 1;
                out.push(match escaped {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 0x0b,
                    b'\\' | b'"' => escaped,
                    b'0'..=b'3' => {
                        let digits = std::str::from_utf8(bytes.get(at..at + 3)?).ok()?;
                        at += 2;
                        u8::from_str_radix(digits, 8).ok()?
                    }
                    _ => return None,
                });
            }
            byte => out.push(byte),
        }
        at += 1;
    }
}

/// Write `message` to standard error the first time. The files are read again for every path.
fn say_once(message: String) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&message) {
        eprintln!("{message}");
        said.insert(message);
    }
}
