//! `filter.<name>.required`, read as Git reads a boolean.

use crate::error::RemoteError;

/// Whether the filter `name` is required, `value` being its configuration.
/// A value that is no boolean ends the command, as in Git.
///
/// For the crates of this workspace, not part of the published API.
#[doc(hidden)]
pub fn filter_required(name: &str, value: Option<&str>) -> Result<bool, RemoteError> {
    let Some(value) = value else {
        return Ok(false);
    };
    parse(value).ok_or_else(|| {
        RemoteError::Msg(format!(
            "fatal: bad boolean config value '{value}' for 'filter.{name}.required'"
        ))
    })
}

/// git-config(1), "Values": a word, or an integer with an optional unit.
fn parse(value: &str) -> Option<bool> {
    let lower = value.to_ascii_lowercase();
    match lower.as_str() {
        "true" | "yes" | "on" => return Some(true),
        "false" | "no" | "off" | "" => return Some(false),
        _ => {}
    }
    let number = lower.trim_start();
    let number = number.strip_prefix(['+', '-']).unwrap_or(number);
    let (digits, unit) = match number.as_bytes().last()? {
        b'k' => (&number[..number.len() - 1], 1 << 10),
        b'm' => (&number[..number.len() - 1], 1 << 20),
        b'g' => (&number[..number.len() - 1], 1 << 30),
        _ => (number, 1u64),
    };
    if !digits.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let size = if let Some(hex) = digits.strip_prefix("0x") {
        if hex.starts_with('+') {
            return None;
        }
        u64::from_str_radix(hex, 16)
    } else if digits.starts_with('0') {
        u64::from_str_radix(digits, 8)
    } else {
        digits.parse()
    };
    let size = size.ok()?.checked_mul(unit)?;
    (size <= i32::MAX as u64).then_some(size != 0)
}

#[cfg(test)]
mod tests {
    use super::parse;

    /// The answers of `git config --type=bool` 2.43.0.
    #[test]
    fn values_are_read_as_git_reads_them() {
        for v in [
            "true", "YES", "on", "1", "2", "-1", "+3", " 4", "1k", "0x10", "010", "1G",
        ] {
            assert_eq!(parse(v), Some(true), "{v:?}");
        }
        for v in ["false", "No", "off", "0", "", "0k", "0x0", "-0"] {
            assert_eq!(parse(v), Some(false), "{v:?}");
        }
        for v in [
            "maybe",
            "true ",
            "1x",
            "08",
            "0x",
            "k",
            "-",
            "2g",
            "99999999999",
            "1.5",
            "+-1",
        ] {
            assert_eq!(parse(v), None, "{v:?}");
        }
    }
}
