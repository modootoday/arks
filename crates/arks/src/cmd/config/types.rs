//! Config key validation, typed value conversion, expiry dates, color parsing, and value matching.

use super::bytes::to_text;
use super::err;
use super::loc::expand_tilde;
use crate::error::{CliError, CliResult};

/// Split and validate a user key (`git_config_parse_key`). Returns
/// (canonical key, section as typed, subsection, name as typed).
pub(crate) struct Key {
    pub(super) canon: String,
    pub(super) section: String,
    pub(super) sub: Option<String>,
    pub(super) name: String,
}

impl Key {
    /// The key `name` in the section `section "sub"`. The caller knows that git takes them.
    pub(crate) fn of(section: &str, sub: &str, name: &str) -> Self {
        let sub = to_text(sub.as_bytes());
        Self {
            canon: format!("{section}.{sub}.{}", name.to_ascii_lowercase()),
            section: section.into(),
            sub: Some(sub),
            name: name.into(),
        }
    }

    /// The key `name` in the section `section`.
    pub(crate) fn in_section(section: &str, name: &str) -> Self {
        Self {
            canon: format!("{section}.{}", name.to_ascii_lowercase()),
            section: section.into(),
            sub: None,
            name: name.into(),
        }
    }

    /// The key as messages name it when a value is in the way.
    pub(crate) fn lower(&self) -> &str {
        &self.canon
    }
}

pub(super) fn parse_key(key: &str) -> CliResult<Key> {
    let last = match key.rfind('.') {
        Some(i) if i > 0 => i,
        _ => {
            return Err(err(2, format!("key does not contain a section: {key}")));
        }
    };
    if last + 1 == key.len() {
        return Err(err(2, format!("key does not contain variable name: {key}")));
    }
    let first = key.find('.').unwrap_or(last);
    let section = &key[..first];
    let name = &key[last + 1..];
    let sub = (first != last).then(|| key[first + 1..last].to_string());
    let sec_ok = section
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let name_ok = name.as_bytes()[0].is_ascii_alphabetic()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let sub_ok = sub.as_deref().is_none_or(|s| !s.contains('\n'));
    if section.is_empty() || !sec_ok || !name_ok || !sub_ok {
        return Err(err(1, format!("invalid key: {key}")));
    }
    let canon = match &sub {
        Some(s) => format!(
            "{}.{s}.{}",
            section.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        ),
        None => format!(
            "{}.{}",
            section.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        ),
    };
    Ok(Key {
        canon,
        section: section.to_string(),
        sub,
        name: name.to_string(),
    })
}

/// Canonical form for lookups that do not validate (get-color slot).
pub(super) fn canonical_lookup(key: &str) -> String {
    parse_key(key)
        .map(|k| k.canon)
        .unwrap_or_else(|_| key.to_ascii_lowercase())
}

/// git boolean (`git_config_bool`): true/yes/on/1.., false/no/off/0/"".
pub(crate) fn bool_value(v: Option<&str>) -> Option<bool> {
    let Some(v) = v else { return Some(true) };
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        _ => parse_int(v).map(|n| n != 0),
    }
}

/// git signed integer with optional k/m/g unit.
pub(crate) fn parse_int(v: &str) -> Option<i64> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let (num, mult) = match v.chars().last().map(|c| c.to_ascii_lowercase()) {
        Some('k') => (&v[..v.len() - 1], 1024i64),
        Some('m') => (&v[..v.len() - 1], 1024 * 1024),
        Some('g') => (&v[..v.len() - 1], 1024 * 1024 * 1024),
        _ => (v, 1),
    };
    let n: i64 = num.parse().ok()?;
    n.checked_mul(mult)
}

/// Render a value under `--type` for output.
pub(super) fn typed_out(
    ty: Option<&str>,
    key: &str,
    v: Option<&str>,
    origin: &str,
) -> CliResult<String> {
    match ty {
        Some("bool") => bool_value(v).map(|b| b.to_string()).ok_or_else(|| {
            CliError::fatal(format!(
                "bad boolean config value '{}' for '{key}'",
                v.unwrap_or("")
            ))
        }),
        Some("int") => {
            let raw = v.unwrap_or("");
            parse_int(raw).map(|n| n.to_string()).ok_or_else(|| {
                CliError::fatal(format!(
                    "bad numeric config value '{raw}' for '{key}' in {}: invalid unit",
                    origin_words(origin)
                ))
            })
        }
        Some("bool-or-int") => match v {
            None => Ok("true".into()),
            Some(s) => match parse_int(s) {
                Some(n) => Ok(n.to_string()),
                None => bool_value(Some(s)).map(|b| b.to_string()).ok_or_else(|| {
                    CliError::fatal(format!("bad boolean config value '{s}' for '{key}'"))
                }),
            },
        },
        Some("bool-or-str") => match v {
            None => Ok("true".into()),
            Some(s) => Ok(match bool_value(Some(s)) {
                Some(b) if parse_int(s).is_none() => b.to_string(),
                _ => s.to_string(),
            }),
        },
        Some("path") => match v {
            None => Err(CliError::Exit(
                128,
                format!("error: missing value for '{key}'\nfatal: bad config variable '{key}'"),
            )),
            Some(s) => Ok(expand_tilde(s).display().to_string()),
        },
        Some("expiry-date") => {
            let s = v.unwrap_or("");
            // Git shows the largest number of 64 bits for `now` and `all`, and a time before
            // 1970 without its sign.
            let shown = |time: i64| match time {
                i64::MAX => u64::MAX.to_string(),
                _ => (time as u64).to_string(),
            };
            expiry_date(s).map(shown).ok_or_else(|| {
                CliError::fatal(format!("'{s}' for '{key}' is not a valid timestamp"))
            })
        }
        Some("color") => {
            let s = v.unwrap_or("");
            parse_color(s).ok_or_else(|| {
                CliError::Exit(
                    128,
                    format!("error: invalid color value: {s}\nfatal: cannot parse color '{s}'"),
                )
            })
        }
        _ => Ok(v.unwrap_or("").to_string()),
    }
}

fn origin_words(origin: &str) -> String {
    match origin.strip_prefix("file:") {
        Some(p) => format!("file {p}"),
        None => match origin.strip_prefix("blob:") {
            Some(b) => format!("blob {b}"),
            None => "command line".into(),
        },
    }
}

/// Canonicalize a value being written under `--type`.
pub(super) fn typed_in(ty: Option<&str>, key: &str, v: &str) -> CliResult<String> {
    match ty {
        Some("bool") => bool_value(Some(v))
            .map(|b| b.to_string())
            .ok_or_else(|| CliError::fatal(format!("bad boolean config value '{v}' for '{key}'"))),
        Some("int") => parse_int(v).map(|n| n.to_string()).ok_or_else(|| {
            CliError::fatal(format!(
                "bad numeric config value '{v}' for '{key}': invalid unit"
            ))
        }),
        Some("bool-or-int") => match parse_int(v) {
            Some(n) => Ok(n.to_string()),
            None => bool_value(Some(v)).map(|b| b.to_string()).ok_or_else(|| {
                CliError::fatal(format!("bad boolean config value '{v}' for '{key}'"))
            }),
        },
        Some("bool-or-str") => Ok(match bool_value(Some(v)) {
            Some(b) if parse_int(v).is_none() => b.to_string(),
            _ => v.to_string(),
        }),
        Some("expiry-date") => {
            if expiry_date(v).is_none() {
                return Err(CliError::fatal(format!(
                    "'{v}' for '{key}' is not a valid timestamp"
                )));
            }
            Ok(v.to_string())
        }
        Some("color") => {
            if parse_color(v).is_none() {
                return Err(CliError::Exit(
                    128,
                    format!("error: invalid color value: {v}\nfatal: cannot parse color '{v}'"),
                ));
            }
            Ok(v.to_string())
        }
        _ => Ok(v.to_string()),
    }
}

/// The time before which something expires: 0 for `never` and `false`, the largest number for
/// `now` and `all`, else a date. Cite: `--type=expiry-date` in
/// <https://git-scm.com/docs/git-config>.
pub(crate) fn expiry_date(s: &str) -> Option<i64> {
    match s {
        "never" | "false" => Some(0),
        "now" | "all" => Some(i64::MAX),
        _ => crate::cmd::date_text::read_known(s).map(|(time, _)| time),
    }
}

/// ANSI escape for a git color spec (`git_config_color`); `None` when invalid.
pub(crate) fn parse_color(spec: &str) -> Option<String> {
    let words: Vec<&str> = spec.split_whitespace().collect();
    if words.is_empty() {
        return Some(String::new());
    }
    let mut attrs: Vec<u32> = Vec::new();
    let mut fg: Option<String> = None;
    let mut bg: Option<String> = None;
    let mut reset = false;
    for w in words {
        let lw = w.to_ascii_lowercase();
        if lw == "reset" {
            reset = true;
            continue;
        }
        if let Some(c) = color_code(&lw) {
            if fg.is_none() {
                fg = Some(c.fg);
            } else if bg.is_none() {
                bg = Some(c.bg);
            } else {
                return None;
            }
            continue;
        }
        let (neg, base) = match lw.strip_prefix("no-").or_else(|| lw.strip_prefix("no")) {
            Some(b) if attr_code(b).is_some() => (true, b),
            _ => (false, lw.as_str()),
        };
        let code = attr_code(base)?;
        let code = if neg {
            if code == 1 { 22 } else { code + 20 }
        } else {
            code
        };
        if !attrs.contains(&code) {
            attrs.push(code);
        }
    }
    attrs.sort_unstable();
    let mut parts: Vec<String> = Vec::new();
    if reset {
        parts.push(String::new());
    }
    parts.extend(attrs.iter().map(|a| a.to_string()));
    if let Some(f) = fg {
        parts.push(f);
    }
    if let Some(b) = bg {
        parts.push(b);
    }
    if parts.is_empty() {
        return Some(String::new());
    }
    Some(format!("\x1b[{}m", parts.join(";")))
}

struct ColorCode {
    fg: String,
    bg: String,
}

fn color_code(w: &str) -> Option<ColorCode> {
    const NAMES: &[&str] = &[
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    ];
    if w == "normal" {
        return normal_code();
    }
    if w == "default" {
        return Some(ColorCode {
            fg: "39".into(),
            bg: "49".into(),
        });
    }
    if let Some(i) = NAMES.iter().position(|n| *n == w) {
        return Some(ColorCode {
            fg: (30 + i).to_string(),
            bg: (40 + i).to_string(),
        });
    }
    if let Some(rest) = w.strip_prefix("bright") {
        let i = NAMES.iter().position(|n| *n == rest)?;
        return Some(ColorCode {
            fg: (90 + i).to_string(),
            bg: (100 + i).to_string(),
        });
    }
    if let Some(hex) = w.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some(ColorCode {
                fg: format!("38;2;{r};{g};{b}"),
                bg: format!("48;2;{r};{g};{b}"),
            });
        }
        return None;
    }
    if let Ok(n) = w.parse::<i32>() {
        if n == -1 {
            return normal_code();
        }
        if (0..8).contains(&n) {
            return Some(ColorCode {
                fg: (30 + n).to_string(),
                bg: (40 + n).to_string(),
            });
        }
        if (0..256).contains(&n) {
            return Some(ColorCode {
                fg: format!("38;5;{n}"),
                bg: format!("48;5;{n}"),
            });
        }
    }
    None
}

/// `normal` occupies a color slot without emitting a code.
fn normal_code() -> Option<ColorCode> {
    Some(ColorCode {
        fg: String::new(),
        bg: String::new(),
    })
}

fn attr_code(w: &str) -> Option<u32> {
    Some(match w {
        "bold" => 1,
        "dim" => 2,
        "italic" => 3,
        "ul" => 4,
        "blink" => 5,
        "reverse" => 7,
        "strike" => 9,
        _ => return None,
    })
}

/// Which values of a key a change takes.
pub(crate) type ValueMatch = Box<dyn Fn(Option<&str>) -> bool>;

pub(crate) fn value_matcher(pat: &str, fixed: bool) -> ValueMatch {
    if fixed {
        let p = pat.to_string();
        return Box::new(move |v| v.unwrap_or("") == p);
    }
    let (neg, body) = match pat.strip_prefix('!') {
        Some(b) => (true, b),
        None => (false, pat),
    };
    let re = crate::cmd::bre::Bre::with_mode(body, false, true);
    Box::new(move |v| re.is_match(v.unwrap_or("").as_bytes()) != neg)
}
