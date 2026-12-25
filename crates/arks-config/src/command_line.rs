//! Configuration from the environment and from `-c`, after git-config(1), "ENVIRONMENT".
//! "Measured" marks what runs of git 2.43.0 and 2.56.1 add to that page.

use std::env;

type Setting = (String, Option<String>);

/// What a source holds, or the line that git writes before
/// `fatal: unable to parse command-line config`.
type Found = Result<Setting, String>;

/// The settings of `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_<n>` and `GIT_CONFIG_VALUE_<n>`.
pub(crate) fn counted() -> Vec<Found> {
    let Some(count) = env::var_os("GIT_CONFIG_COUNT") else {
        return Vec::new();
    };
    let count = match count_of(&count.to_string_lossy()) {
        Ok(count) => count,
        Err(why) => return vec![Err(format!("error: {why} in GIT_CONFIG_COUNT"))],
    };
    let named = |kind: &str, what: &str, n: usize| {
        let name = format!("GIT_CONFIG_{what}_{n}");
        env::var_os(&name)
            .map(|v| v.to_string_lossy().into_owned())
            .ok_or_else(|| format!("error: missing config {kind} {name}"))
    };
    let mut found = Vec::new();
    for n in 0..count {
        let setting = named("key", "KEY", n)
            .and_then(|key| Ok((key, Some(named("value", "VALUE", n)?))))
            .and_then(checked);
        let ends = setting.is_err();
        found.push(setting);
        // A count of millions without the variables is one error, not millions.
        if ends {
            break;
        }
    }
    found
}

/// Measured: white space and a sign may come before the digits, nothing after them. An empty
/// value is 0, and a number below 0 is too many.
fn count_of(text: &str) -> Result<usize, &'static str> {
    const TOO_MANY: &str = "too many entries";
    if text.is_empty() {
        return Ok(0);
    }
    let text = text.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("bogus count");
    }
    let count = digits.parse::<i32>().map_err(|_| TOO_MANY)?;
    match text.starts_with('-') && count != 0 {
        true => Err(TOO_MANY),
        false => usize::try_from(count).map_err(|_| TOO_MANY),
    }
}

/// The settings of `GIT_CONFIG_PARAMETERS`.
pub(crate) fn parameters() -> Vec<Found> {
    let Some(text) = env::var_os("GIT_CONFIG_PARAMETERS") else {
        return Vec::new();
    };
    match parse_config_parameters(&text.to_string_lossy()) {
        Ok(settings) => settings.into_iter().map(checked).collect(),
        Err(why) => vec![Err(why)],
    }
}

/// Reads the text of `GIT_CONFIG_PARAMETERS`: `'key'='value'`, `'key'=` for a key without a
/// value, or the older `'key=value'`, with blanks between them. On error, the line that git
/// writes.
pub fn parse_config_parameters(text: &str) -> Result<Vec<Setting>, String> {
    let bogus = || "error: bogus format in GIT_CONFIG_PARAMETERS".to_string();
    let mut found = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (first, after) = quoted(rest).ok_or_else(bogus)?;
        rest = after;
        if let Some(after) = rest.strip_prefix('=') {
            let (value, after) = match after.starts_with('\'') {
                true => quoted(after).map(|(value, after)| (Some(value), after)),
                false => Some((None, after)),
            }
            .ok_or_else(bogus)?;
            rest = after;
            found.push((first, value));
        } else {
            let setting = match first.split_once('=') {
                Some((key, value)) => (key.to_string(), Some(value.to_string())),
                None => (first, None),
            };
            if setting.0.is_empty() {
                let (_, value) = setting;
                let value = value.map(|v| format!("={v}")).unwrap_or_default();
                return Err(format!("error: bogus config parameter: {value}"));
            }
            found.push(setting);
        }
        if !rest.is_empty() && !rest.starts_with(is_blank) {
            return Err(bogus());
        }
        rest = rest.trim_start_matches(is_blank);
    }
    Ok(found)
}

fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// One word in single quotes, and what follows it. `'\''` and `'\!'` stand for the sign.
fn quoted(text: &str) -> Option<(String, &str)> {
    let mut rest = text.strip_prefix('\'')?;
    let mut word = String::new();
    loop {
        let (part, after) = rest.split_once('\'')?;
        word.push_str(part);
        let sign = ["\\''", "\\!'"].into_iter().find(|s| after.starts_with(s));
        let Some(sign) = sign else {
            return Some((word, after));
        };
        word.push_str(&sign[1..2]);
        rest = &after[sign.len()..];
    }
}

/// The settings of `git -c`.
pub(crate) fn options(options: Vec<Setting>) -> Vec<Found> {
    options.into_iter().map(checked).collect()
}

/// Refuses a key that git refuses. The section and the last part are letters, digits and
/// `-`, the last part begins with a letter; between them all but a line end is allowed.
fn checked(setting: Setting) -> Found {
    let key = &setting.0;
    if key.is_empty() {
        return Err("error: empty config key".into());
    }
    let last = key.rfind('.').unwrap_or(0);
    if last == 0 {
        return Err(format!("error: key does not contain a section: {key}"));
    }
    let name = &key[last + 1..];
    if name.is_empty() {
        return Err(format!("error: key does not contain variable name: {key}"));
    }
    let first = key.find('.').unwrap_or(last);
    let plain = |part: &str| part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !plain(&key[..first]) {
        return Err(format!("error: invalid key: {key}"));
    }
    if key[first..last].contains('\n') {
        return Err(format!("error: invalid key (newline): {key}"));
    }
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) || !plain(name) {
        return Err(format!("error: invalid key: {key}"));
    }
    Ok(setting)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters() {
        let some = |k: &str, v: &str| (k.to_string(), Some(v.to_string()));
        for (text, want) in [
            ("", vec![]),
            ("'a.b'", vec![("a.b".to_string(), None)]),
            ("'a.b'=", vec![("a.b".to_string(), None)]),
            ("'a.b'='A B'", vec![some("a.b", "A B")]),
            ("'a.b=c=d'", vec![some("a.b", "c=d")]),
            ("'a.x=y.b'='c'", vec![some("a.x=y.b", "c")]),
            (
                "'a.b'=  'c.d=1'",
                vec![("a.b".into(), None), some("c.d", "1")],
            ),
            ("'a.b'='it'\\''s'\\!''", vec![some("a.b", "it's!")]),
        ] {
            assert_eq!(parse_config_parameters(text), Ok(want), "{text}");
        }
        for text in [
            "a.b=c",
            "'a.b'=c",
            "'a.b",
            "'a.b''c'",
            "'a.b'='c'x",
            "'a.b'='",
        ] {
            let why = "error: bogus format in GIT_CONFIG_PARAMETERS".to_string();
            assert_eq!(parse_config_parameters(text), Err(why), "{text}");
        }
    }

    #[test]
    fn keys() {
        for key in [
            "a.b",
            "a..b",
            ".x.b",
            "1.b",
            "-a.b",
            "a-.b-",
            "a.x y.b",
            "a.\u{e9}.b",
        ] {
            assert!(checked((key.into(), None)).is_ok(), "{key}");
        }
        for (key, why) in [
            ("", "empty config key"),
            ("nokey", "key does not contain a section: nokey"),
            (".a", "key does not contain a section: .a"),
            ("a.", "key does not contain variable name: a."),
            ("a.1", "invalid key: a.1"),
            ("a.-b", "invalid key: a.-b"),
            ("a_b.c", "invalid key: a_b.c"),
            ("a.b c", "invalid key: a.b c"),
            ("a.b\nc", "invalid key: a.b\nc"),
            ("a.x\ny.b", "invalid key (newline): a.x\ny.b"),
        ] {
            assert_eq!(checked((key.into(), None)), Err(format!("error: {why}")));
        }
    }

    #[test]
    fn counts() {
        for (text, want) in [("", 0), ("0", 0), (" 1", 1), ("+1", 1), ("-0", 0)] {
            assert_eq!(count_of(text), Ok(want), "{text:?}");
        }
        for text in ["1 ", "1x", "x", " ", "+"] {
            assert_eq!(count_of(text), Err("bogus count"), "{text:?}");
        }
        for text in ["-1", "2147483648", "99999999999999999999"] {
            assert_eq!(count_of(text), Err("too many entries"), "{text:?}");
        }
    }
}
