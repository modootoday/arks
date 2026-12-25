//! Which filter a path has when it is written to the work tree, and what a
//! filter without a `smudge` command means (gitattributes(5), "filter").

use crate::error::RemoteError;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub(crate) fn attribute_filter_name(work: &Path, rel: &str) -> Option<String> {
    let attr = work.join(".gitattributes");
    let text = fs::read_to_string(attr).ok()?;
    let file = Path::new(rel)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let pattern = parts.next().unwrap_or("");
        let matches = pattern == "*"
            || pattern == rel
            || pattern == file
            || (pattern.starts_with("*.") && file.ends_with(&pattern[1..]));
        if !matches {
            continue;
        }
        for a in parts {
            if let Some(name) = a.strip_prefix("filter=") {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// A filter without a `smudge` command leaves the content as it is. When it
/// has another command and is required, that is a failure, as in Git.
///
/// Not yet as in Git: the program of `filter.<name>.process` is not run.
pub(crate) fn without_smudge_command(
    own: &HashMap<String, String>,
    rel: &str,
    name: &str,
    payload: &[u8],
) -> Result<Vec<u8>, RemoteError> {
    let value = |key: &str| own.get(&format!("filter.{name}.{key}"));
    let configured = ["clean", "smudge", "process"]
        .iter()
        .any(|key| value(key).is_some());
    let required = crate::filter_required(name, value("required").map(String::as_str))?;
    if !configured || !required {
        return Ok(payload.to_vec());
    }
    if value("process").is_some_and(|program| !program.is_empty()) {
        eprintln!("error: arks does not run process filters yet (filter.{name}.process)");
    }
    Err(RemoteError::Msg(format!(
        "fatal: {rel}: smudge filter {name} failed"
    )))
}
