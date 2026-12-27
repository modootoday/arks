//! The `author`, `committer` and `tagger` lines of a `fast-import` stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import#_date_formats> and `author`, `committer`,
//! `tagger` on the same page: `(SP <name>)? SP LT <email> GT SP <when>`.

use crate::cmd::date_spec::{self, local_offset, zone_text};
use crate::cmd::date_text;
use crate::error::{CliError, CliResult};
use arks_object::Signature;

/// How `<when>` is written, from `--date-format` or `feature date-format`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DateFormat {
    #[default]
    Raw,
    RawPermissive,
    Rfc2822,
    Now,
}

impl DateFormat {
    pub(super) fn named(name: &str) -> CliResult<Self> {
        match name {
            "raw" => Ok(Self::Raw),
            "raw-permissive" => Ok(Self::RawPermissive),
            "rfc2822" => Ok(Self::Rfc2822),
            "now" => Ok(Self::Now),
            _ => Err(CliError::fatal(format!(
                "unknown --date-format argument {name}"
            ))),
        }
    }

    fn when(self, text: &str) -> Option<(i64, String)> {
        match self {
            Self::Raw => raw(text).filter(|(_, zone)| {
                zone[1..]
                    .parse::<u32>()
                    .is_ok_and(|zone| zone <= WIDEST_ZONE)
            }),
            Self::RawPermissive => raw(text),
            Self::Rfc2822 => date_text::exact(text),
            Self::Now if text == "now" => {
                let now = date_spec::now();
                let zone = zone_text(local_offset(now));
                Some((now, zone))
            }
            Self::Now => None,
        }
    }

    /// Why [`Self::when`] could not read the date of a person.
    fn wrong(self, date: &str, person: &str) -> CliError {
        CliError::fatal(match self {
            Self::Raw | Self::RawPermissive => {
                format!("invalid raw date \"{date}\" in ident: {person}")
            }
            Self::Rfc2822 => format!("invalid rfc2822 date \"{date}\" in ident: {person}"),
            Self::Now => format!("date in ident must be 'now': {date}"),
        })
    }
}

/// The offset of a `raw` date goes from -1400 to +1400.
const WIDEST_ZONE: u32 = 1400;

/// `<seconds> SP <offset>`.
fn raw(text: &str) -> Option<(i64, String)> {
    let (seconds, zone) = text.split_once(' ')?;
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    let digits = zone.strip_prefix(['+', '-'])?;
    // Also a moment before 1970.
    if !is_number(seconds.strip_prefix('-').unwrap_or(seconds)) || !is_number(digits) {
        return None;
    }
    Some((seconds.parse().ok()?, zone.to_owned()))
}

/// The person of a line whose first word is gone. The name can be missing: `fast-export` writes
/// such a line for a commit without one. What cannot be read ends the import.
pub(super) fn person(text: &str, dates: DateFormat) -> CliResult<Signature> {
    let wrong = |what: &str| CliError::fatal(format!("{what} in ident string: {text}"));
    let (name, rest) = text.split_once('<').ok_or_else(|| wrong("missing <"))?;
    if !name.is_empty() && !name.ends_with(' ') {
        return Err(wrong("missing space before <"));
    }
    let (email, rest) = rest.split_once('>').ok_or_else(|| wrong("missing >"))?;
    let when = rest
        .strip_prefix(' ')
        .ok_or_else(|| wrong("missing space after >"))?;
    if name.contains('>') || email.contains('<') {
        return Err(wrong("misplaced < or >"));
    }
    let (timestamp, timezone) = dates.when(when).ok_or_else(|| dates.wrong(when, text))?;
    Ok(Signature {
        name: name.strip_suffix(' ').unwrap_or(name).to_owned(),
        email: email.to_owned(),
        timestamp,
        timezone,
    })
}
