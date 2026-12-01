//! Pure, WASM-compatible GitHub App Lease Guard and Policy/Evidence Gate rules.
//!
//! Zero filesystem access, zero blocking I/O, zero Kinetic dependency.
//! Implements the deterministic `.arks-app.toml` schema and JSON input/output
//! contract defined in `.spec/sot/github-app-integration.sot.md`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Top-level `.arks-app.toml` configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArksAppConfig {
    pub lease_guard: LeaseGuardConfig,
    pub policy_gate: PolicyGateConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGuardConfig {
    pub enabled: bool,
    pub hot_files: Vec<String>,
    pub fail_on_hot_file_collision: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyGateConfig {
    pub enabled: bool,
    pub require_port_label: bool,
    pub port_label_prefix: String,
    pub require_port_waiver_for_none: bool,
    pub require_evidence_for_claimed: bool,
    pub min_body_length: usize,
}

impl Default for ArksAppConfig {
    fn default() -> Self {
        Self {
            lease_guard: LeaseGuardConfig {
                enabled: true,
                hot_files: vec![
                    "Cargo.toml".into(),
                    "Cargo.lock".into(),
                    "package.json".into(),
                    "package-lock.json".into(),
                    "wrangler.toml".into(),
                ],
                fail_on_hot_file_collision: true,
            },
            policy_gate: PolicyGateConfig {
                enabled: true,
                require_port_label: false,
                port_label_prefix: "port/".into(),
                require_port_waiver_for_none: true,
                require_evidence_for_claimed: true,
                min_body_length: 20,
            },
        }
    }
}

/// Deterministic parser for `.arks-app.toml` (flat `[section]` + `key = value` subset).
pub fn parse_arks_app_toml(source: &str) -> ArksAppConfig {
    let mut cfg = ArksAppConfig::default();
    let mut section = "";

    for raw_line in source.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();

        match section {
            "lease_guard" => match key {
                "enabled" => cfg.lease_guard.enabled = val == "true",
                "fail_on_hot_file_collision" => {
                    cfg.lease_guard.fail_on_hot_file_collision = val == "true"
                }
                "hot_files" => cfg.lease_guard.hot_files = parse_string_array(val),
                _ => {}
            },
            "policy_gate" => match key {
                "enabled" => cfg.policy_gate.enabled = val == "true",
                "require_port_label" => cfg.policy_gate.require_port_label = val == "true",
                "port_label_prefix" => {
                    cfg.policy_gate.port_label_prefix =
                        val.trim_matches(|c| c == '"' || c == '\'').to_string();
                }
                "require_port_waiver_for_none" => {
                    cfg.policy_gate.require_port_waiver_for_none = val == "true"
                }
                "require_evidence_for_claimed" => {
                    cfg.policy_gate.require_evidence_for_claimed = val == "true"
                }
                "min_body_length" => {
                    if let Ok(n) = val.parse::<usize>() {
                        cfg.policy_gate.min_body_length = n;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    cfg
}

fn parse_string_array(raw: &str) -> Vec<String> {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .unwrap_or(raw)
        .strip_suffix(']')
        .unwrap_or(raw)
        .trim();
    if inner.is_empty() {
        return Vec::new();
    }
    inner
        .split(',')
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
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
    pub summary: String,
}

pub fn is_hot_file(path: &str, hot_files: &[String]) -> bool {
    hot_files.iter().any(|pattern| {
        if pattern.ends_with('/') {
            path.starts_with(pattern.as_str())
        } else {
            path == pattern
        }
    })
}

/// Evaluate file and hot-file contention against open PRs targeting the same base branch.
pub fn evaluate_lease_guard(input: &LeaseGuardInput) -> LeaseGuardResult {
    let target_files: BTreeSet<&str> = input.target_pr.files.iter().map(String::as_str).collect();
    let mut overlap_map: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut conflicting_peers: BTreeMap<u64, &PrFileSet> = BTreeMap::new();

    for peer in &input.open_prs {
        if peer.number == input.target_pr.number || peer.base != input.target_pr.base {
            continue;
        }
        for file in &peer.files {
            if target_files.contains(file.as_str()) {
                overlap_map
                    .entry(file.clone())
                    .or_default()
                    .insert(peer.number);
                conflicting_peers.insert(peer.number, peer);
            }
        }
    }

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
        let hot_cnt = pr
            .files
            .iter()
            .filter(|f| is_hot_file(f, &input.hot_files))
            .count();
        (hot_cnt, pr.files.len(), pr.number)
    });
    let recommended_merge_order: Vec<u64> = involved.iter().map(|p| p.number).collect();

    let conclusion = if !hot_file_collisions.is_empty() && input.fail_on_hot_file_collision {
        "failure"
    } else if !overlapping_files.is_empty() {
        "neutral"
    } else {
        "success"
    }
    .to_string();

    let summary = if overlapping_files.is_empty() {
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

    LeaseGuardResult {
        conclusion,
        overlapping_files,
        hot_file_collisions,
        recommended_merge_order,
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
    fn parse_arks_app_toml_overrides_defaults() {
        let cfg = parse_arks_app_toml(
            r#"
# Repo config
[lease_guard]
enabled = true
hot_files = ["Cargo.toml", "crates/arks/src/cmd/"]
fail_on_hot_file_collision = false

[policy_gate]
enabled = true
require_port_label = true
port_label_prefix = "port/"
require_port_waiver_for_none = true
require_evidence_for_claimed = true
min_body_length = 12
"#,
        );
        assert!(cfg.lease_guard.enabled);
        assert!(!cfg.lease_guard.fail_on_hot_file_collision);
        assert_eq!(
            cfg.lease_guard.hot_files,
            vec!["Cargo.toml", "crates/arks/src/cmd/"]
        );
        assert!(cfg.policy_gate.require_port_label);
        assert_eq!(cfg.policy_gate.min_body_length, 12);
    }

    #[test]
    fn lease_guard_detects_same_base_hot_file_and_ignores_other_base() {
        let input = LeaseGuardInput {
            target_pr: PrFileSet {
                number: 12,
                title: "pr12".into(),
                base: "main".into(),
                files: vec!["Cargo.toml".into(), "src/a.rs".into()],
            },
            open_prs: vec![
                PrFileSet {
                    number: 10,
                    title: "pr10".into(),
                    base: "main".into(),
                    files: vec!["Cargo.toml".into()],
                },
                PrFileSet {
                    number: 11,
                    title: "pr11".into(),
                    base: "v1.0".into(),
                    files: vec!["Cargo.toml".into()],
                },
            ],
            hot_files: vec!["Cargo.toml".into(), "Cargo.lock".into()],
            fail_on_hot_file_collision: true,
        };
        let res = evaluate_lease_guard(&input);
        assert_eq!(res.conclusion, "failure");
        assert_eq!(res.hot_file_collisions, vec!["Cargo.toml"]);
        assert_eq!(res.overlapping_files.len(), 1);
        assert_eq!(res.overlapping_files[0].pr_numbers, vec![10]);
        assert_eq!(res.recommended_merge_order, vec![10, 12]);

        // JSON contract roundtrip check.
        let json = serde_json::to_string(&res).unwrap();
        let decoded: LeaseGuardResult = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, res);
    }

    #[test]
    fn policy_gate_enforces_waiver_and_evidence_honesty() {
        let cfg = PolicyGateConfig {
            enabled: true,
            require_port_label: true,
            port_label_prefix: "port/".into(),
            require_port_waiver_for_none: true,
            require_evidence_for_claimed: true,
            min_body_length: 10,
        };

        let bad = evaluate_policy_gate(
            &PolicyGateInput {
                pr_number: 5,
                title: "fix: demo".into(),
                body: "This feature is Verified (Docker)!".into(),
                labels: vec!["port/none".into()],
                files: vec!["src/lib.rs".into()],
            },
            &cfg,
        );
        assert_eq!(bad.conclusion, "failure");
        let codes: Vec<&str> = bad.violations.iter().map(|v| v.code.as_str()).collect();
        assert_eq!(
            codes,
            vec!["MISSING_PORT_WAIVER", "UNVERIFIED_CLAIMED_WORDING"]
        );

        let good = evaluate_policy_gate(
            &PolicyGateInput {
                pr_number: 6,
                title: "fix: demo".into(),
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
}
