//! Pure, WASM-compatible GitHub App Lease Guard and Policy/Evidence Gate rules.
//!
//! Zero filesystem access, zero blocking I/O, zero Kinetic dependency.
//! Implements the deterministic `.arks-app.toml` schema and JSON input/output
//! contract defined in `.spec/sot/github-app-integration.sot.md`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Top-level `.arks-app.toml` configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArksAppConfig {
    pub lease_guard: LeaseGuardConfig,
    pub policy_gate: PolicyGateConfig,
    pub ux: UxConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LeaseGuardConfig {
    pub enabled: bool,
    pub hot_files: Vec<String>,
    pub fail_on_hot_file_collision: bool,
    /// Maximum concurrent open PRs allowed per target base branch (`0` = unlimited).
    pub max_concurrent_prs: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyGateConfig {
    pub enabled: bool,
    pub require_port_label: bool,
    pub port_label_prefix: String,
    pub require_port_waiver_for_none: bool,
    pub require_evidence_for_claimed: bool,
    pub min_body_length: usize,
    /// Glob patterns (`*`, `**`, `?`, or trailing `/`) that PRs must not modify.
    pub forbid_paths: Vec<String>,
    /// Maximum changed files allowed in a single PR (`0` = unlimited).
    pub max_changed_files: usize,
    /// Require PR titles to follow Conventional Commits (`type(scope): subject`).
    pub require_conventional_title: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UxConfig {
    pub sticky_comment: bool,
    pub auto_labels: bool,
    pub slash_commands: bool,
}

impl Default for LeaseGuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hot_files: vec![
                "Cargo.toml".into(),
                "Cargo.lock".into(),
                "package.json".into(),
                "package-lock.json".into(),
                "pnpm-lock.yaml".into(),
            ],
            fail_on_hot_file_collision: true,
            max_concurrent_prs: 0,
        }
    }
}

impl Default for PolicyGateConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            require_port_label: false,
            port_label_prefix: "port/".into(),
            require_port_waiver_for_none: true,
            require_evidence_for_claimed: true,
            min_body_length: 20,
            forbid_paths: Vec::new(),
            max_changed_files: 0,
            require_conventional_title: false,
        }
    }
}

impl Default for UxConfig {
    fn default() -> Self {
        Self {
            sticky_comment: true,
            auto_labels: false,
            slash_commands: false,
        }
    }
}

/// Deterministic parser for `.arks-app.toml` (`[section]` + `key = value`, including
/// multi-line string arrays). Unrecognized sections and keys are safely ignored for
/// forward compatibility.
pub fn parse_arks_app_toml(source: &str) -> ArksAppConfig {
    let mut cfg = ArksAppConfig::default();
    let mut section = String::new();
    let mut pending_array: Option<(String, String, String)> = None;

    for raw_line in source.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if let Some((arr_sec, arr_key, mut buf)) = pending_array.take() {
            buf.push(' ');
            buf.push_str(line);
            if has_closing_bracket(&buf) {
                apply_config_entry(&mut cfg, &arr_sec, &arr_key, &buf);
            } else {
                pending_array = Some((arr_sec, arr_key, buf));
            }
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();

        if val.starts_with('[') && !has_closing_bracket(val) {
            pending_array = Some((section.clone(), key.to_string(), val.to_string()));
            continue;
        }
        apply_config_entry(&mut cfg, &section, key, val);
    }

    if let Some((arr_sec, arr_key, buf)) = pending_array {
        apply_config_entry(&mut cfg, &arr_sec, &arr_key, &buf);
    }
    cfg
}

fn apply_config_entry(cfg: &mut ArksAppConfig, section: &str, key: &str, val: &str) {
    match section {
        "lease_guard" => match key {
            "enabled" => {
                if let Some(b) = parse_bool(val) {
                    cfg.lease_guard.enabled = b;
                }
            }
            "fail_on_hot_file_collision" => {
                if let Some(b) = parse_bool(val) {
                    cfg.lease_guard.fail_on_hot_file_collision = b;
                }
            }
            "hot_files" => cfg.lease_guard.hot_files = parse_string_array(val),
            "max_concurrent_prs" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.lease_guard.max_concurrent_prs = n;
                }
            }
            _ => {}
        },
        "policy_gate" => match key {
            "enabled" => {
                if let Some(b) = parse_bool(val) {
                    cfg.policy_gate.enabled = b;
                }
            }
            "require_port_label" => {
                if let Some(b) = parse_bool(val) {
                    cfg.policy_gate.require_port_label = b;
                }
            }
            "port_label_prefix" => {
                cfg.policy_gate.port_label_prefix = unquote_toml_string(val);
            }
            "require_port_waiver_for_none" => {
                if let Some(b) = parse_bool(val) {
                    cfg.policy_gate.require_port_waiver_for_none = b;
                }
            }
            "require_evidence_for_claimed" => {
                if let Some(b) = parse_bool(val) {
                    cfg.policy_gate.require_evidence_for_claimed = b;
                }
            }
            "min_body_length" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.policy_gate.min_body_length = n;
                }
            }
            "forbid_paths" => cfg.policy_gate.forbid_paths = parse_string_array(val),
            "max_changed_files" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.policy_gate.max_changed_files = n;
                }
            }
            "require_conventional_title" => {
                if let Some(b) = parse_bool(val) {
                    cfg.policy_gate.require_conventional_title = b;
                }
            }
            _ => {}
        },
        "ux" => match key {
            "sticky_comment" => {
                if let Some(b) = parse_bool(val) {
                    cfg.ux.sticky_comment = b;
                }
            }
            "auto_labels" => {
                if let Some(b) = parse_bool(val) {
                    cfg.ux.auto_labels = b;
                }
            }
            "slash_commands" => {
                if let Some(b) = parse_bool(val) {
                    cfg.ux.slash_commands = b;
                }
            }
            _ => {}
        },
        _ => {}
    }
}

fn parse_bool(val: &str) -> Option<bool> {
    match val.trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn unquote_toml_string(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Strip `#` comments outside quoted strings.
fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn has_closing_bracket(raw: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut depth = 0usize;
    for ch in raw.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '[' if !in_single && !in_double => depth += 1,
            ']' if !in_single && !in_double => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn parse_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .unwrap_or(trimmed)
        .strip_suffix(']')
        .unwrap_or(trimmed)
        .trim();
    if inner.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        match ch {
            '"' if !in_single => {
                in_double = !in_double;
                cur.push(ch);
            }
            '\'' if !in_double => {
                in_single = !in_single;
                cur.push(ch);
            }
            ',' if !in_single && !in_double => {
                let s = unquote_toml_string(&cur);
                if !s.is_empty() {
                    items.push(s);
                }
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let tail = unquote_toml_string(&cur);
    if !tail.is_empty() {
        items.push(tail);
    }
    items
}

// ---------------------------------------------------------------------------
// Polynomial-time pure glob matcher (`*`, `**`, `?`, bare & trailing `/` dirs)
// ---------------------------------------------------------------------------

/// Normalize a repository-relative path or glob string:
/// - converts Windows `\` separators to `/`
/// - strips leading `/` and `./`, collapsing redundant `/` and `.` segments
/// - returns an empty string for empty, root-only (`"/"`, `"///"`), or
///   current-directory (`"."`, `"./"`) inputs.
fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Match a single path segment (or non-`**` pattern) with `*` and `?` over full UTF-8 chars.
fn match_single_star_chars(pat: &str, txt: &str) -> bool {
    let p_chars: Vec<char> = pat.chars().collect();
    let t_chars: Vec<char> = txt.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while t < t_chars.len() {
        if p < p_chars.len() && p_chars[p] == '*' {
            p += 1;
            star_p = Some(p);
            star_t = t;
        } else if p < p_chars.len()
            && ((p_chars[p] == '?' && t_chars[t] != '/') || p_chars[p] == t_chars[t])
        {
            p += 1;
            t += 1;
        } else if let Some(sp) = star_p {
            if t_chars[star_t] == '/' {
                return false;
            }
            star_t += 1;
            t = star_t;
            p = sp;
        } else {
            return false;
        }
    }

    while p < p_chars.len() && p_chars[p] == '*' {
        p += 1;
    }
    p == p_chars.len()
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    let n = path.len();
    let mut prev = vec![false; n + 1];
    let mut curr = vec![false; n + 1];
    prev[0] = true;
    for &pseg in pat {
        curr.fill(false);
        if pseg == "**" {
            curr[0] = prev[0];
            for j in 1..=n {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=n {
                if prev[j - 1] && match_single_star_chars(pseg, path[j - 1]) {
                    curr[j] = true;
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

#[derive(Clone, Copy)]
enum GlobAtom {
    DoubleStar,
    DoubleStarSlash,
    Star,
    AnyNonSlash,
    Lit(char),
}

fn match_inline_doublestar_chars(pat: &str, path: &str) -> bool {
    let mut atoms: Vec<GlobAtom> = Vec::new();
    let mut chars = pat.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => {
                let mut count = 1usize;
                while matches!(chars.peek(), Some('*')) {
                    chars.next();
                    count += 1;
                }
                if count >= 2 {
                    let at_segment_start = atoms.is_empty()
                        || matches!(
                            atoms.last(),
                            Some(GlobAtom::Lit('/') | GlobAtom::DoubleStarSlash)
                        );
                    if at_segment_start && matches!(chars.peek(), Some('/')) {
                        chars.next();
                        if !matches!(atoms.last(), Some(GlobAtom::DoubleStarSlash)) {
                            atoms.push(GlobAtom::DoubleStarSlash);
                        }
                    } else if !matches!(atoms.last(), Some(GlobAtom::DoubleStar)) {
                        atoms.push(GlobAtom::DoubleStar);
                    }
                } else if !matches!(atoms.last(), Some(GlobAtom::DoubleStar | GlobAtom::Star)) {
                    atoms.push(GlobAtom::Star);
                }
            }
            '?' => atoms.push(GlobAtom::AnyNonSlash),
            other => atoms.push(GlobAtom::Lit(other)),
        }
    }

    let txt: Vec<char> = path.chars().collect();
    let n = txt.len();
    let mut prev = vec![false; n + 1];
    let mut curr = vec![false; n + 1];
    prev[0] = true;

    for atom in atoms {
        curr.fill(false);
        match atom {
            GlobAtom::DoubleStar => {
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || curr[j - 1];
                }
            }
            GlobAtom::DoubleStarSlash => {
                let mut prefix_any = prev[0];
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || (txt[j - 1] == '/' && prefix_any);
                    prefix_any |= prev[j];
                }
            }
            GlobAtom::Star => {
                curr[0] = prev[0];
                for j in 1..=n {
                    curr[j] = prev[j] || (txt[j - 1] != '/' && curr[j - 1]);
                }
            }
            GlobAtom::AnyNonSlash => {
                for j in 1..=n {
                    if prev[j - 1] && txt[j - 1] != '/' {
                        curr[j] = true;
                    }
                }
            }
            GlobAtom::Lit(expected) => {
                for j in 1..=n {
                    if prev[j - 1] && txt[j - 1] == expected {
                        curr[j] = true;
                    }
                }
            }
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Match a repository-relative path against a glob pattern supporting:
/// - exact file paths (`Cargo.toml`) and bare or trailing-`/` directory prefixes
///   (`docs`, `docs/`, `crates/arks/src/cmd/`)
/// - `*` (within a single path segment), `?` (single non-`/` Unicode scalar value),
///   and `**` (zero or more path segments, plus inline `**` such as `src/**.rs`)
/// - cross-OS `\` -> `/` and leading `./` / `/` normalization
/// - fail-closed (`false`) behavior on empty, root-only (`"/"`, `"///"`), or
///   current-directory (`"."`, `"./"`) patterns or paths.
pub fn matches_glob_pattern(path: &str, pattern: &str) -> bool {
    let norm_path = normalize_rel_path(path);
    let norm_pat = normalize_rel_path(pattern);
    if norm_path.is_empty() || norm_pat.is_empty() {
        return false;
    }

    if !norm_pat.contains('*') && !norm_pat.contains('?') {
        return norm_path == norm_pat || norm_path.starts_with(&format!("{norm_pat}/"));
    }

    let had_trailing_slash = pattern.ends_with('/') || pattern.ends_with('\\');
    let effective_pat = if had_trailing_slash {
        format!("{norm_pat}/**")
    } else {
        norm_pat
    };

    if effective_pat.contains("**") {
        if effective_pat
            .split('/')
            .all(|seg| seg == "**" || !seg.contains("**"))
        {
            let mut pat_segs: Vec<&str> = effective_pat.split('/').collect();
            pat_segs.dedup_by(|a, b| *a == "**" && *b == "**");
            let path_segs: Vec<&str> = norm_path.split('/').collect();
            return match_segments(&pat_segs, &path_segs);
        }
        return match_inline_doublestar_chars(&effective_pat, &norm_path);
    }

    let pat_segs: Vec<&str> = effective_pat.split('/').collect();
    let path_segs: Vec<&str> = norm_path.split('/').collect();
    pat_segs.len() == path_segs.len()
        && pat_segs
            .iter()
            .zip(path_segs.iter())
            .all(|(ps, ts)| match_single_star_chars(ps, ts))
}

// ---------------------------------------------------------------------------
// Lease Guard (pure PR contention evaluator)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrFileSet {
    pub number: u64,
    pub title: String,
    pub base: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGuardInput {
    pub target_pr: PrFileSet,
    pub open_prs: Vec<PrFileSet>,
    pub hot_files: Vec<String>,
    #[serde(default = "default_true")]
    pub fail_on_hot_file_collision: bool,
    /// Optional per-base concurrent open PR cap (`0` = unlimited).
    #[serde(default)]
    pub max_concurrent_prs: usize,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOverlap {
    pub path: String,
    pub pr_numbers: Vec<u64>,
    pub is_hot_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGuardResult {
    /// `"success"`, `"neutral"`, or `"failure"`.
    pub conclusion: String,
    pub overlapping_files: Vec<FileOverlap>,
    pub hot_file_collisions: Vec<String>,
    pub recommended_merge_order: Vec<u64>,
    #[serde(default)]
    pub concurrent_pr_count: usize,
    #[serde(default)]
    pub max_concurrent_prs_exceeded: bool,
    pub summary: String,
}

pub fn is_hot_file(path: &str, hot_files: &[String]) -> bool {
    hot_files
        .iter()
        .any(|pattern| matches_glob_pattern(path, pattern))
}

/// Evaluate file, hot-file, and concurrent-PR contention against open PRs targeting
/// the same base branch.
pub fn evaluate_lease_guard(input: &LeaseGuardInput) -> LeaseGuardResult {
    let target_files: BTreeSet<String> = input
        .target_pr
        .files
        .iter()
        .map(String::as_str)
        .map(normalize_rel_path)
        .filter(|f| !f.is_empty())
        .collect();
    let mut overlap_map: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut conflicting_peers: BTreeMap<u64, &PrFileSet> = BTreeMap::new();
    let mut same_base_pr_numbers: BTreeSet<u64> = BTreeSet::new();
    same_base_pr_numbers.insert(input.target_pr.number);

    for peer in &input.open_prs {
        if peer.base != input.target_pr.base {
            continue;
        }
        same_base_pr_numbers.insert(peer.number);
        if peer.number == input.target_pr.number {
            continue;
        }
        for file in &peer.files {
            let norm = normalize_rel_path(file);
            if norm.is_empty() {
                continue;
            }
            if target_files.contains(&norm) {
                overlap_map.entry(norm).or_default().insert(peer.number);
                conflicting_peers.insert(peer.number, peer);
            }
        }
    }

    let concurrent_pr_count = same_base_pr_numbers.len();
    let max_concurrent_prs_exceeded =
        input.max_concurrent_prs > 0 && concurrent_pr_count > input.max_concurrent_prs;

    let overlapping_files: Vec<FileOverlap> = overlap_map
        .into_iter()
        .map(|(path, prs)| {
            let hot = is_hot_file(&path, &input.hot_files);
            FileOverlap {
                path,
                pr_numbers: prs.into_iter().collect(),
                is_hot_file: hot,
            }
        })
        .collect();

    let hot_file_collisions: Vec<String> = overlapping_files
        .iter()
        .filter(|o| o.is_hot_file)
        .map(|o| o.path.clone())
        .collect();

    let mut involved: Vec<&PrFileSet> = Vec::with_capacity(1 + conflicting_peers.len());
    involved.push(&input.target_pr);
    involved.extend(conflicting_peers.values().copied());
    involved.sort_by_key(|pr| {
        let unique_files: BTreeSet<String> = pr
            .files
            .iter()
            .map(String::as_str)
            .map(normalize_rel_path)
            .filter(|f| !f.is_empty())
            .collect();
        let hot_cnt = unique_files
            .iter()
            .filter(|f| is_hot_file(f, &input.hot_files))
            .count();
        (hot_cnt, unique_files.len(), pr.number)
    });
    let recommended_merge_order: Vec<u64> = involved.iter().map(|p| p.number).collect();

    let conclusion = if (!hot_file_collisions.is_empty() && input.fail_on_hot_file_collision)
        || max_concurrent_prs_exceeded
    {
        "failure"
    } else if !overlapping_files.is_empty() {
        "neutral"
    } else {
        "success"
    }
    .to_string();

    let mut summary = if overlapping_files.is_empty() {
        format!(
            "No overlapping files with open PRs targeting `{}`.",
            input.target_pr.base
        )
    } else {
        let order = recommended_merge_order
            .iter()
            .map(|n| format!("#{n}"))
            .collect::<Vec<_>>()
            .join(" -> ");
        format!(
            "Detected {} overlapping file(s) ({} hot-file collision(s)) on `{}`. Recommended merge order: {order}.",
            overlapping_files.len(),
            hot_file_collisions.len(),
            input.target_pr.base
        )
    };
    if max_concurrent_prs_exceeded {
        summary.push_str(&format!(
            " Concurrent open PR limit exceeded on `{}` ({concurrent_pr_count} > {}).",
            input.target_pr.base, input.max_concurrent_prs
        ));
    }

    LeaseGuardResult {
        conclusion,
        overlapping_files,
        hot_file_collisions,
        recommended_merge_order,
        concurrent_pr_count,
        max_concurrent_prs_exceeded,
        summary,
    }
}

// ---------------------------------------------------------------------------
// Policy & Evidence Gate (pure deterministic PR policy evaluator)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGateInput {
    pub pr_number: u64,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyViolation {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGateResult {
    /// `"success"` or `"failure"`.
    pub conclusion: String,
    pub violations: Vec<PolicyViolation>,
    pub summary: String,
}

/// Evaluate `.arks-app.toml` policy & evidence honesty rules against a PR.
pub fn evaluate_policy_gate(input: &PolicyGateInput, cfg: &PolicyGateConfig) -> PolicyGateResult {
    let mut violations = Vec::new();
    let trimmed = input.body.trim();

    if cfg.min_body_length > 0 && trimmed.len() < cfg.min_body_length {
        violations.push(PolicyViolation {
            code: "SHORT_PR_BODY".into(),
            message: format!(
                "PR body length ({}) is shorter than minimum {} chars.",
                trimmed.len(),
                cfg.min_body_length
            ),
        });
    }

    if cfg.require_conventional_title && !is_conventional_title(&input.title) {
        violations.push(PolicyViolation {
            code: "NON_CONVENTIONAL_TITLE".into(),
            message: format!(
                "PR title {:?} does not follow Conventional Commits (`type(scope): subject`).",
                input.title.trim()
            ),
        });
    }

    if cfg.max_changed_files > 0 && input.files.len() > cfg.max_changed_files {
        violations.push(PolicyViolation {
            code: "TOO_MANY_CHANGED_FILES".into(),
            message: format!(
                "PR modifies {} files, exceeding max_changed_files={}.",
                input.files.len(),
                cfg.max_changed_files
            ),
        });
    }

    if !cfg.forbid_paths.is_empty() {
        let forbidden: Vec<&str> = input
            .files
            .iter()
            .filter(|f| cfg.forbid_paths.iter().any(|p| matches_glob_pattern(f, p)))
            .map(String::as_str)
            .collect();
        if !forbidden.is_empty() {
            violations.push(PolicyViolation {
                code: "FORBIDDEN_PATH".into(),
                message: format!("PR touches forbidden path(s): {}", forbidden.join(", ")),
            });
        }
    }

    let has_port_label = input
        .labels
        .iter()
        .any(|l| l.starts_with(cfg.port_label_prefix.as_str()));
    if cfg.require_port_label && !has_port_label {
        violations.push(PolicyViolation {
            code: "MISSING_PORT_LABEL".into(),
            message: format!(
                "Missing required '{}*' propagation label.",
                cfg.port_label_prefix
            ),
        });
    }

    let none_label = format!("{}none", cfg.port_label_prefix);
    if cfg.require_port_waiver_for_none
        && input.labels.iter().any(|l| l == &none_label)
        && !has_port_waiver(&input.body)
    {
        violations.push(PolicyViolation {
            code: "MISSING_PORT_WAIVER".into(),
            message: format!(
                "Label '{none_label}' requires a non-empty 'Port-Waiver: <reason>' line in the PR body."
            ),
        });
    }

    if cfg.require_evidence_for_claimed
        && has_claimed_wording(&input.body)
        && !has_evidence_citation(&input.body)
    {
        violations.push(PolicyViolation {
            code: "UNVERIFIED_CLAIMED_WORDING".into(),
            message:
                "PR body claims Claimed/Verified status without citing an evidence receipt or CI run URL."
                    .into(),
        });
    }

    let conclusion = if violations.is_empty() {
        "success"
    } else {
        "failure"
    }
    .to_string();

    let summary = if violations.is_empty() {
        format!(
            "All {}policy & evidence checks passed for PR #{}.",
            if cfg.enabled { "enabled " } else { "" },
            input.pr_number
        )
    } else {
        let codes = violations
            .iter()
            .map(|v| v.code.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Found {} policy violation(s) on PR #{}: {codes}",
            violations.len(),
            input.pr_number
        )
    };

    PolicyGateResult {
        conclusion,
        violations,
        summary,
    }
}

/// Validate Conventional Commits PR title (`<type>[(<scope>)][!]: <subject>`).
pub fn is_conventional_title(title: &str) -> bool {
    const TYPES: &[&str] = &[
        "feat", "fix", "docs", "style", "refactor", "perf", "test", "build", "ci", "chore",
        "revert", "security",
    ];
    let trimmed = title.trim();
    let Some((prefix, subject)) = trimmed.split_once(": ") else {
        return false;
    };
    if subject.trim().is_empty() {
        return false;
    }
    let header = prefix.strip_suffix('!').unwrap_or(prefix);
    if let Some((ty, rest)) = header.split_once('(') {
        let Some(scope) = rest.strip_suffix(')') else {
            return false;
        };
        if scope.is_empty()
            || !scope
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ','))
        {
            return false;
        }
        TYPES.contains(&ty)
    } else {
        TYPES.contains(&header)
    }
}

fn has_port_waiver(body: &str) -> bool {
    body.lines().any(|line| {
        let lower = line.trim().to_ascii_lowercase();
        lower
            .strip_prefix("port-waiver:")
            .is_some_and(|rest| !rest.trim().is_empty())
    })
}

fn has_claimed_wording(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("verified (docker)")
        || lower.contains("clean-room pass")
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| w == "claimed")
}

fn has_evidence_citation(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains(".spec/evidence/")
        || lower.contains("receipt.json")
        || lower.contains("evidence:root/")
        || (lower.contains("github.com/") && lower.contains("/actions/runs/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_arks_app_toml_overrides_defaults_and_ignores_unknown_keys() {
        let cfg = parse_arks_app_toml(
            r#"
# Repo config
[lease_guard]
enabled = true
hot_files = [
  "Cargo.toml", # workspace manifest
  "crates/**/Cargo.toml",
  "crates/arks/src/cmd/",
]
fail_on_hot_file_collision = false
max_concurrent_prs = 3
future_lease_key = "safely-ignored"

[policy_gate]
enabled = true
require_port_label = true
port_label_prefix = "port/"
require_port_waiver_for_none = true
require_evidence_for_claimed = true
min_body_length = 12
forbid_paths = ["**/.env*", "secrets/**"]
max_changed_files = 25
require_conventional_title = true
future_policy_flag = true

[ux]
sticky_comment = false
auto_labels = true
slash_commands = true
future_ux_option = 42

[future_section]
anything = ["x", "y"]
"#,
        );
        assert!(cfg.lease_guard.enabled);
        assert!(!cfg.lease_guard.fail_on_hot_file_collision);
        assert_eq!(cfg.lease_guard.max_concurrent_prs, 3);
        assert_eq!(
            cfg.lease_guard.hot_files,
            vec!["Cargo.toml", "crates/**/Cargo.toml", "crates/arks/src/cmd/"]
        );
        assert!(cfg.policy_gate.require_port_label);
        assert_eq!(cfg.policy_gate.min_body_length, 12);
        assert_eq!(cfg.policy_gate.forbid_paths, vec!["**/.env*", "secrets/**"]);
        assert_eq!(cfg.policy_gate.max_changed_files, 25);
        assert!(cfg.policy_gate.require_conventional_title);
        assert!(!cfg.ux.sticky_comment);
        assert!(cfg.ux.auto_labels);
        assert!(cfg.ux.slash_commands);
    }

    #[test]
    fn glob_matcher_supports_star_doublestar_question_and_dir_prefix() {
        assert!(matches_glob_pattern("Cargo.toml", "Cargo.toml"));
        assert!(matches_glob_pattern("Cargo.lock", "**/*.lock"));
        assert!(matches_glob_pattern("sub/dir/Cargo.lock", "**/*.lock"));
        assert!(matches_glob_pattern(
            "crates/Cargo.toml",
            "crates/**/Cargo.toml"
        ));
        assert!(matches_glob_pattern(
            "crates/arks-lease/Cargo.toml",
            "crates/**/Cargo.toml"
        ));
        assert!(matches_glob_pattern(
            "crates/arks/src/cmd/core.rs",
            "crates/arks/src/cmd/"
        ));
        assert!(!matches_glob_pattern(
            "crates/arks/src/cmd_extra/core.rs",
            "crates/arks/src/cmd/"
        ));
        assert!(matches_glob_pattern("src/a.rs", "src/?.rs"));
        assert!(!matches_glob_pattern("src/ab.rs", "src/?.rs"));
        assert!(matches_glob_pattern("src/lib.rs", "src/*.rs"));
        assert!(!matches_glob_pattern("src/sub/lib.rs", "src/*.rs"));
        assert!(matches_glob_pattern("docs/a/b/c.md", "docs/**"));
        assert!(matches_glob_pattern("a\\b\\c.lock", "**/*.lock"));
        assert!(matches_glob_pattern(".env.local", "**/.env*"));
        assert!(matches_glob_pattern("apps/web/.env", "**/.env*"));
    }

    #[test]
    fn lease_guard_detects_glob_hot_file_and_max_concurrent_prs() {
        let input = LeaseGuardInput {
            target_pr: PrFileSet {
                number: 12,
                title: "pr12".into(),
                base: "main".into(),
                files: vec!["crates/arks/Cargo.toml".into(), "src/a.rs".into()],
            },
            open_prs: vec![
                PrFileSet {
                    number: 10,
                    title: "pr10".into(),
                    base: "main".into(),
                    files: vec!["crates/arks/Cargo.toml".into()],
                },
                PrFileSet {
                    number: 11,
                    title: "pr11".into(),
                    base: "v1.0".into(),
                    files: vec!["crates/arks/Cargo.toml".into()],
                },
                PrFileSet {
                    number: 13,
                    title: "pr13".into(),
                    base: "main".into(),
                    files: vec!["README.md".into()],
                },
            ],
            hot_files: vec!["crates/**/Cargo.toml".into(), "**/*.lock".into()],
            fail_on_hot_file_collision: true,
            max_concurrent_prs: 2,
        };
        let res = evaluate_lease_guard(&input);
        assert_eq!(res.conclusion, "failure");
        assert_eq!(res.hot_file_collisions, vec!["crates/arks/Cargo.toml"]);
        assert_eq!(res.overlapping_files.len(), 1);
        assert_eq!(res.overlapping_files[0].pr_numbers, vec![10]);
        assert_eq!(res.recommended_merge_order, vec![10, 12]);
        assert_eq!(res.concurrent_pr_count, 3);
        assert!(res.max_concurrent_prs_exceeded);

        // JSON contract roundtrip + legacy JSON without new fields deserializes cleanly.
        let json = serde_json::to_string(&res).unwrap();
        let decoded: LeaseGuardResult = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, res);

        let legacy_cfg: ArksAppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy_cfg, ArksAppConfig::default());
    }

    #[test]
    fn policy_gate_enforces_waiver_evidence_forbid_paths_count_and_conventional_title() {
        let cfg = PolicyGateConfig {
            enabled: true,
            require_port_label: true,
            port_label_prefix: "port/".into(),
            require_port_waiver_for_none: true,
            require_evidence_for_claimed: true,
            min_body_length: 10,
            forbid_paths: vec!["**/.env*".into(), "secrets/**".into()],
            max_changed_files: 2,
            require_conventional_title: true,
        };

        let bad = evaluate_policy_gate(
            &PolicyGateInput {
                pr_number: 5,
                title: "Update stuff".into(),
                body: "This feature is Verified (Docker)!".into(),
                labels: vec!["port/none".into()],
                files: vec!["src/lib.rs".into(), "secrets/key.pem".into(), "a.rs".into()],
            },
            &cfg,
        );
        assert_eq!(bad.conclusion, "failure");
        let codes: Vec<&str> = bad.violations.iter().map(|v| v.code.as_str()).collect();
        assert_eq!(
            codes,
            vec![
                "NON_CONVENTIONAL_TITLE",
                "TOO_MANY_CHANGED_FILES",
                "FORBIDDEN_PATH",
                "MISSING_PORT_WAIVER",
                "UNVERIFIED_CLAIMED_WORDING",
            ]
        );

        let good = evaluate_policy_gate(
            &PolicyGateInput {
                pr_number: 6,
                title: "fix(lease): enforce glob hot files".into(),
                body:
                    "Port-Waiver: main only\nVerified (Docker) via .spec/evidence/demo/receipt.json"
                        .into(),
                labels: vec!["port/none".into()],
                files: vec!["src/lib.rs".into()],
            },
            &cfg,
        );
        assert_eq!(good.conclusion, "success");
        assert!(good.violations.is_empty());
    }

    #[test]
    fn conventional_title_validation_handles_scopes_and_breaking() {
        assert!(is_conventional_title("feat(core): add glob matcher"));
        assert!(is_conventional_title("fix!: handle breaking change"));
        assert!(is_conventional_title("security(arks-lease): guard path"));
        assert!(!is_conventional_title("fix: "));
        assert!(!is_conventional_title("update readme"));
        assert!(!is_conventional_title("unknown(scope): nope"));
        assert!(!is_conventional_title("fix(bad scope): spaces disallowed"));
    }
}
