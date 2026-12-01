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

use serde::{Deserialize, Serialize};

use crate::provider::config_path;

/// Stable schema identifier for serialized [`CevReport`] JSON payloads.
pub const CEV_SCHEMA_VERSION: &str = "arks-agent-cev/v1";

/// Default per-file byte limit before skipping full content scans to bound memory.
pub const DEFAULT_MAX_FILE_BYTES: usize = 512 * 1024;

/// Maximum annotations emitted per rule per file to keep reports bounded.
const MAX_ANNOTATIONS_PER_RULE: usize = 64;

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

fn oversized_report(path: &str, file_bytes: u64, input: &CevInput) -> CevReport {
    let mut claims = input.claims.clone();
    let claim_id = "cev.max_file_bytes".to_string();
    let msg = format!(
        "file size {file_bytes} bytes exceeds {} byte threshold — skipped for full scan",
        input.max_file_bytes
    );
    claims.push(CevClaim {
        id: claim_id.clone(),
        statement: format!(
            "Inspected file size stays within {} byte full-scan budget",
            input.max_file_bytes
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
    if raw.len() > input.max_file_bytes {
        return oversized_report(path, raw.len() as u64, input);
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
        if let Ok(meta) = fs::metadata(target) {
            if meta.len() > input.max_file_bytes as u64 {
                return oversized_report(&input.target_path, meta.len(), input);
            }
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

/// CLI handler for `arks agent cev-check [PATH] [--json]`.
pub(crate) fn cmd_cev_check(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("arks agent cev-check [PATH] [--json] — structural repository/config inspection");
        return ExitCode::SUCCESS;
    }
    let want_json = args.iter().any(|a| a == "--json");
    let target = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    let report = inspect_path(&target);

    if want_json {
        match serde_json::to_string_pretty(&report) {
            Ok(rendered) => println!("{rendered}"),
            Err(e) => {
                eprintln!("arks agent cev-check: json serialize failed: {e}");
                return ExitCode::from(1);
            }
        }
        return if report.findings.is_empty() && report.verdict == CevVerdict::Pass {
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
