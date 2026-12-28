//! Whether a text is an extended regular expression. The matcher takes any text; git refuses
//! some. Measured with git 2.43.0 and 2.56.1: `remote set-url o z <pattern>`.

/// The largest number in `{m,n}`.
const MOST: usize = 32767;

pub(crate) fn is_valid(pattern: &str) -> bool {
    let mut rest = pattern.as_bytes();
    let (mut open, mut closed) = (0usize, 0usize);
    // Whether something stands before that `*` can repeat.
    let mut repeatable = false;
    while let Some((&c, after)) = rest.split_first() {
        rest = after;
        repeatable = match c {
            b'*' | b'+' | b'?' if !repeatable => return false,
            b'{' => match rest.iter().position(|c| *c == b'}') {
                Some(end) if repeatable && is_interval(&rest[..end]) => {
                    rest = &rest[end + 1..];
                    true
                }
                _ => return false,
            },
            b'\\' => {
                let Some((&c, after)) = rest.split_first() else {
                    return false;
                };
                // A reference to a group that is not there yet.
                if matches!(c, b'1'..=b'9') && usize::from(c - b'0') > closed {
                    return false;
                }
                rest = after;
                true
            }
            b'[' => match after_set(rest) {
                Some(after) => {
                    rest = after;
                    true
                }
                None => return false,
            },
            b'(' => {
                open += 1;
                false
            }
            b')' => {
                // Without its `(` it is a character.
                if open > 0 {
                    open -= 1;
                    closed += 1;
                }
                true
            }
            b'|' | b'^' => false,
            _ => true,
        };
    }
    open == 0
}

/// `m`, `m,`, `,n` or `m,n`.
fn is_interval(text: &[u8]) -> bool {
    let number = |digits: &[u8]| -> Option<usize> {
        let digits = std::str::from_utf8(digits).ok()?;
        let plain = digits.bytes().all(|c| c.is_ascii_digit());
        digits.parse().ok().filter(|n| plain && *n <= MOST)
    };
    let Some(comma) = text.iter().position(|c| *c == b',') else {
        return number(text).is_some();
    };
    match (&text[..comma], &text[comma + 1..]) {
        (least, []) => number(least).is_some(),
        ([], most) => number(most).is_some(),
        (least, most) => number(least)
            .zip(number(most))
            .is_some_and(|(least, most)| least <= most),
    }
}

/// What stands behind the set of characters whose `[` is before `rest`.
fn after_set(rest: &[u8]) -> Option<&[u8]> {
    let start = rest.strip_prefix(b"^").unwrap_or(rest);
    let mut rest = start;
    let mut before = None;
    loop {
        if rest.first() == Some(&b']') && rest.len() < start.len() {
            return Some(&rest[1..]);
        }
        let range = before.is_some() && rest.first() == Some(&b'-') && rest.get(1) != Some(&b']');
        let (c, after) = member(if range { &rest[1..] } else { rest })?;
        if range && c < before {
            return None;
        }
        before = if range { None } else { c };
        rest = after;
    }
}

/// The first member of a set and what follows it; no character for a class.
fn member(rest: &[u8]) -> Option<(Option<u8>, &[u8])> {
    const CLASSES: [&str; 12] = [
        "alpha", "digit", "alnum", "upper", "lower", "space", "blank", "punct", "xdigit", "cntrl",
        "print", "graph",
    ];
    let (&first, after) = rest.split_first()?;
    let kind = match after.first() {
        Some(kind @ (b':' | b'.' | b'=')) if first == b'[' => *kind,
        _ => return Some((Some(first), after)),
    };
    let named = &after[1..];
    let end = named.windows(2).position(|two| two == [kind, b']'])?;
    let (name, after) = (&named[..end], &named[end + 2..]);
    match (kind, name) {
        (b':', name) => CLASSES
            .iter()
            .any(|class| class.as_bytes() == name)
            .then_some((None, after)),
        (_, [c]) => Some((Some(*c), after)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid;

    #[test]
    fn as_git_answers() {
        for good in [
            "",
            "[]u]",
            "[^]a]",
            ")",
            "()",
            "u)",
            "u**",
            "u+*",
            "u{,2}",
            "u{1}",
            "u{1,}",
            "|",
            "u|",
            "|u",
            "(|u)",
            "[[:alpha:]]",
            "[a-]",
            "[[.a.]]",
            "[[=u=]]",
            "u{255}",
            r"(u)\1",
            r"\<u",
            r"\w",
            r"\*",
        ] {
            assert!(is_valid(good), "{good}");
        }
        for bad in [
            "[",
            "[]",
            "[]a",
            "[^]",
            "[^]a",
            "[a",
            "(",
            "a(",
            "(u",
            "((u)",
            "\\",
            "u\\",
            "*",
            "+",
            "?",
            "**",
            "{",
            "u{",
            "u{1",
            "u{1,",
            "u{1,2",
            "u{2,1}",
            "u{x}",
            "u{}",
            "{1}",
            "(*u)",
            "(+u)",
            "^*",
            "[[:x:]]",
            "[[:alpha:]",
            "[z-a]",
            "[[.ab.]]",
            "u{32768}",
            r"(u)\2",
        ] {
            assert!(!is_valid(bad), "{bad}");
        }
    }
}
