//! Pure `serde` JSON Consistency/Evidence/Verify (CEV) engine and CLI adapter.
//!
//! All evaluation structures (`CevClaim`, `CevEvidence`, `CevVerdict`,
//! `CevAnnotation`, `CevInput`, `CevReport`) and functions (`evaluate_cev_text`,
//! `evaluate_cev`, `inspect_path`) are completely decoupled from CLI stdout/stderr
//! formatting so `arks serve` and external server integrations can reuse the
//! exact same JSON contract directly.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::provider::config_path;

/// Stable schema identifier for serialized [`CevReport`] payloads.
pub const CEV_SCHEMA_VERSION: &str = "arks-agent-cev/v1";

/// Stable CEV v1 wire schema version for [`CevV1Report`] payloads.
pub const CEV_V1_VERSION: &str = "1";

/// Default per-file byte limit before skipping full content scans to bound memory.
pub const DEFAULT_MAX_FILE_BYTES: usize = 512 * 1024;

/// Maximum accepted input payload size (4 MiB) for CEV JSON and text evaluation.
pub const MAX_CEV_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum annotations emitted per rule per file to keep reports bounded.
const MAX_ANNOTATIONS_PER_RULE: usize = 64;

/// Top-level CEV v1 evaluation conclusion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CevV1Conclusion {
    Success,
    Neutral,
    ActionRequired,
    Failure,
}

/// Per-claim CEV v1 verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CevV1Verdict {
    Verified,
    Unverified,
    Contradicted,
}

/// Optional per-claim CEV v1 annotation severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CevV1Severity {
    Notice,
    Warning,
    Failure,
}

/// Single claim-and-evidence item in a CEV v1 JSON payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevV1Claim {
    pub id: String,
    pub claim: String,
    pub verdict: CevV1Verdict,
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<CevV1Severity>,
}

/// Pure `serde` CEV v1 JSON output contract decoupled from CLI stdout formatting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevV1Report {
    pub cev_version: String,
    pub conclusion: CevV1Conclusion,
    pub summary: String,
    pub claims: Vec<CevV1Claim>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Pure JSON request payload accepted by [`evaluate_cev_v1_json`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevV1JsonRequest {
    pub target_path: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub claims: Vec<CevClaim>,
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: usize,
    #[serde(default = "default_true")]
    pub check_hangul: bool,
    #[serde(default = "default_true")]
    pub check_evidence_honesty: bool,
    #[serde(default)]
    pub engine: Option<String>,
}

/// Severity level for a structured file/line CEV annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CevSeverity {
    Info,
    Warning,
    Error,
}

/// Overall CEV evaluation outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CevVerdict {
    Pass,
    Fail,
    NeedsReview,
}

/// File-and-line annotation emitted during CEV inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevAnnotation {
    pub path: String,
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub severity: CevSeverity,
    pub rule_id: String,
    pub message: String,
}

/// A claim evaluated by CEV (either built-in policy or caller-supplied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevClaim {
    pub id: String,
    pub statement: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_paths: Vec<String>,
}

/// Concrete evidence item supporting or refuting a [`CevClaim`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevEvidence {
    pub claim_id: String,
    pub kind: String,
    pub summary: String,
    pub verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Structured input contract for [`evaluate_cev`] and [`evaluate_cev_text`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevInput {
    pub target_path: String,
    #[serde(default)]
    pub claims: Vec<CevClaim>,
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: usize,
    #[serde(default = "default_true")]
    pub check_hangul: bool,
    #[serde(default = "default_true")]
    pub check_evidence_honesty: bool,
}

fn default_max_file_bytes() -> usize {
    DEFAULT_MAX_FILE_BYTES
}

fn default_true() -> bool {
    true
}

impl CevInput {
    /// Construct a default CEV input targeting `path`.
    pub fn for_path(path: impl Into<String>) -> Self {
        Self {
            target_path: path.into(),
            claims: Vec::new(),
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            check_hangul: true,
            check_evidence_honesty: true,
        }
    }
}

/// Structured, stdout-independent CEV evaluation output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CevReport {
    pub schema_version: String,
    pub target_path: String,
    pub verdict: CevVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_scanned: Option<usize>,
    pub claims: Vec<CevClaim>,
    pub evidence: Vec<CevEvidence>,
    pub annotations: Vec<CevAnnotation>,
    pub findings: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub markers: BTreeMap<String, bool>,
}

/// Returns `true` when `c` belongs to any Unicode Hangul block:
/// - Hangul Syllables (`U+AC00..=U+D7A3`)
/// - Hangul Jamo (`U+1100..=U+11FF`)
/// - Hangul Compatibility Jamo (`U+3130..=U+318F`)
/// - Hangul Jamo Extended-A (`U+A960..=U+A97F`)
/// - Hangul Jamo Extended-B (`U+D7B0..=U+D7FF`)
pub fn is_hangul_char(c: char) -> bool {
    matches!(
        c as u32,
        0xAC00..=0xD7A3
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xD7B0..=0xD7FF
    )
}

/// Returns `true` if `text` contains any codepoint in the five Unicode Hangul blocks.
pub fn contains_hangul(text: &str) -> bool {
    text.chars().any(is_hangul_char)
}

/// Locate `(1-based line, 1-based column, char)` occurrences of Hangul characters,
/// bounded to `limit` entries.
pub fn find_hangul_spans(text: &str, limit: usize) -> Vec<(u32, u32, char)> {
    let mut hits = Vec::new();
    if limit == 0 {
        return hits;
    }
    for (line_idx, line) in text.lines().enumerate() {
        for (col_idx, ch) in line.chars().enumerate() {
            if is_hangul_char(ch) {
                hits.push((
                    u32::try_from(line_idx + 1).unwrap_or(u32::MAX),
                    u32::try_from(col_idx + 1).unwrap_or(u32::MAX),
                    ch,
                ));
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
    }
    hits
}

fn oversized_report(
    path: &str,
    file_bytes: u64,
    effective_limit: usize,
    input: &CevInput,
) -> CevReport {
    let mut claims = input.claims.clone();
    let claim_id = "cev.max_file_bytes".to_string();
    let msg = format!(
        "file size {file_bytes} bytes exceeds {effective_limit} byte threshold — skipped for full scan",
    );
    claims.push(CevClaim {
        id: claim_id.clone(),
        statement: format!(
            "Inspected file size stays within {effective_limit} byte full-scan budget",
        ),
        category: "bounds".into(),
        scope_paths: vec![path.to_string()],
    });
    let evidence = vec![CevEvidence {
        claim_id: claim_id.clone(),
        kind: "size_check".into(),
        summary: msg.clone(),
        verified: false,
        source_path: Some(path.to_string()),
        line: Some(1),
    }];
    let annotations = vec![CevAnnotation {
        path: path.to_string(),
        line: 1,
        column: None,
        end_line: Some(1),
        severity: CevSeverity::Warning,
        rule_id: claim_id,
        message: msg.clone(),
    }];
    CevReport {
        schema_version: CEV_SCHEMA_VERSION.to_string(),
        target_path: path.to_string(),
        verdict: CevVerdict::NeedsReview,
        bytes_scanned: Some(0),
        claims,
        evidence,
        annotations,
        findings: vec![msg],
        markers: BTreeMap::new(),
    }
}

/// Pure, Zero-FS CEV evaluation over an in-memory text payload.
///
/// Reusable directly in server handlers, webhook processors, and WASM-friendly
/// pipelines without touching the filesystem or stdout.
pub fn evaluate_cev_text(path: &str, raw: &str, input: &CevInput) -> CevReport {
    let effective_limit = input.max_file_bytes.min(MAX_CEV_INPUT_BYTES);
    if raw.len() > effective_limit {
        return oversized_report(path, raw.len() as u64, effective_limit, input);
    }

    let mut claims = input.claims.clone();
    let mut evidence = Vec::new();
    let mut annotations = Vec::new();
    let mut findings = Vec::new();
    let mut has_error = false;
    let mut has_warning = false;

    if input.check_hangul {
        let claim_id = "cev.english_only".to_string();
        claims.push(CevClaim {
            id: claim_id.clone(),
            statement: "Inspected product text contains zero Unicode Hangul codepoints".into(),
            category: "language".into(),
            scope_paths: vec![path.to_string()],
        });
        let spans = find_hangul_spans(raw, MAX_ANNOTATIONS_PER_RULE);
        if spans.is_empty() {
            evidence.push(CevEvidence {
                claim_id,
                kind: "unicode_scan".into(),
                summary: "0 Hangul codepoints across all 5 Unicode Hangul blocks".into(),
                verified: true,
                source_path: Some(path.to_string()),
                line: None,
            });
        } else {
            has_error = true;
            findings
                .push("Hangul detected in inspected file (English-only product text rule)".into());
            let total_hits = raw.chars().filter(|&c| is_hangul_char(c)).count();
            let first_line = spans.first().map(|(l, _, _)| *l);
            let summary = if total_hits > spans.len() {
                format!(
                    "Detected {total_hits} Hangul occurrence(s) (first {} annotated)",
                    spans.len()
                )
            } else {
                format!("Detected {total_hits} Hangul occurrence(s)")
            };
            evidence.push(CevEvidence {
                claim_id: claim_id.clone(),
                kind: "unicode_scan".into(),
                summary,
                verified: false,
                source_path: Some(path.to_string()),
                line: first_line,
            });
            for (line, col, ch) in spans {
                annotations.push(CevAnnotation {
                    path: path.to_string(),
                    line,
                    column: Some(col),
                    end_line: Some(line),
                    severity: CevSeverity::Error,
                    rule_id: "cev.english_only".into(),
                    message: format!(
                        "Unicode Hangul codepoint U+{:04X} violates English-only product text rule",
                        ch as u32
                    ),
                });
            }
        }
    }

    if input.check_evidence_honesty {
        let claim_id = "cev.evidence_honesty".to_string();
        claims.push(CevClaim {
            id: claim_id.clone(),
            statement: "Inspected text avoids unverified Claimed/PASS phrasing".into(),
            category: "evidence_honesty".into(),
            scope_paths: vec![path.to_string()],
        });
        let lower = raw.to_ascii_lowercase();
        if lower.contains("claimed") && lower.contains("pass") && !raw.contains("not Claimed") {
            has_warning = true;
            findings.push("possible unverified Claimed phrasing — review evidence honesty".into());
            let first_line = raw
                .lines()
                .enumerate()
                .find_map(|(idx, line)| {
                    let l = line.to_ascii_lowercase();
                    if l.contains("claimed") && l.contains("pass") {
                        Some(u32::try_from(idx + 1).unwrap_or(u32::MAX))
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    raw.lines().enumerate().find_map(|(idx, line)| {
                        if line.to_ascii_lowercase().contains("claimed") {
                            Some(u32::try_from(idx + 1).unwrap_or(u32::MAX))
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or(1);
            evidence.push(CevEvidence {
                claim_id: claim_id.clone(),
                kind: "phrasing_scan".into(),
                summary: "Detected Claimed + PASS phrasing without explicit non-Claimed qualifier"
                    .into(),
                verified: false,
                source_path: Some(path.to_string()),
                line: Some(first_line),
            });
            annotations.push(CevAnnotation {
                path: path.to_string(),
                line: first_line,
                column: None,
                end_line: Some(first_line),
                severity: CevSeverity::Warning,
                rule_id: "cev.evidence_honesty".into(),
                message: "possible unverified Claimed phrasing — review evidence honesty".into(),
            });
        } else {
            evidence.push(CevEvidence {
                claim_id,
                kind: "phrasing_scan".into(),
                summary: "No unverified Claimed/PASS phrasing detected".into(),
                verified: true,
                source_path: Some(path.to_string()),
                line: None,
            });
        }
    }

    let verdict = if has_error {
        CevVerdict::Fail
    } else if has_warning {
        CevVerdict::NeedsReview
    } else {
        CevVerdict::Pass
    };

    CevReport {
        schema_version: CEV_SCHEMA_VERSION.to_string(),
        target_path: path.to_string(),
        verdict,
        bytes_scanned: Some(raw.len()),
        claims,
        evidence,
        annotations,
        findings,
        markers: BTreeMap::new(),
    }
}

/// Evaluate a filesystem path (file or repository directory) and return a pure
/// [`CevReport`] without printing to stdout or stderr.
pub fn evaluate_cev(input: &CevInput) -> CevReport {
    let target = Path::new(&input.target_path);
    if !target.exists() {
        let msg = format!("missing path: {}", target.display());
        let mut claims = input.claims.clone();
        claims.push(CevClaim {
            id: "cev.path_exists".into(),
            statement: "Target path exists on filesystem".into(),
            category: "filesystem".into(),
            scope_paths: vec![input.target_path.clone()],
        });
        return CevReport {
            schema_version: CEV_SCHEMA_VERSION.to_string(),
            target_path: input.target_path.clone(),
            verdict: CevVerdict::Fail,
            bytes_scanned: None,
            claims,
            evidence: vec![CevEvidence {
                claim_id: "cev.path_exists".into(),
                kind: "filesystem".into(),
                summary: msg.clone(),
                verified: false,
                source_path: Some(input.target_path.clone()),
                line: None,
            }],
            annotations: vec![CevAnnotation {
                path: input.target_path.clone(),
                line: 1,
                column: None,
                end_line: Some(1),
                severity: CevSeverity::Error,
                rule_id: "cev.path_exists".into(),
                message: msg.clone(),
            }],
            findings: vec![msg],
            markers: BTreeMap::new(),
        };
    }

    if target.is_file() {
        let effective_limit = input.max_file_bytes.min(MAX_CEV_INPUT_BYTES);
        if let Ok(meta) = fs::metadata(target)
            && meta.len() > effective_limit as u64
        {
            return oversized_report(&input.target_path, meta.len(), effective_limit, input);
        }
        return match fs::read_to_string(target) {
            Ok(raw) => evaluate_cev_text(&input.target_path, &raw, input),
            Err(e) => {
                let msg = format!("read error: {e}");
                let mut claims = input.claims.clone();
                claims.push(CevClaim {
                    id: "cev.file_read".into(),
                    statement: "Target file is readable as UTF-8 text".into(),
                    category: "filesystem".into(),
                    scope_paths: vec![input.target_path.clone()],
                });
                CevReport {
                    schema_version: CEV_SCHEMA_VERSION.to_string(),
                    target_path: input.target_path.clone(),
                    verdict: CevVerdict::Fail,
                    bytes_scanned: None,
                    claims,
                    evidence: vec![CevEvidence {
                        claim_id: "cev.file_read".into(),
                        kind: "filesystem".into(),
                        summary: msg.clone(),
                        verified: false,
                        source_path: Some(input.target_path.clone()),
                        line: None,
                    }],
                    annotations: vec![CevAnnotation {
                        path: input.target_path.clone(),
                        line: 1,
                        column: None,
                        end_line: Some(1),
                        severity: CevSeverity::Error,
                        rule_id: "cev.file_read".into(),
                        message: msg.clone(),
                    }],
                    findings: vec![msg],
                    markers: BTreeMap::new(),
                }
            }
        };
    }

    let marker_names = [
        ".spec",
        ".spec.local",
        "verify",
        "AGENTS.md",
        "docs/completion.md",
    ];
    let mut markers = BTreeMap::new();
    let mut claims = input.claims.clone();
    let mut evidence = Vec::new();
    for m in marker_names {
        let present = target.join(m).exists();
        markers.insert(m.to_string(), present);
        let claim_id = format!("cev.marker.{m}");
        claims.push(CevClaim {
            id: claim_id.clone(),
            statement: format!("Repository structural marker `{m}` inspection"),
            category: "structure".into(),
            scope_paths: vec![target.join(m).display().to_string()],
        });
        evidence.push(CevEvidence {
            claim_id,
            kind: "marker_probe".into(),
            summary: if present {
                format!("{m}: present")
            } else {
                format!("{m}: absent")
            },
            verified: present,
            source_path: Some(target.join(m).display().to_string()),
            line: None,
        });
    }

    CevReport {
        schema_version: CEV_SCHEMA_VERSION.to_string(),
        target_path: input.target_path.clone(),
        verdict: CevVerdict::Pass,
        bytes_scanned: None,
        claims,
        evidence,
        annotations: Vec::new(),
        findings: Vec::new(),
        markers,
    }
}

/// Convenience helper inspecting a path with default CEV rules.
pub fn inspect_path(path: &Path) -> CevReport {
    evaluate_cev(&CevInput::for_path(path.display().to_string()))
}

impl CevReport {
    /// Convert this inspection report into the standardized CEV v1 JSON contract
    /// (`cev_version: "1"`, `conclusion`, `summary`, `claims[]`, `engine?`, `duration_ms?`).
    pub fn to_v1(&self, engine: Option<String>, duration_ms: Option<u64>) -> CevV1Report {
        let conclusion = match self.verdict {
            CevVerdict::Pass => {
                if self.claims.is_empty() && self.annotations.is_empty() {
                    CevV1Conclusion::Neutral
                } else {
                    CevV1Conclusion::Success
                }
            }
            CevVerdict::NeedsReview => CevV1Conclusion::ActionRequired,
            CevVerdict::Fail => CevV1Conclusion::Failure,
        };

        let mut v1_claims = Vec::new();
        for claim in &self.claims {
            let matching_ev: Vec<&CevEvidence> = self
                .evidence
                .iter()
                .filter(|e| e.claim_id == claim.id)
                .collect();
            let matching_anns: Vec<&CevAnnotation> = self
                .annotations
                .iter()
                .filter(|a| a.rule_id == claim.id)
                .collect();

            if !matching_anns.is_empty() {
                for (idx, ann) in matching_anns.iter().enumerate() {
                    let (verdict, severity) = match ann.severity {
                        CevSeverity::Error => (CevV1Verdict::Contradicted, CevV1Severity::Failure),
                        CevSeverity::Warning => (CevV1Verdict::Unverified, CevV1Severity::Warning),
                        CevSeverity::Info => (CevV1Verdict::Verified, CevV1Severity::Notice),
                    };
                    let id = if matching_anns.len() == 1 {
                        claim.id.clone()
                    } else {
                        format!("{}#{}", claim.id, idx + 1)
                    };
                    v1_claims.push(CevV1Claim {
                        id,
                        claim: claim.statement.clone(),
                        verdict,
                        evidence: ann.message.clone(),
                        path: Some(ann.path.clone()),
                        start_line: Some(ann.line),
                        end_line: Some(ann.end_line.unwrap_or(ann.line)),
                        severity: Some(severity),
                    });
                }
            } else if let Some(ev) = matching_ev.first() {
                let (verdict, severity) = if ev.verified {
                    (CevV1Verdict::Verified, CevV1Severity::Notice)
                } else if claim.category == "structure" {
                    (CevV1Verdict::Unverified, CevV1Severity::Notice)
                } else {
                    (CevV1Verdict::Contradicted, CevV1Severity::Failure)
                };
                v1_claims.push(CevV1Claim {
                    id: claim.id.clone(),
                    claim: claim.statement.clone(),
                    verdict,
                    evidence: ev.summary.clone(),
                    path: ev.source_path.clone(),
                    start_line: ev.line,
                    end_line: ev.line,
                    severity: Some(severity),
                });
            } else {
                v1_claims.push(CevV1Claim {
                    id: claim.id.clone(),
                    claim: claim.statement.clone(),
                    verdict: CevV1Verdict::Unverified,
                    evidence: "No automated evidence item recorded for caller-supplied claim"
                        .into(),
                    path: claim.scope_paths.first().cloned(),
                    start_line: None,
                    end_line: None,
                    severity: Some(CevV1Severity::Notice),
                });
            }
        }

        let summary = if self.findings.is_empty() {
            format!(
                "CEV v1 passed for `{}` ({} claim(s) evaluated, 0 findings).",
                self.target_path,
                v1_claims.len()
            )
        } else {
            format!(
                "CEV v1 reported {} finding(s) for `{}`: {}",
                self.findings.len(),
                self.target_path,
                self.findings.join("; ")
            )
        };

        CevV1Report {
            cev_version: CEV_V1_VERSION.to_string(),
            conclusion,
            summary,
            claims: v1_claims,
            engine,
            duration_ms,
        }
    }
}

/// Pure, Zero-FS CEV v1 evaluation over an in-memory text payload.
pub fn evaluate_cev_v1_text(
    path: &str,
    raw: &str,
    input: &CevInput,
    engine: Option<String>,
) -> CevV1Report {
    let report = evaluate_cev_text(path, raw, input);
    report.to_v1(engine.or_else(|| Some("arks-agent-cev".into())), None)
}

/// Evaluate a filesystem path into a pure [`CevV1Report`] without stdout/stderr side effects.
pub fn evaluate_cev_v1(input: &CevInput, engine: Option<String>) -> CevV1Report {
    let started = Instant::now();
    let report = evaluate_cev(input);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    report.to_v1(
        engine.or_else(|| Some("arks-agent-cev".into())),
        Some(elapsed_ms),
    )
}

/// Deterministic JSON-in / JSON-out CEV v1 entrypoint for BYO servers and embedded runtimes.
///
/// When `text` is supplied in the JSON request, evaluation is 100% Zero-FS in memory;
/// otherwise `target_path` is inspected from disk.
pub fn evaluate_cev_v1_json(input_json: &str) -> Result<String, String> {
    if input_json.len() > MAX_CEV_INPUT_BYTES {
        return Err(format!(
            "CEV v1 JSON input ({} bytes) exceeds maximum allowed size ({MAX_CEV_INPUT_BYTES} bytes)",
            input_json.len()
        ));
    }
    let req: CevV1JsonRequest =
        serde_json::from_str(input_json).map_err(|e| format!("invalid CEV v1 JSON input: {e}"))?;
    if req.max_file_bytes > MAX_CEV_INPUT_BYTES {
        return Err(format!(
            "CEV v1 max_file_bytes ({}) exceeds maximum allowed size ({MAX_CEV_INPUT_BYTES} bytes)",
            req.max_file_bytes
        ));
    }
    let input = CevInput {
        target_path: req.target_path.clone(),
        claims: req.claims,
        max_file_bytes: req.max_file_bytes,
        check_hangul: req.check_hangul,
        check_evidence_honesty: req.check_evidence_honesty,
    };
    let report = match req.text.as_deref() {
        Some(raw) => evaluate_cev_v1_text(&req.target_path, raw, &input, req.engine),
        None => evaluate_cev_v1(&input, req.engine),
    };
    serde_json::to_string(&report).map_err(|e| format!("serialize CEV v1 JSON output: {e}"))
}

/// CLI handler for `arks agent cev-check [PATH] [--json]`.
pub(crate) fn cmd_cev_check(args: &[String]) -> ExitCode {
    let mut want_json = false;
    let mut positional_target: Option<PathBuf> = None;
    let mut after_double_dash = false;

    for arg in args {
        if !after_double_dash {
            match arg.as_str() {
                "-h" | "--help" => {
                    eprintln!(
                        "arks agent cev-check [PATH] [--json] — structural repository/config inspection (CEV v1 JSON with --json)"
                    );
                    return ExitCode::SUCCESS;
                }
                "--json" => {
                    want_json = true;
                    continue;
                }
                "--" => {
                    after_double_dash = true;
                    continue;
                }
                other if other.starts_with('-') => {
                    eprintln!("arks agent cev-check: unknown option `{other}`");
                    return ExitCode::from(2);
                }
                _ => {}
            }
        }
        if positional_target.is_some() {
            eprintln!("arks agent cev-check: unexpected extra argument `{arg}`");
            return ExitCode::from(2);
        }
        positional_target = Some(PathBuf::from(arg));
    }
    let target = positional_target.unwrap_or_else(|| PathBuf::from("."));

    let started = Instant::now();
    let report = inspect_path(&target);

    if want_json {
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let v1 = report.to_v1(Some("arks-agent-cev".into()), Some(elapsed_ms));
        match serde_json::to_string_pretty(&v1) {
            Ok(rendered) => println!("{rendered}"),
            Err(e) => {
                eprintln!("arks agent cev-check: json serialize failed: {e}");
                return ExitCode::from(1);
            }
        }
        return if matches!(
            v1.conclusion,
            CevV1Conclusion::Success | CevV1Conclusion::Neutral
        ) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    println!("path={}", target.display());
    if let Some(bytes) = report.bytes_scanned {
        println!("bytes={bytes}");
    }
    if !report.markers.is_empty() {
        let order = [
            ".spec",
            ".spec.local",
            "verify",
            "AGENTS.md",
            "docs/completion.md",
        ];
        for m in order {
            let present = report.markers.get(m).copied().unwrap_or(false);
            println!(
                "marker={} {}",
                m,
                if present { "present" } else { "absent" }
            );
        }
        let conf = config_path();
        println!(
            "agent_config={} {}",
            conf.display(),
            if conf.is_file() { "present" } else { "absent" }
        );
    }

    if report.findings.is_empty() {
        println!("cev_check=ok");
        ExitCode::SUCCESS
    } else {
        for f in &report.findings {
            eprintln!("finding: {f}");
        }
        println!("cev_check=findings");
        ExitCode::from(1)
    }
}
