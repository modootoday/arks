//! `packed-refs` parser and atomic filter rewrite helpers.

use crate::RefsError;
use arks_oid::Oid;
use std::collections::HashMap;
use std::path::Path;

/// Parse raw `packed-refs` text into a `refname -> Oid` map.
///
/// Peeled lines (`^<oid>`, the object an annotated tag preceding it peels to;
/// gitrepository-layout `packed-refs`, git `refs/packed-backend.c`) are
/// validated and omitted from the map.
pub fn parse_packed_refs(data: &str) -> Result<HashMap<String, Oid>, RefsError> {
    let mut map = HashMap::new();
    for line in data.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(peeled) = line.strip_prefix('^') {
            Oid::from_hex(peeled.trim())
                .map_err(|e| RefsError::Corrupt(format!("packed-refs bad peeled oid: {e}")))?;
            continue;
        }
        // Legacy arks fixture shape `<oid>^{}` (not written by stock git).
        if line.ends_with("^{}") {
            continue;
        }
        let Some((oid_hex, refname)) = line.split_once(char::is_whitespace) else {
            return Err(RefsError::Corrupt(format!(
                "packed-refs line missing refname: {line}"
            )));
        };
        let oid_hex = oid_hex.trim();
        let refname = refname.trim();
        if refname.is_empty() {
            return Err(RefsError::Corrupt("packed-refs empty refname".into()));
        }
        let oid = Oid::from_hex(oid_hex)
            .map_err(|e| RefsError::Corrupt(format!("packed-refs bad oid: {e}")))?;
        map.insert(refname.to_string(), oid);
    }
    Ok(map)
}

/// Read and parse `packed-refs` from disk.
pub fn read_packed_refs(path: &Path) -> Result<HashMap<String, Oid>, RefsError> {
    let data = std::fs::read_to_string(path).map_err(|e| RefsError::Io(e.to_string()))?;
    parse_packed_refs(&data)
}

/// Produce updated `packed-refs` contents with `name` removed.
///
/// Preserves header comments (`# pack-refs with: ...`) and all non-matching
/// entries verbatim, while dropping BOTH the matching `<oid> <name>` line and
/// any immediately following `^<peeled_oid>` (or legacy `<oid>^{}`) line.
/// Returns `(rewritten_contents, removed_any)`.
pub fn filter_out_packed_ref(data: &str, name: &str) -> Result<(String, bool), RefsError> {
    filter_out_packed_refs(data, |refname| refname == name)
}

/// The same for every ref whose name is `gone`.
pub fn filter_out_packed_refs(
    data: &str,
    gone: impl Fn(&str) -> bool,
) -> Result<(String, bool), RefsError> {
    let mut out = String::with_capacity(data.len());
    let mut removed = false;
    let mut skip_peeled = false;

    for raw_line in data.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            skip_peeled = false;
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }
        if let Some(peeled) = line.strip_prefix('^') {
            Oid::from_hex(peeled.trim())
                .map_err(|e| RefsError::Corrupt(format!("packed-refs bad peeled oid: {e}")))?;
            if skip_peeled {
                skip_peeled = false;
                continue;
            }
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }
        if line.ends_with("^{}") {
            if skip_peeled {
                skip_peeled = false;
                continue;
            }
            out.push_str(raw_line);
            out.push('\n');
            continue;
        }

        skip_peeled = false;
        let Some((oid_hex, refname)) = line.split_once(char::is_whitespace) else {
            return Err(RefsError::Corrupt(format!(
                "packed-refs line missing refname: {line}"
            )));
        };
        let oid_hex = oid_hex.trim();
        let refname = refname.trim();
        if refname.is_empty() {
            return Err(RefsError::Corrupt("packed-refs empty refname".into()));
        }
        Oid::from_hex(oid_hex)
            .map_err(|e| RefsError::Corrupt(format!("packed-refs bad oid: {e}")))?;

        if gone(refname) {
            removed = true;
            skip_peeled = true;
            continue;
        }
        out.push_str(raw_line);
        out.push('\n');
    }

    Ok((out, removed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn parses_header_and_peel_skipped() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            "# pack-refs with: peeled\n\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa refs/heads/main\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb refs/tags/v1\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb^{{}}\n"
        )
        .unwrap();
        let map = read_packed_refs(f.path()).unwrap();
        assert_eq!(map.len(), 2);
        assert!(map.contains_key("refs/heads/main"));
    }

    #[test]
    fn stock_git_peeled_lines_are_skipped() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(
            f,
            "# pack-refs with: peeled fully-peeled sorted \n\
             aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa refs/heads/main\n\
             bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb refs/tags/v1\n\
             ^cccccccccccccccccccccccccccccccccccccccc\n"
        )
        .unwrap();
        let map = read_packed_refs(f.path()).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map["refs/tags/v1"].to_hex(), "b".repeat(40));
    }

    #[test]
    fn filter_out_drops_ref_and_following_peeled_line_preserving_header_and_others() {
        let input = "\
# pack-refs with: peeled fully-peeled sorted \n\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa refs/heads/main\n\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb refs/tags/v1\n\
^cccccccccccccccccccccccccccccccccccccccc\n\
dddddddddddddddddddddddddddddddddddddddd refs/tags/v2\n\
^eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n";

        let (filtered, removed) = filter_out_packed_ref(input, "refs/tags/v1").unwrap();
        assert!(removed);
        assert_eq!(
            filtered,
            "\
# pack-refs with: peeled fully-peeled sorted \n\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa refs/heads/main\n\
dddddddddddddddddddddddddddddddddddddddd refs/tags/v2\n\
^eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee\n"
        );
        let map = parse_packed_refs(&filtered).unwrap();
        assert!(!map.contains_key("refs/tags/v1"));
        assert_eq!(map["refs/heads/main"].to_hex(), "a".repeat(40));
        assert_eq!(map["refs/tags/v2"].to_hex(), "d".repeat(40));
    }
}
