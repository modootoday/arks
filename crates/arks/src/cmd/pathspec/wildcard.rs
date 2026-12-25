//! Wildcards of a pathspec.
//!
//! gitignore(5) "PATTERN FORMAT" describes `*`, `?`, `[a-z]`, `\` and `**`;
//! gitglossary(7) "pathspec" says that without `:(glob)` a `*` also matches `/`. The rest
//! was measured with `git ls-files` 2.43.0: a pattern with an unclosed bracket, an unknown
//! class or a `\` at its end matches nothing, and `:(icase)` compares the lower-case path
//! with the pattern, in which only plain characters are lowered, not escaped ones and not
//! single characters in brackets; a range or a class also accepts the upper-case letter.
//!
//! One result is not what gitignore(5) says of "other consecutive asterisks": where only
//! plain characters stand before `**`, it has its meaning without a `/` before it.
//! `:(glob)x**` matches `x/c/x` and `:(glob)x**/x` matches `xx`, while `:(glob)[x]**`
//! matches neither.

const SPECIAL: &[u8] = b"*?[\\";

/// A pattern that has to match the whole text. Bytes are compared, so `?` is one byte.
#[derive(Debug, Clone)]
pub(super) struct Wildcard {
    /// `None`: the pattern matches nothing.
    tokens: Option<Vec<Token>>,
    icase: bool,
}

#[derive(Debug, Clone)]
enum Token {
    Byte(u8),
    One {
        slash: bool,
    },
    Set(Set),
    Many {
        slash: bool,
    },
    /// `**/`: any number of whole directories.
    Directories,
    /// `**` at the end: all that is left.
    Rest,
}

#[derive(Debug, Clone)]
struct Set {
    negated: bool,
    slash: bool,
    elements: Vec<Element>,
}

#[derive(Debug, Clone)]
enum Element {
    Byte(u8),
    Range(u8, u8),
    Class(fn(&u8) -> bool),
}

impl Wildcard {
    /// `pathname`: a wildcard does not match `/`, and `**` has its meaning (`:(glob)`).
    pub(super) fn new(pattern: &str, pathname: bool, icase: bool) -> Self {
        Wildcard {
            tokens: tokens(pattern.as_bytes(), pathname, icase),
            icase,
        }
    }

    pub(super) fn is_in(text: &str) -> bool {
        text.bytes().any(|b| SPECIAL.contains(&b))
    }

    /// How many bytes stand before the first wildcard.
    pub(super) fn plain_bytes(text: &str) -> usize {
        text.bytes().take_while(|b| !SPECIAL.contains(b)).count()
    }

    pub(super) fn matches(&self, text: &[u8]) -> bool {
        let Some(tokens) = &self.tokens else {
            return false;
        };
        let at = |i: usize| {
            if self.icase {
                text[i].to_ascii_lowercase()
            } else {
                text[i]
            }
        };
        let one = |token: &Token, i: usize| match token {
            Token::Byte(b) => at(i) == *b,
            Token::One { slash } => *slash || at(i) != b'/',
            Token::Set(set) => set.holds(at(i), self.icase),
            Token::Many { .. } | Token::Directories | Token::Rest => false,
        };
        // Up to the first token of any length there is one way to match.
        let single =
            |t: &&Token| !matches!(t, Token::Many { .. } | Token::Directories | Token::Rest);
        let start = tokens.iter().take_while(single).count();
        if text.len() < start || !(0..start).all(|i| one(&tokens[i], i)) {
            return false;
        }
        if start == tokens.len() {
            return text.len() == start;
        }
        // From there on: the places in the text that the tokens so far can reach. The
        // time is bounded by the length of the pattern times that of the text.
        let mut reached = vec![false; text.len() + 1];
        reached[start] = true;
        for token in &tokens[start..] {
            match token {
                Token::Many { slash } => {
                    for i in start..text.len() {
                        reached[i + 1] |= reached[i] && (*slash || text[i] != b'/');
                    }
                }
                Token::Directories => {
                    let mut before = false;
                    for i in start..text.len() {
                        before |= reached[i];
                        reached[i + 1] |= before && text[i] == b'/';
                    }
                }
                Token::Rest => return reached.contains(&true),
                Token::Byte(_) | Token::One { .. } | Token::Set(_) => {
                    for i in (start..text.len()).rev() {
                        reached[i + 1] = reached[i] && one(token, i);
                    }
                    reached[start] = false;
                }
            }
        }
        reached[text.len()]
    }
}

impl Set {
    fn holds(&self, byte: u8, icase: bool) -> bool {
        if byte == b'/' && !self.slash {
            return false;
        }
        let upper = if icase {
            byte.to_ascii_uppercase()
        } else {
            byte
        };
        let found = self.elements.iter().any(|e| match e {
            Element::Byte(b) => *b == byte,
            Element::Range(low, high) => {
                (low..=high).contains(&&byte) || (low..=high).contains(&&upper)
            }
            Element::Class(is) => is(&byte) || is(&upper),
        });
        found != self.negated
    }
}

fn tokens(pattern: &[u8], pathname: bool, icase: bool) -> Option<Vec<Token>> {
    let slash = !pathname;
    let plain = pattern.iter().take_while(|b| !SPECIAL.contains(b)).count();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&byte) = pattern.get(i) {
        i += 1;
        out.push(match byte {
            b'*' => {
                let from = i - 1;
                while pattern.get(i) == Some(&b'*') {
                    i += 1;
                }
                let start = from == plain || pattern[from - 1] == b'/';
                let whole = pathname && i - from >= 2 && start;
                match pattern.get(i) {
                    None if whole => Token::Rest,
                    Some(b'/') if whole => {
                        i += 1;
                        Token::Directories
                    }
                    _ => Token::Many { slash },
                }
            }
            b'?' => Token::One { slash },
            b'[' => Token::Set(set(pattern, &mut i, slash)?),
            b'\\' => {
                i += 1;
                Token::Byte(*pattern.get(i - 1)?)
            }
            _ if icase => Token::Byte(byte.to_ascii_lowercase()),
            _ => Token::Byte(byte),
        });
    }
    Some(out)
}

/// The bracket expression that begins before `i`; moves `i` behind it.
fn set(pattern: &[u8], i: &mut usize, slash: bool) -> Option<Set> {
    let negated = matches!(pattern.get(*i), Some(b'!' | b'^'));
    *i += usize::from(negated);
    let first = *i;
    let mut elements = Vec::new();
    loop {
        let byte = *pattern.get(*i)?;
        if byte == b']' && *i > first {
            *i += 1;
            return Some(Set {
                negated,
                slash,
                elements,
            });
        }
        if let Some(name) = class_name(&pattern[*i..]) {
            elements.push(Element::Class(class(name)?));
            *i += name.len() + 4;
            continue;
        }
        let low = member(pattern, i)?;
        let range =
            pattern.get(*i) == Some(&b'-') && pattern.get(*i + 1).is_some_and(|b| *b != b']');
        // The first character counts also when the range is empty, as in `[c-a]`.
        elements.push(Element::Byte(low));
        if range {
            *i += 1;
            elements.push(Element::Range(low, member(pattern, i)?));
        }
    }
}

/// One character in brackets; a `\` takes the next one as it is.
fn member(pattern: &[u8], i: &mut usize) -> Option<u8> {
    *i += usize::from(pattern.get(*i) == Some(&b'\\'));
    *i += 1;
    pattern.get(*i - 1).copied()
}

/// The name in a leading `[:name:]`.
fn class_name(text: &[u8]) -> Option<&[u8]> {
    let rest = text.strip_prefix(b"[:")?;
    let end = rest.iter().position(|b| *b == b']')?;
    rest[..end].strip_suffix(b":")
}

fn class(name: &[u8]) -> Option<fn(&u8) -> bool> {
    Some(match name {
        b"alnum" => u8::is_ascii_alphanumeric,
        b"alpha" => u8::is_ascii_alphabetic,
        b"blank" => |b| matches!(b, b' ' | b'\t'),
        b"cntrl" => u8::is_ascii_control,
        b"digit" => u8::is_ascii_digit,
        b"graph" => u8::is_ascii_graphic,
        b"lower" => u8::is_ascii_lowercase,
        b"print" => |b| *b == b' ' || b.is_ascii_graphic(),
        b"punct" => u8::is_ascii_punctuation,
        b"space" => |b| matches!(b, b' ' | b'\t'..=b'\r'),
        b"upper" => u8::is_ascii_uppercase,
        b"xdigit" => u8::is_ascii_hexdigit,
        _ => return None,
    })
}
