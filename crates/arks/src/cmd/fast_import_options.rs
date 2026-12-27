//! What a `fast-import` stream asks for before its first command: `feature` and `option git`.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, sections "Options", "feature" and "option".
//! The names that are known, and what is refused, are in [[sot:root/cli-surface]].

use crate::cmd::fast_import_ident::DateFormat;
use crate::cmd::fast_import_signatures::Signed;
use crate::error::{CliError, CliResult};

/// The settings of one import, from the command line and from the stream.
#[derive(Default)]
pub(super) struct Settings {
    pub(super) force: bool,
    /// The stream has to end with `done`.
    pub(super) must_be_done: bool,
    pub(super) stats: bool,
    pub(super) quiet: bool,
    pub(super) dates: DateFormat,
    /// `--date-format` was given: it counts more than the one in the stream.
    dates_are_fixed: bool,
    pub(super) signed_commits: Signed,
    pub(super) signed_tags: Signed,
}

impl Settings {
    pub(super) fn from_command_line(args: &[String]) -> CliResult<Self> {
        let mut settings = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let format = if arg == "--date-format" {
                let why = "error: option `date-format' requires a value";
                let value = args.next().ok_or_else(|| CliError::Exit(129, why.into()))?;
                Some(value.as_str())
            } else {
                arg.strip_prefix("--date-format=")
            };
            if let Some(name) = format {
                settings.dates = DateFormat::named(name)?;
                settings.dates_are_fixed = true;
                continue;
            }
            if let Some((signed, what, inline)) = settings.signed(arg.strip_prefix("--")) {
                let value = match inline {
                    Some(value) => value,
                    None => args.next().ok_or_else(|| {
                        let why = format!("error: option `signed-{what}' requires a value");
                        CliError::Exit(129, why)
                    })?,
                };
                signed.set(what, value, false)?;
                continue;
            }
            match arg.as_str() {
                "--force" => settings.force = true,
                "--done" => settings.must_be_done = true,
                "--stats" => settings.stats = true,
                "--quiet" => settings.quiet = true,
                other => match other.strip_prefix("--") {
                    Some(option) if of_the_pack(option) => settings.option(option)?,
                    _ => return Err(wrong_usage(other)),
                },
            }
        }
        Ok(settings)
    }

    /// The setting of `signed-commits` or `signed-tags`, which of them it is, and the value.
    fn signed<'a>(
        &mut self,
        option: Option<&'a str>,
    ) -> Option<(&mut Signed, &'static str, Option<&'a str>)> {
        let option = option?;
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        match name {
            "signed-commits" => Some((&mut self.signed_commits, "commits", value)),
            "signed-tags" => Some((&mut self.signed_tags, "tags", value)),
            _ => None,
        }
    }

    /// Follow a `feature` or `option` line. `false`: the line is neither. `begun`: a command
    /// came before it, after which both are refused, known or not.
    pub(super) fn read(&mut self, line: &str, begun: bool) -> CliResult<bool> {
        let too_late = |kind: &str, what: &str| {
            CliError::fatal(format!("got {kind} command '{what}' after data command"))
        };
        if let Some(feature) = line.strip_prefix("feature ") {
            if begun {
                return Err(too_late("feature", feature));
            }
            self.feature(feature)?;
        } else if let Some(option) = line.strip_prefix("option git ") {
            if begun {
                return Err(too_late("option", option));
            }
            self.option(option)?;
        } else if !line.starts_with("option ") {
            return Ok(false);
        }
        // An option for another program than git is not for us.
        Ok(true)
    }

    fn feature(&mut self, feature: &str) -> CliResult<()> {
        let (name, value) = match feature.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (feature, None),
        };
        match (name, value) {
            ("done", None) => self.must_be_done = true,
            ("force", None) => self.force = true,
            ("date-format", Some(format)) => {
                let format = DateFormat::named(format)?;
                if !self.dates_are_fixed {
                    self.dates = format;
                }
            }
            // They say how marks files are found and which commands may follow. A command that
            // is not supported ends the import when it comes.
            (
                "relative-marks" | "no-relative-marks" | "get-mark" | "cat-blob" | "ls" | "notes",
                None,
            ) => {}
            ("export-marks", Some(_)) => return Err(unsafe_feature(feature)),
            (
                "import-marks"
                | "import-marks-if-exists"
                | "rewrite-submodules-from"
                | "rewrite-submodules-to",
                Some(_),
            ) => return Err(unsafe_feature(name)),
            _ => {
                return Err(CliError::fatal(format!(
                    "this version of fast-import does not support feature {feature}."
                )));
            }
        }
        Ok(())
    }

    fn option(&mut self, option: &str) -> CliResult<()> {
        if let Some((signed, what, Some(value))) = self.signed(Some(option)) {
            return signed.set(what, value, true);
        }
        let unknown = || {
            CliError::fatal(format!(
                "this version of fast-import does not support option: {option}"
            ))
        };
        let Some((name, value)) = option.split_once('=') else {
            match option {
                "quiet" => self.quiet = true,
                "stats" => self.stats = true,
                "allow-unsafe-features" => {}
                _ => return Err(unknown()),
            }
            return Ok(());
        };
        // They shape the pack that git writes; here only their values are checked.
        let is_number = match name {
            "depth" => {
                let depth = whole_number(value);
                if depth.is_some_and(|depth| depth > MAX_DEPTH) {
                    return Err(CliError::fatal(format!(
                        "--depth cannot exceed {MAX_DEPTH}"
                    )));
                }
                depth.is_some()
            }
            "active-branches" => whole_number(value).is_some(),
            "max-pack-size" | "big-file-threshold" => size(value).is_some(),
            "export-pack-edges" => {
                return Err(CliError::fatal(format!(
                    "option '{name}' forbidden in input without --allow-unsafe-features"
                )));
            }
            _ => return Err(unknown()),
        };
        if !is_number {
            return Err(CliError::fatal(format!(
                "--{name}: argument must be a non-negative integer"
            )));
        }
        Ok(())
    }
}

/// Whether an option shapes the pack that git writes.
fn of_the_pack(option: &str) -> bool {
    let shapes = [
        "depth",
        "active-branches",
        "max-pack-size",
        "big-file-threshold",
    ];
    let name = option.split_once('=').map(|(name, _)| name);
    name.is_some_and(|name| shapes.contains(&name))
}

fn wrong_usage(arg: &str) -> CliError {
    let usage = "usage: git fast-import [<options>]";
    CliError::Exit(
        129,
        match arg.strip_prefix("--") {
            Some(name) => format!("error: unknown option `{name}'\n{usage}"),
            None if arg.len() > 1 && arg.starts_with('-') => {
                format!("error: unknown switch `{}'\n{usage}", &arg[1..])
            }
            None => usage.into(),
        },
    )
}

/// The longest chain of deltas that a pack may have.
const MAX_DEPTH: u64 = 8191;

fn unsafe_feature(what: &str) -> CliError {
    CliError::fatal(format!(
        "feature '{what}' forbidden in input without --allow-unsafe-features"
    ))
}

/// The digits of a number that may be octal (`010`) or hexadecimal (`0x10`), and their base.
fn digits(text: &str) -> Option<(&str, u32)> {
    let text = text.trim_ascii_start();
    let text = text.strip_prefix('+').unwrap_or(text);
    let hexadecimal = text.strip_prefix("0x").or(text.strip_prefix("0X"));
    let (digits, base) = match hexadecimal {
        Some(rest) => (rest, 16),
        None if text.starts_with('0') => (text, 8),
        None => (text, 10),
    };
    (!digits.is_empty() && digits.chars().all(|c| c.is_digit(base))).then_some((digits, base))
}

/// A number; one that is too large counts as the largest.
fn whole_number(text: &str) -> Option<u64> {
    let (digits, base) = digits(text)?;
    Some(u64::from_str_radix(digits, base).unwrap_or(u64::MAX))
}

/// A number of bytes, with the unit `k`, `m` or `g` if there is one.
fn size(text: &str) -> Option<u64> {
    let (number, unit) = match text.chars().last()?.to_ascii_lowercase() {
        'k' => (&text[..text.len() - 1], 1 << 10),
        'm' => (&text[..text.len() - 1], 1 << 20),
        'g' => (&text[..text.len() - 1], 1 << 30),
        _ => (text, 1),
    };
    let (digits, base) = digits(number)?;
    u64::from_str_radix(digits, base).ok()?.checked_mul(unit)
}
