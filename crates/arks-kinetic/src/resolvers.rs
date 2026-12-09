//! Pluggable deterministic conflict resolvers (`.arks/resolvers.toml`).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §4.3.
//! Resolvers run deterministically inside `K-Merge` before falling back to
//! algebraic hunk conflict markers. If a resolver encounters a true semantic
//! contradiction, it returns `Ok(None)` so the algebraic conflict lattice
//! preserves all sides losslessly.

use crate::error::KineticError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Built-in deterministic conflict resolver algorithms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolverKind {
    /// Merge unique non-empty lines in deterministic sorted order (useful for
    /// import lists, `.gitignore`, codeowners, or sorted manifest lists).
    SortedLines,
    /// Recursive JSON object key merge: disjoint key additions/updates across
    /// sides merge cleanly; conflicting modifications to the same leaf key
    /// return `None` to fall back to algebraic conflict.
    JsonObjectMerge,
    /// Set-union of line additions relative to base while applying explicit
    /// deletions that no other side modified.
    UnionLines,
    /// Syntax/AST-aware semantic 3-way and N-way merge powered by `tree-sitter`
    /// (Rust, Python, TypeScript/TSX/JS, Go, JSON). Fails closed (`None`) on
    /// overlapping symbol edits or syntax errors so `G57` conflict lattice takes over.
    AstMerge,
}

impl ResolverKind {
    pub fn parse(s: &str) -> Result<Self, KineticError> {
        match s.trim() {
            "sorted-lines" => Ok(Self::SortedLines),
            "json-object-merge" => Ok(Self::JsonObjectMerge),
            "union-lines" => Ok(Self::UnionLines),
            "ast-merge" => Ok(Self::AstMerge),
            other => Err(KineticError::InvalidResolver(format!(
                "unknown resolver `{other}` (expected sorted-lines | json-object-merge | union-lines | ast-merge)"
            ))),
        }
    }
}

/// One path-glob rule binding files to a deterministic resolver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolverRule {
    pub pattern: String,
    pub kind: ResolverKind,
}

/// Registry of deterministic resolvers loaded from `.arks/resolvers.toml` or code.
#[derive(Debug, Clone, Default)]
pub struct ResolverRegistry {
    rules: Vec<ResolverRule>,
}

impl ResolverRegistry {
    pub fn new(rules: Vec<ResolverRule>) -> Self {
        Self { rules }
    }

    /// Construct a registry enabling AST-aware semantic `K-Merge` across all
    /// built-in `tree-sitter` languages (Rust, Python, TypeScript/TSX/JS, Go, JSON).
    pub fn with_ast_merge() -> Self {
        let patterns = [
            "*.rs", "*.py", "*.ts", "*.mts", "*.cts", "*.tsx", "*.js", "*.mjs", "*.cjs", "*.jsx",
            "*.go", "*.json",
        ];
        Self {
            rules: patterns
                .into_iter()
                .map(|p| ResolverRule {
                    pattern: p.to_string(),
                    kind: ResolverKind::AstMerge,
                })
                .collect(),
        }
    }

    pub fn rules(&self) -> &[ResolverRule] {
        &self.rules
    }

    pub fn add_rule(&mut self, pattern: impl Into<String>, kind: ResolverKind) {
        self.rules.push(ResolverRule {
            pattern: pattern.into(),
            kind,
        });
    }

    /// Parse a minimal `.arks/resolvers.toml` document.
    ///
    /// Supported syntax:
    /// ```toml
    /// [resolvers]
    /// "package.json" = "json-object-merge"
    /// "*.gitignore" = "sorted-lines"
    /// "*.rs" = "ast-merge"
    /// ```
    pub fn parse_toml(input: &str) -> Result<Self, KineticError> {
        let mut rules = Vec::new();
        let mut in_section = false;
        for (idx, raw_line) in input.lines().enumerate() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let sec = line[1..line.len() - 1].trim();
                in_section = sec == "resolvers";
                continue;
            }
            if !in_section {
                continue;
            }
            let Some((lhs, rhs)) = line.split_once('=') else {
                return Err(KineticError::InvalidResolver(format!(
                    "line {}: expected `pattern = \"resolver\"`",
                    idx + 1
                )));
            };
            let pattern = unquote_toml(lhs.trim())?;
            if pattern.is_empty() {
                return Err(KineticError::InvalidResolver(format!(
                    "line {}: empty path pattern",
                    idx + 1
                )));
            }
            let kind_str = unquote_toml(rhs.trim())?;
            let kind = ResolverKind::parse(&kind_str)?;
            rules.push(ResolverRule { pattern, kind });
        }
        Ok(Self { rules })
    }

    /// Find the first matching resolver for repository-relative `path`.
    pub fn match_path(&self, path: &str) -> Option<ResolverKind> {
        let basename = path.rsplit('/').next().unwrap_or(path);
        self.rules
            .iter()
            .find(|r| {
                glob_match(&r.pattern, path)
                    || (!r.pattern.contains('/') && glob_match(&r.pattern, basename))
            })
            .map(|r| r.kind)
    }

    /// Attempt deterministic resolution of a blob conflict expression (`adds` and `removes`).
    ///
    /// Returns `Ok(Some(merged_bytes))` when cleanly resolved, or `Ok(None)` when
    /// no rule matches or a semantic contradiction requires algebraic conflict markers.
    pub fn try_resolve(
        &self,
        path: &str,
        adds: &[Option<&[u8]>],
        removes: &[Option<&[u8]>],
    ) -> Result<Option<Vec<u8>>, KineticError> {
        let Some(kind) = self.match_path(path) else {
            return Ok(None);
        };
        match kind {
            ResolverKind::SortedLines => Ok(resolve_sorted_lines(adds, removes)),
            ResolverKind::UnionLines => Ok(resolve_union_lines(adds, removes)),
            ResolverKind::JsonObjectMerge => Ok(resolve_json_object_merge(adds, removes)),
            ResolverKind::AstMerge => Ok(crate::ast_merge::merge_ast_semantic(path, adds, removes)),
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double_quote = false;
    let mut in_single_quote = false;
    let mut prev_escape = false;
    for (i, ch) in line.char_indices() {
        if in_single_quote {
            if ch == '\'' {
                in_single_quote = false;
            }
            continue;
        }
        if in_double_quote {
            if ch == '"' && !prev_escape {
                in_double_quote = false;
            }
            prev_escape = ch == '\\' && !prev_escape;
            continue;
        }
        match ch {
            '"' => {
                in_double_quote = true;
                prev_escape = false;
            }
            '\'' => in_single_quote = true,
            '#' => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote_toml(s: &str) -> Result<String, KineticError> {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        Ok(s[1..s.len() - 1].to_string())
    } else if !s.is_empty() && !s.contains(char::is_whitespace) {
        Ok(s.to_string())
    } else {
        Err(KineticError::InvalidResolver(format!(
            "invalid TOML string `{s}`"
        )))
    }
}

/// Simple `*` / `**` / `?` path glob matcher (POSIX `/` separators).
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = path.as_bytes();
    glob_rec(pat, txt)
}

fn glob_rec(pat: &[u8], txt: &[u8]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;
    let mut star_cross_slash = false;

    while t < txt.len() {
        if p + 1 < pat.len() && pat[p] == b'*' && pat[p + 1] == b'*' {
            p += 2;
            if p < pat.len() && pat[p] == b'/' {
                p += 1;
            }
            star_p = Some(p);
            star_t = t;
            star_cross_slash = true;
        } else if p < pat.len() && pat[p] == b'*' {
            p += 1;
            star_p = Some(p);
            star_t = t;
            star_cross_slash = false;
        } else if p < pat.len() && (pat[p] == b'?' && txt[t] != b'/' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            if !star_cross_slash && txt[star_t] == b'/' {
                return false;
            }
            star_t += 1;
            t = star_t;
            p = sp;
        } else {
            return false;
        }
    }

    while p < pat.len() && pat[p] == b'*' {
        p += 1;
    }
    p == pat.len()
}

pub(crate) fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

fn uses_pure_crlf(bytes: &[u8]) -> bool {
    let mut saw_lf = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            saw_lf = true;
            if i == 0 || bytes[i - 1] != b'\r' {
                return false;
            }
        }
    }
    saw_lf
}

pub(crate) fn detect_line_ending(adds: &[Option<&[u8]>]) -> &'static str {
    let mut saw_any_newline = false;
    for bytes in adds.iter().flatten() {
        let clean = strip_utf8_bom(bytes);
        if clean.contains(&b'\n') {
            saw_any_newline = true;
            if !uses_pure_crlf(clean) {
                return "\n";
            }
        }
    }
    if saw_any_newline { "\r\n" } else { "\n" }
}

fn split_normalized_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(|line| line.trim_end_matches('\r'))
}

fn resolve_sorted_lines(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    // Require non-empty UTF-8 text on all present terms and no delete-vs-modify ambiguity.
    if adds.is_empty() || adds.iter().any(Option::is_none) {
        return None;
    }
    let eol = detect_line_ending(adds);
    let mut counts: BTreeMap<String, isize> = BTreeMap::new();
    for bytes in adds.iter().flatten() {
        let text = std::str::from_utf8(strip_utf8_bom(bytes)).ok()?;
        let uniq: BTreeSet<&str> = split_normalized_lines(text)
            .filter(|l| !l.trim().is_empty())
            .collect();
        for line in uniq {
            *counts.entry(line.to_string()).or_insert(0) += 1;
        }
    }
    for bytes in removes.iter().flatten() {
        let text = std::str::from_utf8(strip_utf8_bom(bytes)).ok()?;
        let uniq: BTreeSet<&str> = split_normalized_lines(text)
            .filter(|l| !l.trim().is_empty())
            .collect();
        for line in uniq {
            *counts.entry(line.to_string()).or_insert(0) -= 1;
        }
    }
    let mut out = String::new();
    for (line, count) in counts {
        if count > 0 {
            out.push_str(&line);
            out.push_str(eol);
        }
    }
    Some(out.into_bytes())
}

fn resolve_union_lines(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    if adds.is_empty() || adds.iter().any(Option::is_none) {
        return None;
    }
    let eol = detect_line_ending(adds);
    let mut base_counts: BTreeMap<String, usize> = BTreeMap::new();
    for bytes in removes.iter().flatten() {
        let text = std::str::from_utf8(strip_utf8_bom(bytes)).ok()?;
        let mut local_seen = BTreeSet::new();
        for line in split_normalized_lines(text) {
            if local_seen.insert(line) {
                *base_counts.entry(line.to_string()).or_insert(0) += 1;
            }
        }
    }
    // Preserve first-seen order across positive terms, dropping lines explicitly deleted
    // relative to base terms.
    let mut add_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut ordered: Vec<String> = Vec::new();
    for bytes in adds.iter().flatten() {
        let text = std::str::from_utf8(strip_utf8_bom(bytes)).ok()?;
        let mut local_seen = BTreeSet::new();
        for line in split_normalized_lines(text) {
            let owned = line.to_string();
            if local_seen.insert(owned.clone()) {
                if !add_counts.contains_key(&owned) {
                    ordered.push(owned.clone());
                }
                *add_counts.entry(owned).or_insert(0) += 1;
            }
        }
    }
    let mut out = String::new();
    for line in ordered {
        let a = add_counts.get(&line).copied().unwrap_or(0);
        let r = base_counts.get(&line).copied().unwrap_or(0);
        if a > r {
            out.push_str(&line);
            out.push_str(eol);
        }
    }
    Some(out.into_bytes())
}

fn resolve_json_object_merge(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    // Support standard 3-way (`adds.len() == 2 && removes.len() == 1`) or iterative fold.
    if adds.is_empty() || adds.len() != removes.len() + 1 || adds.iter().any(Option::is_none) {
        return None;
    }
    let eol = detect_line_ending(adds);
    let first_clean = strip_utf8_bom(adds[0]?);
    if first_clean.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let mut current: Value = serde_json::from_slice(first_clean).ok()?;
    for i in 0..removes.len() {
        let base_val: Value = match removes[i] {
            Some(b) => {
                let clean = strip_utf8_bom(b);
                if clean.iter().all(u8::is_ascii_whitespace) {
                    Value::Object(serde_json::Map::new())
                } else {
                    serde_json::from_slice(clean).ok()?
                }
            }
            None => Value::Object(serde_json::Map::new()),
        };
        let side_clean = strip_utf8_bom(adds[i + 1]?);
        if side_clean.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        let side_val: Value = serde_json::from_slice(side_clean).ok()?;
        current = merge_json_value(&base_val, &current, &side_val)?;
    }
    let mut formatted = serde_json::to_string_pretty(&current).ok()?;
    formatted.push('\n');
    if eol == "\r\n" {
        formatted = formatted.replace('\n', "\r\n");
    }
    Some(formatted.into_bytes())
}

pub(crate) fn merge_json_value(base: &Value, ours: &Value, theirs: &Value) -> Option<Value> {
    if ours == theirs {
        return Some(ours.clone());
    }
    if ours == base {
        return Some(theirs.clone());
    }
    if theirs == base {
        return Some(ours.clone());
    }
    match (base, ours, theirs) {
        (Value::Object(b), Value::Object(o), Value::Object(t)) => {
            let mut keys: BTreeSet<&String> = BTreeSet::new();
            keys.extend(b.keys());
            keys.extend(o.keys());
            keys.extend(t.keys());
            let mut out = serde_json::Map::new();
            for key in keys {
                match (b.get(key), o.get(key), t.get(key)) {
                    (_, Some(ov), Some(tv)) if ov == tv => {
                        out.insert(key.clone(), ov.clone());
                    }
                    (Some(bv), Some(ov), Some(tv)) => {
                        let merged = merge_json_value(bv, ov, tv)?;
                        out.insert(key.clone(), merged);
                    }
                    (None, Some(ov), None) => {
                        out.insert(key.clone(), ov.clone());
                    }
                    (None, None, Some(tv)) => {
                        out.insert(key.clone(), tv.clone());
                    }
                    (Some(bv), Some(ov), None) if bv == ov => {
                        // Deleted on theirs, unchanged on ours -> delete.
                    }
                    (Some(bv), None, Some(tv)) if bv == tv => {
                        // Deleted on ours, unchanged on theirs -> delete.
                    }
                    (Some(_), None, None) => {
                        // Deleted on both sides -> delete.
                    }
                    _ => return None,
                }
            }
            Some(Value::Object(out))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_lines_handles_crlf_mixed_eol_and_trailing_cr() {
        let mut reg = ResolverRegistry::default();
        reg.add_rule("*.gitignore", ResolverKind::SortedLines);

        // Pure CRLF across both sides preserves CRLF cleanly without stray \r duplicates.
        let base = b"target/\r\n";
        let ours = b"target/\r\ndist/\r\n";
        let theirs = b"target/\r\nbuild/\r\n";
        let merged = reg
            .try_resolve(".gitignore", &[Some(ours), Some(theirs)], &[Some(base)])
            .expect("resolve")
            .expect("merged");
        assert_eq!(merged, b"build/\r\ndist/\r\ntarget/\r\n");

        // Mixed CRLF + LF (and standalone trailing \r) deduplicates and normalizes to LF.
        let mixed_base = b"target/\r\n";
        let mixed_ours = b"target/\ndist/\r";
        let mixed_theirs = b"target/\r\nbuild/\r\n";
        let merged_mixed = reg
            .try_resolve(
                ".gitignore",
                &[Some(mixed_ours), Some(mixed_theirs)],
                &[Some(mixed_base)],
            )
            .expect("resolve")
            .expect("merged");
        assert_eq!(merged_mixed, b"build/\ndist/\ntarget/\n");
    }

    #[test]
    fn json_object_merge_handles_crlf_bom_and_empty_inputs() {
        let mut reg = ResolverRegistry::default();
        reg.add_rule("package.json", ResolverKind::JsonObjectMerge);

        // Pure CRLF + UTF-8 BOM merges disjoint keys cleanly and preserves CRLF.
        let base = b"\xEF\xBB\xBF{\r\n  \"a\": 1\r\n}\r\n";
        let ours = b"\xEF\xBB\xBF{\r\n  \"a\": 1,\r\n  \"b\": 2\r\n}\r\n";
        let theirs = b"{\r\n  \"a\": 1,\r\n  \"c\": 3\r\n}\r\n";
        let merged = reg
            .try_resolve("package.json", &[Some(ours), Some(theirs)], &[Some(base)])
            .expect("resolve")
            .expect("json merge");
        assert!(merged.windows(2).any(|w| w == b"\r\n"));
        assert!(!merged.starts_with(b"\xEF\xBB\xBF"));
        let val: Value = serde_json::from_slice(&merged).expect("valid json");
        assert_eq!(val["a"], 1);
        assert_eq!(val["b"], 2);
        assert_eq!(val["c"], 3);

        // Empty/whitespace-only base allows disjoint JSON additions to merge cleanly.
        let empty_base = b"   \r\n\t\r\n";
        let add_ours = b"{\"x\": true}\n";
        let add_theirs = b"{\"y\": false}\n";
        let merged_empty_base = reg
            .try_resolve(
                "package.json",
                &[Some(add_ours), Some(add_theirs)],
                &[Some(empty_base)],
            )
            .expect("resolve")
            .expect("empty base merge");
        let v2: Value = serde_json::from_slice(&merged_empty_base).expect("valid json");
        assert_eq!(v2["x"], true);
        assert_eq!(v2["y"], false);

        // Empty or whitespace-only positive side returns None gracefully without panicking.
        assert!(
            reg.try_resolve(
                "package.json",
                &[Some(b"   \r\n"), Some(b"{\"a\": 1}")],
                &[Some(b"{}")],
            )
            .expect("no error")
            .is_none()
        );
        assert!(
            reg.try_resolve("package.json", &[], &[])
                .expect("no error")
                .is_none()
        );
    }

    #[test]
    fn empty_whitespace_and_duplicate_base_edge_cases() {
        let mut reg = ResolverRegistry::default();
        reg.add_rule("*.list", ResolverKind::SortedLines);
        reg.add_rule("*.union", ResolverKind::UnionLines);

        // Empty and whitespace-only inputs produce empty clean bytes without panicking.
        let ws = b"   \r\n\t\n  ";
        let sorted_ws = reg
            .try_resolve("a.list", &[Some(ws), Some(b"")], &[Some(b"")])
            .expect("resolve")
            .expect("clean empty");
        assert!(sorted_ws.is_empty());

        let union_empty = reg
            .try_resolve("a.union", &[Some(b""), Some(b"")], &[Some(b"")])
            .expect("resolve")
            .expect("clean empty");
        assert!(union_empty.is_empty());

        // Duplicate lines in base must not over-decrement surviving lines in union-lines.
        let base = b"dup\r\ndup\r\nkeep\r\n";
        let ours = b"dup\r\nkeep\r\nfrom-ours\r\n";
        let theirs = b"dup\r\nkeep\r\nfrom-theirs\r\n";
        let merged = reg
            .try_resolve("a.union", &[Some(ours), Some(theirs)], &[Some(base)])
            .expect("resolve")
            .expect("union merge");
        assert_eq!(merged, b"dup\r\nkeep\r\nfrom-ours\r\nfrom-theirs\r\n");

        // TOML parsing handles empty/CRLF/single-quoted `#` and rejects empty patterns.
        assert!(
            ResolverRegistry::parse_toml("   \r\n# only comment\r\n")
                .expect("empty toml")
                .rules()
                .is_empty()
        );
        let parsed =
            ResolverRegistry::parse_toml("[resolvers]\r\n'*#*.list' = 'sorted-lines' # ok\r\n")
                .expect("single-quoted hash");
        assert_eq!(
            parsed.match_path("foo#bar.list"),
            Some(ResolverKind::SortedLines)
        );
        assert!(ResolverRegistry::parse_toml("[resolvers]\n\"\" = \"sorted-lines\"\n").is_err());
    }
}
