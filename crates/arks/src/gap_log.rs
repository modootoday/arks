//! Opt-in fail-open command-gap telemetry for the `arks` binary (`ARKS_GAP_LOG=1`).
//!
//! When enabled via `ARKS_GAP_LOG=1|true`, invocations ending with usage or
//! unsupported-option exit codes (`2` or `129`) append one scrubbed JSONL line
//! to `$ARKS_GAP_JOURNAL` (or `~/.local/state/arks/command-gaps.jsonl`).
//! All filesystem errors are silently ignored so CLI execution is never blocked.

use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const VALUE_FLAGS: &[&str] = &[
    "--token",
    "--password",
    "--secret",
    "--header",
    "-H",
    "--body",
    "-b",
    "--notes",
    "-n",
    "--title",
    "-t",
    "-R",
    "--repo",
    "-f",
    "--field",
    "-F",
    "--raw-field",
    "--input",
    "--jq",
    "-q",
    "--base",
    "--head",
    "--label",
    "--body-file",
    "-X",
    "-L",
];

fn is_enabled() -> bool {
    match env::var("ARKS_GAP_LOG") {
        Ok(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        Err(_) => false,
    }
}

fn resolve_journal_path() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("ARKS_GAP_JOURNAL") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(
        home.join(".local")
            .join("state")
            .join("arks")
            .join("command-gaps.jsonl"),
    )
}

fn extract_exit_code(code: ExitCode) -> Option<u8> {
    let dbg = format!("{code:?}");
    let digits_start = dbg.rfind(|c: char| c.is_ascii_digit())?;
    let mut start = digits_start;
    while start > 0 && dbg.as_bytes()[start - 1].is_ascii_digit() {
        start -= 1;
    }
    dbg[start..=digits_start].parse::<u8>().ok()
}

fn is_lower_ident(tok: &str) -> bool {
    !tok.is_empty()
        && tok
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && tok
            .bytes()
            .next()
            .map(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            .unwrap_or(false)
}

fn is_safe_flag_name(tok: &str) -> bool {
    tok.starts_with('-')
        && tok.len() >= 2
        && tok.is_ascii()
        && !tok.contains("://")
        && !tok.contains('\\')
        && !tok.contains('/')
}

pub(crate) fn normalize_shape(cmd: &str, args: &[String]) -> String {
    let mut out = vec!["arks".to_string()];
    let clean_cmd = cmd.trim();
    if is_lower_ident(clean_cmd) {
        out.push(clean_cmd.to_string());
    } else if !clean_cmd.is_empty() {
        out.push("<arg>".to_string());
    }

    let mut expect_arg = false;
    let mut kept_subcmd = false;
    let mut past_subcmds = false;

    for tok in args {
        if expect_arg {
            out.push("<arg>".to_string());
            expect_arg = false;
            past_subcmds = true;
            continue;
        }
        if tok.starts_with("--") {
            past_subcmds = true;
            if let Some((flag, _)) = tok.split_once('=') {
                if is_safe_flag_name(flag) {
                    out.push(format!("{flag}=<arg>"));
                } else {
                    out.push("<arg>".to_string());
                }
            } else if is_safe_flag_name(tok) {
                out.push(tok.to_string());
                if VALUE_FLAGS.contains(&tok.as_str()) {
                    expect_arg = true;
                }
            } else {
                out.push("<arg>".to_string());
            }
        } else if tok.starts_with('-') && tok.len() > 1 {
            past_subcmds = true;
            if is_safe_flag_name(tok) {
                out.push(tok.to_string());
                if VALUE_FLAGS.contains(&tok.as_str()) {
                    expect_arg = true;
                }
            } else {
                out.push("<arg>".to_string());
            }
        } else if !past_subcmds && !kept_subcmd && is_lower_ident(tok) {
            out.push(tok.to_string());
            kept_subcmd = true;
        } else {
            past_subcmds = true;
            out.push("<arg>".to_string());
        }
    }

    let mut collapsed: Vec<String> = Vec::with_capacity(out.len());
    for tok in out {
        if tok == "<arg>" {
            match collapsed.last_mut() {
                Some(last) if last == "<arg>" || last == "<args...>" => {
                    *last = "<args...>".to_string();
                    continue;
                }
                _ => {}
            }
        }
        collapsed.push(tok);
    }
    collapsed.join(" ")
}

fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;

    // Howard Hinnant civil-from-days conversion (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii() && !c.is_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out.push('"');
    out
}

pub(crate) fn record_failure_to_path(
    journal: &Path,
    enabled: bool,
    cmd: &str,
    args: &[String],
    code: ExitCode,
) {
    if !enabled {
        return;
    }
    let Some(exit_num) = extract_exit_code(code) else {
        return;
    };
    if exit_num != 2 && exit_num != 129 {
        return;
    }
    if cmd.trim().is_empty() {
        return;
    }

    let shape = normalize_shape(cmd, args);
    let line = format!(
        "{{\"ts\":{},\"cli\":\"arks\",\"surface\":\"arks\",\"peer_cli\":\"none\",\"source\":\"arks-error\",\"command_shape\":{},\"exit_code\":{},\"error_sig\":{},\"arks_version\":{},\"notes\":\"Native ARKS_GAP_LOG capture\"}}\n",
        json_escape(&utc_timestamp_now()),
        json_escape(&shape),
        exit_num,
        json_escape(&format!("exit_code_{exit_num}")),
        json_escape(env!("CARGO_PKG_VERSION")),
    );

    if let Some(parent) = journal.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(journal) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Fail-open opt-in capture invoked after CLI command dispatch returns.
pub fn maybe_record_failure(cmd: &str, args: &[String], code: ExitCode) {
    if !is_enabled() {
        return;
    }
    let Some(journal) = resolve_journal_path() else {
        return;
    };
    record_failure_to_path(&journal, true, cmd, args, code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_shape_scrubs_secrets_and_collapses_consecutive_args() {
        let args: Vec<String> = [
            "view",
            "47352509437",
            "--token",
            "ghp_SECRET1234567890",
            "--json",
            "bogusField",
            "extra1",
            "extra2",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let shape = normalize_shape("run", &args);
        assert_eq!(shape, "arks run view <arg> --token <arg> --json <args...>");
        assert!(!shape.contains("ghp_SECRET"));
        assert!(!shape.contains("47352509437"));
    }

    #[test]
    fn record_failure_to_path_writes_only_when_enabled_and_usage_or_unsupported() {
        let dir = std::env::temp_dir().join(format!("arks-gap-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let journal = dir.join("gaps.jsonl");

        let args = vec!["view".to_string(), "--unknown-flag".to_string()];

        // Disabled -> no file written.
        record_failure_to_path(&journal, false, "run", &args, ExitCode::from(2));
        assert!(!journal.exists());

        // Success exit code -> no file written.
        record_failure_to_path(&journal, true, "run", &args, ExitCode::SUCCESS);
        assert!(!journal.exists());

        // Enabled + exit code 2 and 129 -> appends two valid JSONL lines.
        record_failure_to_path(&journal, true, "run", &args, ExitCode::from(2));
        record_failure_to_path(&journal, true, "status", &args, ExitCode::from(129));

        let content = fs::read_to_string(&journal).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"source\":\"arks-error\""));
        assert!(lines[0].contains("\"exit_code\":2"));
        assert!(lines[0].contains("\"command_shape\":\"arks run view --unknown-flag\""));
        assert!(lines[1].contains("\"exit_code\":129"));

        let _ = fs::remove_dir_all(&dir);
    }
}
