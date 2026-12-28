//! Reading path arguments: the magic of gitglossary(7) "pathspec", the options of git(1),
//! and the path itself. The messages are those of stock git 2.43.0 and 2.56.1.

use super::wildcard::Wildcard;
use super::{AttrValue, Everything, Item, Pathspec, PathspecError, Place, Requirement, Settings};
use std::path::Path;

fn refuse<T>(message: impl Into<String>) -> Result<T, PathspecError> {
    Err(PathspecError(message.into()))
}

pub(super) fn pathspec(
    args: &[String],
    place: &Place<'_>,
    settings: &Settings,
) -> Result<Pathspec, PathspecError> {
    if args.iter().any(String::is_empty) {
        return refuse(
            "empty string is not a valid pathspec. please use . instead if you meant to match all paths",
        );
    }
    if settings.glob && settings.noglob {
        return refuse("global 'glob' and 'noglob' pathspec settings are incompatible");
    }
    if settings.literal && (settings.glob || settings.icase) {
        return refuse(
            "global 'literal' pathspec setting is incompatible with all other global pathspec settings",
        );
    }
    let mut items = Vec::new();
    for arg in args {
        items.push(item(arg, Magic::read(arg, settings)?, place)?);
    }
    if items.iter().all(|item| item.exclude) {
        let magic = Magic {
            top: place.everything == Everything::WorkTree,
            icase: settings.icase && !args.is_empty(),
            ..Magic::default()
        };
        let name = if magic.top { "" } else { "." };
        let mut all = item(name, magic, place)?;
        all.typed = ".".to_string();
        all.at_top = ".".to_string();
        items.push(all);
    }
    Ok(Pathspec { items })
}

/// The magic of one argument, and the rest of it.
#[derive(Default)]
struct Magic {
    name: Option<String>,
    /// The long form of the magic, without the parentheses.
    words: String,
    top: bool,
    literal: bool,
    glob: bool,
    icase: bool,
    exclude: bool,
    prefix: Option<usize>,
    attributes: Option<Vec<Requirement>>,
}

impl Magic {
    fn read(arg: &str, settings: &Settings) -> Result<Magic, PathspecError> {
        let mut magic = Magic::default();
        if settings.literal {
            magic.literal = true;
            return Ok(magic);
        }
        let name = if let Some(long) = arg.strip_prefix(":(") {
            magic.long(arg, long)?
        } else if let Some(short) = arg.strip_prefix(':') {
            let name = magic.short(arg, short)?;
            let words = [(magic.top, "top"), (magic.exclude, "exclude")];
            let words = words.iter().filter(|w| w.0).map(|w| w.1);
            magic.words = words.collect::<Vec<_>>().join(",");
            name
        } else {
            arg
        };
        magic.name = Some(name.to_string());
        if magic.literal && magic.glob {
            return refuse(format!("{arg}: 'literal' and 'glob' are incompatible"));
        }
        magic.icase |= settings.icase;
        magic.literal |= settings.noglob && !magic.glob;
        magic.glob |= settings.glob && !magic.literal;
        Ok(magic)
    }

    /// `:/`, `:!`, `:^` and their combinations. An optional `:` ends them; so does a
    /// character that cannot be magic: a letter, a digit, a space, a character that is
    /// special in a wildcard or a regular expression, or one that is not ASCII.
    fn short<'a>(&mut self, arg: &str, text: &'a str) -> Result<&'a str, PathspecError> {
        for (i, c) in text.char_indices() {
            match c {
                ':' => return Ok(&text[i + 1..]),
                '/' => self.top = true,
                '!' | '^' => self.exclude = true,
                _ if c.is_ascii_alphanumeric() || !c.is_ascii() => return Ok(&text[i..]),
                _ if "*?[]\\.+$|{}() ".contains(c) => return Ok(&text[i..]),
                _ => return refuse(format!("Unimplemented pathspec magic '{c}' in '{arg}'")),
            }
        }
        Ok("")
    }

    /// `:(word,word)`; a comma after a `\` does not end a word.
    fn long<'a>(&mut self, arg: &str, text: &'a str) -> Result<&'a str, PathspecError> {
        let end = text.find(')');
        let words = &text[..end.unwrap_or(text.len())];
        self.words = words.into();
        let mut from = 0;
        for (i, c) in words.char_indices().chain([(words.len(), ',')]) {
            if c == ',' && !words[..i].ends_with('\\') || i == words.len() {
                self.word(arg, &words[from..i])?;
                from = i + 1;
            }
        }
        match end {
            Some(end) => Ok(&text[end + 1..]),
            None => refuse(format!(
                "Missing ')' at the end of pathspec magic in '{arg}'"
            )),
        }
    }

    fn word(&mut self, arg: &str, word: &str) -> Result<(), PathspecError> {
        match word {
            // `:(attr)` without a requirement selects like no magic at all.
            "" | "attr" => {}
            "top" => self.top = true,
            "literal" => self.literal = true,
            "glob" => self.glob = true,
            "icase" => self.icase = true,
            "exclude" => self.exclude = true,
            _ => {
                if let Some(requirements) = word.strip_prefix("attr:") {
                    if self.attributes.is_some() {
                        return refuse("Only one 'attr:' specification is allowed.");
                    }
                    self.attributes = Some(attributes(requirements)?);
                } else if let Some(length) = word.strip_prefix("prefix:") {
                    let length = if length.is_empty() { "0" } else { length };
                    let Ok(length) = length.parse() else {
                        return refuse("invalid parameter for pathspec magic 'prefix'");
                    };
                    self.prefix = Some(length);
                } else {
                    return refuse(format!("Invalid pathspec magic '{word}' in '{arg}'"));
                }
            }
        }
        Ok(())
    }
}

/// `ATTR`, `-ATTR`, `!ATTR` and `ATTR=VALUE`, spaces between them.
fn attributes(text: &str) -> Result<Vec<Requirement>, PathspecError> {
    if text.is_empty() {
        return refuse("attr spec must not be empty");
    }
    let mut out = Vec::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let (name, state) = if let Some(name) = word.strip_prefix('-') {
            (name, AttrValue::Unset)
        } else if let Some(name) = word.strip_prefix('!') {
            (name, AttrValue::Unspecified)
        } else if let Some((name, value)) = word.split_once('=') {
            (name, AttrValue::Value(attribute_value(value)?))
        } else {
            (word, AttrValue::Set)
        };
        let valid = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        if name.is_empty() || name.starts_with('-') || !name.chars().all(valid) {
            return refuse(format!("invalid attribute name {name}"));
        }
        out.push(Requirement {
            name: name.to_string(),
            state,
        });
    }
    Ok(out)
}

fn attribute_value(text: &str) -> Result<String, PathspecError> {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let c = if c == '\\' {
            match chars.next() {
                Some(c) => c,
                None => {
                    return refuse(
                        "Escape character '\\' not allowed as last character in attr value",
                    );
                }
            }
        } else {
            c
        };
        if !(c.is_ascii_alphanumeric() || "-_,".contains(c)) {
            return refuse(format!("cannot use '{c}' for value matching"));
        }
        out.push(c);
    }
    Ok(out)
}

fn item(arg: &str, magic: Magic, place: &Place<'_>) -> Result<Item, PathspecError> {
    let typed = magic.name.as_deref().unwrap_or(arg);
    let (name, fixed) = if let Some(length) = magic.prefix {
        // For a caller that has already put the name below the top. Stock git stops with an
        // internal error outside of the top directory and for a length beyond the name.
        if !place.cwd.is_empty() || !typed.is_char_boundary(length) {
            return refuse(format!("cannot use 'prefix' magic here: '{arg}'"));
        }
        let fixed = typed[..length].rfind('/').map_or(0, |i| i + 1);
        (typed.to_string(), fixed)
    } else if magic.top {
        (typed.to_string(), 0)
    } else {
        match below(typed, place) {
            Some(found) => found,
            None => {
                return refuse(format!(
                    "{arg}: '{typed}' is outside repository at '{}'",
                    place.top
                ));
            }
        }
    };
    let pattern = &name[fixed..];
    let wildcard = (!magic.literal && Wildcard::is_in(pattern))
        .then(|| Wildcard::new(pattern, magic.glob, magic.icase));
    let plain = match &wildcard {
        Some(_) => fixed + Wildcard::plain_bytes(pattern),
        None => name.len(),
    };
    let at_top = match &magic.name {
        Some(_) => {
            let comma = if magic.words.is_empty() { "" } else { "," };
            format!(":({}{comma}prefix:{fixed}){name}", magic.words)
        }
        None => arg.to_string(),
    };
    Ok(Item {
        typed: arg.to_string(),
        at_top,
        exclude: magic.exclude,
        wildcard,
        name,
        fixed,
        plain,
        icase: magic.icase,
        attributes: magic.attributes.unwrap_or_default(),
    })
}

/// The path below the top that `typed` means in the current directory, and the length of
/// the part taken from the current directory. `None` for a path outside.
pub(crate) fn below(typed: &str, place: &Place<'_>) -> Option<(String, usize)> {
    let absolute = Path::new(typed).has_root();
    let (cwd, typed) = if absolute {
        ("", (place.below_top)(typed)?)
    } else {
        (place.cwd, typed.to_string())
    };
    let mut names: Vec<&str> = cwd.split('/').filter(|n| !n.is_empty()).collect();
    let mut kept = names.len();
    for name in typed.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                names.pop()?;
                kept = kept.min(names.len());
            }
            _ => names.push(name),
        }
    }
    let fixed = names[..kept].iter().map(|n| n.len() + 1).sum();
    let mut out = names.join("/");
    let last = typed.rsplit('/').next();
    if !out.is_empty() && matches!(last, Some("" | "." | "..")) {
        out.push('/');
    }
    Some((out, fixed))
}
