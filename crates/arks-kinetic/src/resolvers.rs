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
}

impl ResolverKind {
    pub fn parse(s: &str) -> Result<Self, KineticError> {
        match s.trim() {
            "sorted-lines" => Ok(Self::SortedLines),
            "json-object-merge" => Ok(Self::JsonObjectMerge),
            "union-lines" => Ok(Self::UnionLines),
            other => Err(KineticError::InvalidResolver(format!(
                "unknown resolver `{other}` (expected sorted-lines | json-object-merge | union-lines)"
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
            let kind_str = unquote_toml(rhs.trim())?;
            let kind = ResolverKind::parse(&kind_str)?;
            rules.push(ResolverRule { pattern, kind });
        }
        Ok(Self { rules })
    }

    /// Find the first matching resolver for repository-relative `path`.
    pub fn match_path(&self, path: &str) -> Option<ResolverKind> {
        self.rules
            .iter()
            .find(|r| glob_match(&r.pattern, path))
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
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut prev_escape = false;
    for (i, ch) in line.char_indices() {
        if ch == '"' && !prev_escape {
            in_quote = !in_quote;
        } else if ch == '#' && !in_quote {
            return &line[..i];
        }
        prev_escape = ch == '\\' && !prev_escape;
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

fn resolve_sorted_lines(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    // Require UTF-8 text on all present terms and no delete-vs-modify ambiguity.
    if adds.iter().any(Option::is_none) {
        return None;
    }
    let mut counts: BTreeMap<String, isize> = BTreeMap::new();
    for bytes in adds.iter().flatten() {
        let text = std::str::from_utf8(bytes).ok()?;
        let uniq: BTreeSet<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        for line in uniq {
            *counts.entry(line.to_string()).or_insert(0) += 1;
        }
    }
    for bytes in removes.iter().flatten() {
        let text = std::str::from_utf8(bytes).ok()?;
        let uniq: BTreeSet<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        for line in uniq {
            *counts.entry(line.to_string()).or_insert(0) -= 1;
        }
    }
    let mut out = String::new();
    for (line, count) in counts {
        if count > 0 {
            out.push_str(&line);
            out.push('\n');
        }
    }
    Some(out.into_bytes())
}

fn resolve_union_lines(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    if adds.iter().any(Option::is_none) {
        return None;
    }
    let mut base_counts: BTreeMap<String, usize> = BTreeMap::new();
    for bytes in removes.iter().flatten() {
        let text = std::str::from_utf8(bytes).ok()?;
        for line in text.lines() {
            *base_counts.entry(line.to_string()).or_insert(0) += 1;
        }
    }
    // Preserve first-seen order across positive terms, dropping lines explicitly deleted
    // relative to base terms.
    let mut add_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut ordered: Vec<String> = Vec::new();
    for bytes in adds.iter().flatten() {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut local_seen = BTreeSet::new();
        for line in text.lines() {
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
            out.push('\n');
        }
    }
    Some(out.into_bytes())
}

fn resolve_json_object_merge(adds: &[Option<&[u8]>], removes: &[Option<&[u8]>]) -> Option<Vec<u8>> {
    // Support standard 3-way (`adds.len() == 2 && removes.len() == 1`) or iterative fold.
    if adds.len() != removes.len() + 1 || adds.iter().any(Option::is_none) {
        return None;
    }
    let mut current: Value = serde_json::from_slice(adds[0]?).ok()?;
    for i in 0..removes.len() {
        let base_val: Value = match removes[i] {
            Some(b) => serde_json::from_slice(b).ok()?,
            None => Value::Object(serde_json::Map::new()),
        };
        let side_val: Value = serde_json::from_slice(adds[i + 1]?).ok()?;
        current = merge_json_value(&base_val, &current, &side_val)?;
    }
    let mut formatted = serde_json::to_string_pretty(&current).ok()?;
    formatted.push('\n');
    Some(formatted.into_bytes())
}

fn merge_json_value(base: &Value, ours: &Value, theirs: &Value) -> Option<Value> {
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
