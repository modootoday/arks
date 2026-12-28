//! What `--format=<x>`, `--pretty=<x>` and `format.pretty` name, and the two mail formats.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats>, <https://git-scm.com/docs/git-config>
//! (`format.pretty`, `pretty.<name>`, `format.subjectPrefix`, `format.encodeEmailHeaders`).

use crate::cmd::date_spec::DateStyle;
use crate::cmd::format_patch::mail_header;
use crate::cmd::log_format::{Pretty, rfc2822, subject_line};
use crate::cmd::whitespace::last_value;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_object::Commit;

const REFERENCE: &str = "%h (%s, %ad)";

/// The format that a command line and the settings ask for.
pub(crate) struct Chosen {
    /// `None` when nothing names a format.
    pub(crate) pretty: Option<Pretty>,
    /// `reference` was named, also when a later format is the one that counts: dates are short
    /// unless `--date` is given.
    is_short: bool,
}

impl Chosen {
    /// The date style that belongs to the format, if it has one of its own.
    pub(crate) fn date(&self) -> Option<DateStyle> {
        self.is_short
            .then(|| DateStyle::parse("short").ok())
            .flatten()
    }

    /// Take the format `spec` instead.
    pub(crate) fn set(&mut self, spec: &str, config: &ConfigSet) -> CliResult<()> {
        let (pretty, is_reference) = named(spec, config)?;
        self.pretty = Some(pretty);
        self.is_short |= is_reference;
        Ok(())
    }

    /// Nothing but what `format.pretty` says, for the commands that read it.
    pub(crate) fn from_config(config: &ConfigSet) -> CliResult<Self> {
        let mut chosen = Self::none();
        if let Some(spec) = last_value(config, "format.pretty")? {
            chosen.set(&spec, config)?;
        }
        Ok(chosen)
    }

    pub(crate) fn none() -> Self {
        Self {
            pretty: None,
            is_short: false,
        }
    }

    /// Take `--format=…`, `--pretty[=…]` and `--oneline` out of `args`; the last one counts.
    pub(crate) fn take(&mut self, args: &mut Vec<String>, config: &ConfigSet) -> CliResult<()> {
        let mut i = 0;
        while i < args.len() && args[i] != "--" {
            let arg = args[i].clone();
            let spec = match arg.as_str() {
                "--oneline" => "oneline",
                "--pretty" => "medium",
                "--format" => {
                    if i + 1 == args.len() {
                        return Err(CliError::Usage(format!("{arg} requires a value")));
                    }
                    &args.remove(i + 1)
                }
                _ => {
                    let value = arg.strip_prefix("--format=");
                    let Some(value) = value.or_else(|| arg.strip_prefix("--pretty=")) else {
                        i += 1;
                        continue;
                    };
                    value
                }
            };
            self.set(spec, config)?;
            args.remove(i);
        }
        Ok(())
    }
}

/// The format `spec`, and whether it is `reference`.
fn named(spec: &str, config: &ConfigSet) -> CliResult<(Pretty, bool)> {
    if let Some(text) = own_text(spec) {
        return Ok((text, false));
    }
    if spec.is_empty() {
        return Ok((Pretty::TFormat(String::new()), false));
    }
    let own = own_names(config)?;
    let mut name = spec;
    // A name that leads to another one more often than there are names comes back to itself.
    for _ in 0..=own.len() {
        match find(name, &own) {
            None => {
                return Err(CliError::fatal(format!("invalid --pretty format: {spec}")));
            }
            Some(Found::BuiltIn(pretty)) => return Ok((pretty, false)),
            Some(Found::Reference) => return Ok((Pretty::TFormat(REFERENCE.into()), true)),
            Some(Found::Own(value)) => {
                if let Some(text) = own_text(value) {
                    return Ok((text, false));
                }
                name = value;
            }
        }
    }
    Err(CliError::fatal(format!(
        "invalid --pretty format: '{spec}' references an alias which points to itself"
    )))
}

/// A format that is written out.
fn own_text(spec: &str) -> Option<Pretty> {
    if let Some(text) = spec.strip_prefix("format:") {
        return Some(Pretty::Format(text.to_string()));
    }
    if let Some(text) = spec.strip_prefix("tformat:") {
        return Some(Pretty::TFormat(text.to_string()));
    }
    spec.contains('%')
        .then(|| Pretty::TFormat(spec.to_string()))
}

/// The `pretty.<name>` settings, in the order in which each name first comes.
fn own_names(config: &ConfigSet) -> CliResult<Vec<(String, String)>> {
    let mut own: Vec<(String, String)> = Vec::new();
    for entry in config.entries() {
        let Some(name) = entry.key.strip_prefix("pretty.") else {
            continue;
        };
        if own.iter().any(|(known, _)| known == name) {
            continue;
        }
        if let Some(value) = last_value(config, &entry.key)? {
            own.push((name.to_string(), value));
        }
    }
    Ok(own)
}

enum Found<'a> {
    BuiltIn(Pretty),
    Reference,
    Own(&'a str),
}

/// The shortest name that begins with `start`; of equally long ones the first, and one of git's
/// own before a setting.
fn find<'a>(start: &str, own: &'a [(String, String)]) -> Option<Found<'a>> {
    let built_in = [
        ("raw", Some(Pretty::Raw)),
        ("medium", Some(Pretty::Default)),
        ("short", Some(Pretty::Short)),
        ("email", Some(Pretty::Mail { mboxrd: false })),
        ("mboxrd", Some(Pretty::Mail { mboxrd: true })),
        ("fuller", Some(Pretty::Fuller)),
        ("full", Some(Pretty::Full)),
        ("oneline", Some(Pretty::Oneline)),
        ("reference", None),
    ];
    let built_in = built_in.into_iter().map(|(name, pretty)| {
        let found = pretty.map_or(Found::Reference, Found::BuiltIn);
        (name, found)
    });
    let own = own
        .iter()
        .map(|(name, value)| (name.as_str(), Found::Own(value)));
    built_in
        .chain(own)
        .filter(|(name, _)| {
            let head = name.as_bytes().get(..start.len());
            head.is_some_and(|head| head.eq_ignore_ascii_case(start.as_bytes()))
        })
        .min_by_key(|(name, _)| name.len())
        .map(|(_, found)| found)
}

/// How the subject and the name of a mail are written.
#[derive(Clone, Default)]
pub(crate) struct MailStyle {
    /// What stands before the subject, with the blank.
    prefix: String,
    encode: bool,
}

impl MailStyle {
    pub(crate) fn from_config(config: &ConfigSet) -> Self {
        let prefix = config.get("format.subjectprefix");
        let prefix = prefix.unwrap_or_else(|| "PATCH".into());
        Self {
            prefix: if prefix.is_empty() {
                prefix
            } else {
                format!("[{prefix}] ")
            },
            encode: config.get_bool("format.encodeemailheaders").unwrap_or(true),
        }
    }

    /// `--[no-]encode-email-headers`.
    pub(crate) fn set_encode(&mut self, encode: bool) {
        self.encode = encode;
    }
}

/// `commit` as a mail from `who`, without the first line. With `mboxrd` a line of the message
/// that could be taken for the start of a mail gets a `>`.
pub(crate) fn mail(commit: &Commit, who: &str, mboxrd: bool, style: &MailStyle) -> String {
    let message = commit.message.trim_start_matches('\n');
    let subject = subject_line(message);
    let body = message.split_once("\n\n").map_or("", |(_, rest)| rest);
    let body = body.trim_matches('\n');
    let mut text = mail_header::address("From", who, style.encode);
    text.push_str(&format!("Date: {}\n", rfc2822(&commit.author)));
    text.push_str(&mail_header::subject(&style.prefix, &subject, style.encode));
    if !(subject.is_ascii() && body.is_ascii()) {
        text.push_str(mail_header::MIME_8BIT);
    }
    text.push('\n');
    for line in body.lines() {
        if mboxrd && line.trim_start_matches('>').starts_with("From ") {
            text.push('>');
        }
        text.push_str(line);
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own() -> Vec<(String, String)> {
        let own = [("my", "%h"), ("mt", "tformat:%s"), ("short2", "x")];
        own.map(|(n, v)| (n.into(), v.into())).to_vec()
    }

    fn is(start: &str, want: &Pretty) -> bool {
        matches!(find(start, &own()), Some(Found::BuiltIn(p)) if p == *want)
    }

    #[test]
    fn the_shortest_name_counts() {
        assert!(is("fu", &Pretty::Full));
        assert!(is("fulle", &Pretty::Fuller));
        assert!(is("R", &Pretty::Raw));
        assert!(is("s", &Pretty::Short));
        assert!(matches!(find("re", &own()), Some(Found::Reference)));
        assert!(matches!(find("m", &own()), Some(Found::Own("%h"))));
        assert!(find("oneline ", &own()).is_none());
        assert!(find("x", &own()).is_none());
    }

    #[test]
    fn a_format_that_is_written_out_is_no_name() {
        assert_eq!(own_text("format:%s"), Some(Pretty::Format("%s".into())));
        assert_eq!(own_text("tformat:x"), Some(Pretty::TFormat("x".into())));
        assert_eq!(own_text("a%H"), Some(Pretty::TFormat("a%H".into())));
        assert_eq!(own_text("short"), None);
    }
}
