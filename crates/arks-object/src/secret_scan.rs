//! Streaming, bounded-memory secret scanning and push-protection engine (`G69`).
//!
//! Designed for zero-dependency-bloat integration across local commits, Kinetic
//! drafts, and server-side `receive-pack` push protection:
//! - Strictly `O(1)` memory per blob via [`StreamingSecretScanner`] (line buffer
//!   capped at [`MAX_LINE_SCAN_BYTES`] with a 256-byte sliding overlap tail).
//! - Automatically skips binary blobs containing `0x00` within the first 8 KiB.
//! - High-precision detectors for cloud/forge/payment/chat tokens and PEM
//!   private key headers plus a Shannon-entropy heuristic for credential
//!   assignments.
//! - Redacted-by-construction [`SecretFinding`] (never stores or prints raw
//!   secret material).
//! - Audited inline suppression (`arks:allow-secret`), repository allowlists
//!   (`.arks-secret-allowlist` / `.git/arks/secret-allowlist`), and explicit
//!   emergency bypass (`ARKS_SECRET_SCAN_BYPASS=<reason>`).

#![forbid(unsafe_code)]

use arks_hash::{ObjectFormat, hash_bytes, hash_container_bytes};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// Default streaming read chunk size (64 KiB).
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// Maximum in-memory line window buffered per stream (4 KiB).
pub const MAX_LINE_SCAN_BYTES: usize = 4096;

/// Hard upper bound on findings emitted for a single blob.
pub const MAX_FINDINGS_PER_BLOB: usize = 32;

/// Inline same-line comment marker that suppresses secret scanning on that line.
pub const INLINE_ALLOW_MARKER: &str = "arks:allow-secret";

/// Environment variable providing an explicit audited bypass reason.
pub const BYPASS_ENV_VAR: &str = "ARKS_SECRET_SCAN_BYPASS";

/// Tracked repository allowlist file name.
pub const ALLOWLIST_FILENAME: &str = ".arks-secret-allowlist";

const BINARY_PROBE_BYTES: usize = 8 * 1024;
const LONG_LINE_OVERLAP_BYTES: usize = 256;
const HIGH_ENTROPY_THRESHOLD: f64 = 4.2;
const HIGH_ENTROPY_MIN_LEN: usize = 24;
const HIGH_ENTROPY_MAX_LEN: usize = 256;
const MAX_REMEDIATION_LISTED: usize = 16;

const AWS_PREFIXES: &[&str] = &["AKIA", "ASIA"];
const GH_SHORT_PREFIXES: &[&str] = &["ghp_", "gho_", "ghu_", "ghs_"];
const GH_FINE_PREFIX: &str = "github_pat_";
const GL_PREFIX: &str = "glpat-";
const PEM_OPEN: &str = "-----BEGIN ";
const PEM_CLOSE_TAIL: &str = "PRIVATE KEY-----";
const PEM_KINDS: &[&str] = &["", "RSA ", "EC ", "DSA ", "OPENSSH ", "PGP ", "ENCRYPTED "];
const STRIPE_PREFIXES: &[&str] = &["sk_live_", "rk_live_"];
const SLACK_HEAD: &str = "xox";

const SECRET_ASSIGNMENT_KEYS: &[&str] = &[
    "client_secret",
    "private_key",
    "access_key",
    "auth_token",
    "api_key",
    "apikey",
    "password",
    "passwd",
    "secret",
    "token",
];

const PLACEHOLDER_SUBSTRINGS: &[&str] = &["example", "changeme", "placeholder", "dummy", "xxxx"];

/// Redacted representation of a detected potential secret.
///
/// Raw secret bytes are NEVER stored on this type.
#[derive(Debug, Clone, PartialEq)]
pub struct SecretFinding {
    pub rule_id: String,
    pub path: String,
    pub line: usize,
    pub redacted_preview: String,
    pub secret_sha256: String,
    pub entropy: Option<f64>,
}

/// Repository secret-scanning allowlist and suppression policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretScanPolicy {
    /// Exact 64-character lowercase SHA-256 hex digests of allowlisted secrets.
    pub allowed_sha256: BTreeSet<String>,
    /// `(rule_id, path_prefix)` allowlist rules (e.g. `aws_access_key_id:fixtures/`).
    pub allowed_rule_paths: Vec<(String, String)>,
}

impl SecretScanPolicy {
    /// Create an empty policy with no allowlist entries.
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse `.arks-secret-allowlist` text into a [`SecretScanPolicy`].
    ///
    /// Ignores blank lines and `#` comments. Each non-empty entry may be:
    /// - an exact 64-hex `secret_sha256` digest, or
    /// - `<rule_id>:<path_prefix>` (use `*` as `rule_id` to match any rule).
    pub fn from_allowlist_text(text: &str) -> Self {
        let mut policy = Self::new();
        policy.load_allowlist_text(text);
        policy
    }

    /// Merge additional allowlist lines into this policy.
    pub fn load_allowlist_text(&mut self, text: &str) {
        for raw_line in text.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.allowed_sha256.insert(line.to_ascii_lowercase());
            } else if let Some((rule_id, path_prefix)) = line.split_once(':') {
                let rule = rule_id.trim();
                let prefix = normalize_rel_path(path_prefix.trim());
                if !rule.is_empty() && !prefix.is_empty() {
                    let pair = (rule.to_string(), prefix);
                    if !self.allowed_rule_paths.contains(&pair) {
                        self.allowed_rule_paths.push(pair);
                    }
                }
            }
        }
    }

    /// Merge another policy's entries into `self`.
    pub fn merge(&mut self, other: Self) {
        self.allowed_sha256.extend(other.allowed_sha256);
        for pair in other.allowed_rule_paths {
            if !self.allowed_rule_paths.contains(&pair) {
                self.allowed_rule_paths.push(pair);
            }
        }
    }

    /// Load repository-level allowlist files from `<common_dir>/arks/secret-allowlist`
    /// and (when available) `<work_tree>/.arks-secret-allowlist`.
    pub fn load_for_repo(common_dir: &Path, work_tree: Option<&Path>) -> Self {
        let mut policy = Self::new();
        let repo_allowlist = common_dir.join("arks").join("secret-allowlist");
        if let Ok(text) = fs::read_to_string(&repo_allowlist) {
            policy.load_allowlist_text(&text);
        }
        if let Some(wt) = work_tree {
            let wt_allowlist = wt.join(ALLOWLIST_FILENAME);
            if let Ok(text) = fs::read_to_string(&wt_allowlist) {
                policy.load_allowlist_text(&text);
            }
        }
        policy
    }

    /// Return `true` when `(rule_id, path, secret_sha256)` is explicitly allowlisted.
    pub fn is_allowed(&self, rule_id: &str, path: &str, secret_sha256: &str) -> bool {
        if self
            .allowed_sha256
            .contains(&secret_sha256.to_ascii_lowercase())
        {
            return true;
        }
        let norm_path = normalize_rel_path(path);
        self.allowed_rule_paths
            .iter()
            .any(|(r, prefix)| (r == "*" || r == rule_id) && norm_path.starts_with(prefix.as_str()))
    }

    /// Read an explicit audited bypass reason from `ARKS_SECRET_SCAN_BYPASS`.
    pub fn bypass_reason_from_env() -> Option<String> {
        let raw = std::env::var(BYPASS_ENV_VAR).ok();
        Self::parse_bypass_reason(raw.as_deref())
    }

    /// Parse a candidate bypass reason string (`None` when absent or whitespace-only).
    pub fn parse_bypass_reason(raw: Option<&str>) -> Option<String> {
        raw.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }
}

/// Compute a redacted preview showing at most the first 4 characters plus `...<redacted>`.
pub fn redact_secret(raw: &str) -> String {
    let prefix: String = raw.chars().take(4).collect();
    format!("{prefix}...<redacted>")
}

/// Compute lowercase 64-hex SHA-256 digest of a detected secret token.
pub fn secret_sha256_hex(raw: &str) -> String {
    let digest = match hash_bytes(ObjectFormat::Sha256, raw.as_bytes()) {
        Ok(d) => d,
        Err(_) => hash_container_bytes(ObjectFormat::Sha256, raw.as_bytes()),
    };
    let mut out = String::with_capacity(64);
    for b in digest.as_bytes() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Compute Shannon entropy in bits per byte for `s`.
pub fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts = [0usize; 256];
    for &b in s.as_bytes() {
        counts[usize::from(b)] += 1;
    }
    let len = s.len() as f64;
    let mut entropy = 0.0f64;
    for &c in &counts {
        if c > 0 {
            let p = (c as f64) / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

/// Format an actionable, strictly redacted remediation message for `findings`.
pub fn format_remediation_message(findings: &[SecretFinding]) -> String {
    let mut out = format!(
        "secret scan blocked {} potential secret(s):\n",
        findings.len()
    );
    for finding in findings.iter().take(MAX_REMEDIATION_LISTED) {
        if let Some(ent) = finding.entropy {
            let _ = writeln!(
                &mut out,
                "  - [{}] {}:{} preview={} sha256={} entropy={ent:.2}",
                finding.rule_id,
                finding.path,
                finding.line,
                finding.redacted_preview,
                finding.secret_sha256
            );
        } else {
            let _ = writeln!(
                &mut out,
                "  - [{}] {}:{} preview={} sha256={}",
                finding.rule_id,
                finding.path,
                finding.line,
                finding.redacted_preview,
                finding.secret_sha256
            );
        }
    }
    if findings.len() > MAX_REMEDIATION_LISTED {
        let omitted = findings.len() - MAX_REMEDIATION_LISTED;
        let _ = writeln!(
            &mut out,
            "  ... and {omitted} additional finding(s) omitted"
        );
    }
    out.push_str(
        "Remediation:\n\
         \x20 1. Remove the secret from tracked files and rotate or revoke it immediately.\n\
         \x20 2. For deliberate test fixtures, add inline `arks:allow-secret` on the same line.\n\
         \x20 3. Or add `<secret_sha256>` or `<rule_id>:<path_prefix>` to `.arks-secret-allowlist` (or `.git/arks/secret-allowlist`).\n\
         \x20 4. Emergency audited bypass: set `ARKS_SECRET_SCAN_BYPASS=<reason>`.",
    );
    out
}

/// Scan an arbitrary [`Read`] stream in bounded [`STREAM_CHUNK_BYTES`] chunks.
pub fn scan_reader<R: Read>(
    reader: &mut R,
    path: &str,
    policy: &SecretScanPolicy,
) -> io::Result<Vec<SecretFinding>> {
    let mut scanner = StreamingSecretScanner::new(path, policy);
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        scanner.push_chunk(&buf[..n]);
        if scanner.is_binary() || scanner.findings_capped() {
            break;
        }
    }
    Ok(scanner.finish())
}

/// Bounded-memory, chunk-boundary-safe streaming secret scanner.
pub struct StreamingSecretScanner<'a> {
    path: String,
    policy: &'a SecretScanPolicy,
    line_buf: Vec<u8>,
    line_num: usize,
    probe_bytes_seen: usize,
    is_binary: bool,
    findings: Vec<SecretFinding>,
    seen_line_hashes: BTreeSet<(usize, String)>,
    suppressed_count: usize,
}

impl<'a> StreamingSecretScanner<'a> {
    /// Construct a new streaming scanner for `path` governed by `policy`.
    pub fn new(path: impl Into<String>, policy: &'a SecretScanPolicy) -> Self {
        Self {
            path: path.into(),
            policy,
            line_buf: Vec::with_capacity(MAX_LINE_SCAN_BYTES),
            line_num: 1,
            probe_bytes_seen: 0,
            is_binary: false,
            findings: Vec::new(),
            seen_line_hashes: BTreeSet::new(),
            suppressed_count: 0,
        }
    }

    /// Feed an arbitrarily sized byte chunk into the scanner.
    pub fn push_chunk(&mut self, chunk: &[u8]) {
        if chunk.is_empty() || self.is_binary || self.findings_capped() {
            return;
        }
        if self.probe_bytes_seen < BINARY_PROBE_BYTES {
            let probe_len = chunk.len().min(BINARY_PROBE_BYTES - self.probe_bytes_seen);
            if chunk[..probe_len].contains(&0u8) {
                self.is_binary = true;
                self.findings.clear();
                self.line_buf.clear();
                return;
            }
            self.probe_bytes_seen += probe_len;
        }

        let mut remaining = chunk;
        while !remaining.is_empty() && !self.findings_capped() {
            if let Some(nl_pos) = remaining.iter().position(|&b| b == b'\n') {
                let seg = &remaining[..nl_pos];
                self.append_segment(seg, true);
                remaining = &remaining[nl_pos + 1..];
                self.line_num = self.line_num.saturating_add(1);
            } else {
                self.append_segment(remaining, false);
                break;
            }
        }
    }

    /// Finalize scanning any trailing unterminated line and return collected findings.
    pub fn finish(mut self) -> Vec<SecretFinding> {
        if !self.is_binary && !self.line_buf.is_empty() && !self.findings_capped() {
            let line = std::mem::take(&mut self.line_buf);
            self.scan_line_bytes(&line);
        }
        self.findings
    }

    /// Number of lines or matches suppressed by `arks:allow-secret` or policy allowlists.
    pub fn suppressed_count(&self) -> usize {
        self.suppressed_count
    }

    /// Returns `true` if a `0x00` NUL byte was observed within the initial 8 KiB probe.
    pub fn is_binary(&self) -> bool {
        self.is_binary
    }

    /// Current buffered bytes in the bounded line window (always `<= MAX_LINE_SCAN_BYTES`).
    pub fn buffer_len(&self) -> usize {
        self.line_buf.len()
    }

    /// Current allocated capacity of the bounded line window.
    pub fn buffer_capacity(&self) -> usize {
        self.line_buf.capacity()
    }

    fn findings_capped(&self) -> bool {
        self.findings.len() >= MAX_FINDINGS_PER_BLOB
    }

    fn append_segment(&mut self, mut seg: &[u8], end_of_line: bool) {
        while !seg.is_empty() && !self.findings_capped() {
            let space = MAX_LINE_SCAN_BYTES.saturating_sub(self.line_buf.len());
            if seg.len() <= space {
                self.line_buf.extend_from_slice(seg);
                break;
            }
            self.line_buf.extend_from_slice(&seg[..space]);
            seg = &seg[space..];

            let mut line = std::mem::take(&mut self.line_buf);
            self.scan_line_bytes(&line);

            let mut keep_from = line.len().saturating_sub(LONG_LINE_OVERLAP_BYTES);
            // Avoid splitting a multi-byte UTF-8 sequence when sliding the overlap tail.
            let mut steps = 0usize;
            while keep_from < line.len() && (line[keep_from] & 0xC0) == 0x80 && steps < 3 {
                keep_from += 1;
                steps += 1;
            }
            line.drain(..keep_from);
            self.line_buf = line;
        }

        if end_of_line && !self.findings_capped() {
            let mut line = std::mem::take(&mut self.line_buf);
            self.scan_line_bytes(&line);
            line.clear();
            self.line_buf = line;
        }
    }

    fn scan_line_bytes(&mut self, raw: &[u8]) {
        if raw.is_empty() || self.findings_capped() {
            return;
        }
        let stripped = raw.strip_suffix(b"\r").unwrap_or(raw);
        if stripped.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(stripped);
        if text.contains(INLINE_ALLOW_MARKER) {
            self.suppressed_count = self.suppressed_count.saturating_add(1);
            return;
        }
        self.scan_line_text(&text);
    }

    fn record_match(&mut self, rule_id: &str, raw_secret: &str, entropy: Option<f64>) {
        if self.findings_capped() {
            return;
        }
        let sha256 = secret_sha256_hex(raw_secret);
        if !self
            .seen_line_hashes
            .insert((self.line_num, sha256.clone()))
        {
            return;
        }
        if self.policy.is_allowed(rule_id, &self.path, &sha256) {
            self.suppressed_count = self.suppressed_count.saturating_add(1);
            return;
        }
        self.findings.push(SecretFinding {
            rule_id: rule_id.to_string(),
            path: self.path.clone(),
            line: self.line_num,
            redacted_preview: redact_secret(raw_secret),
            secret_sha256: sha256,
            entropy,
        });
    }

    fn scan_line_text(&mut self, line: &str) {
        // 1. High-precision structured token detectors first (prevent duplicate
        //    high_entropy_secret findings for the same token via seen_line_hashes).
        self.detect_aws_access_key_id(line);
        self.detect_github_pat(line);
        self.detect_gitlab_pat(line);
        self.detect_private_key_pem(line);
        self.detect_stripe_live_key(line);
        self.detect_slack_token(line);
        // 2. High-entropy credential assignment heuristic.
        self.detect_high_entropy_secret(line);
    }

    fn detect_aws_access_key_id(&mut self, line: &str) {
        let bytes = line.as_bytes();
        for &prefix in AWS_PREFIXES {
            let mut offset = 0usize;
            while offset < line.len() && !self.findings_capped() {
                let Some(rel) = line[offset..].find(prefix) else {
                    break;
                };
                let pos = offset + rel;
                let end = pos + 20;
                if is_left_word_boundary(bytes, pos)
                    && end <= bytes.len()
                    && bytes[pos + 4..end]
                        .iter()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                    && (end == bytes.len() || !bytes[end].is_ascii_alphanumeric())
                {
                    self.record_match("aws_access_key_id", &line[pos..end], None);
                    offset = end;
                } else {
                    offset = pos + 4;
                }
            }
        }
    }

    fn detect_github_pat(&mut self, line: &str) {
        let bytes = line.as_bytes();
        // Classic 40-char tokens: ghp_/gho_/ghu_/ghs_ + 36 [A-Za-z0-9].
        for &prefix in GH_SHORT_PREFIXES {
            let mut offset = 0usize;
            while offset < line.len() && !self.findings_capped() {
                let Some(rel) = line[offset..].find(prefix) else {
                    break;
                };
                let pos = offset + rel;
                let tail_start = pos + prefix.len();
                let run = bytes[tail_start..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                if is_left_word_boundary(bytes, pos) && run == 36 {
                    let end = tail_start + run;
                    self.record_match("github_pat", &line[pos..end], None);
                    offset = end;
                } else {
                    offset = tail_start;
                }
            }
        }
        // Fine-grained PATs: github_pat_ + >= 20 [A-Za-z0-9_] containing `_`.
        let mut offset = 0usize;
        while offset < line.len() && !self.findings_capped() {
            let Some(rel) = line[offset..].find(GH_FINE_PREFIX) else {
                break;
            };
            let pos = offset + rel;
            let tail_start = pos + GH_FINE_PREFIX.len();
            let run = bytes[tail_start..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
                .count();
            if is_left_word_boundary(bytes, pos)
                && run >= 20
                && bytes[tail_start..tail_start + run].contains(&b'_')
            {
                let end = tail_start + run;
                self.record_match("github_pat", &line[pos..end], None);
                offset = end;
            } else {
                offset = tail_start;
            }
        }
    }

    fn detect_gitlab_pat(&mut self, line: &str) {
        let bytes = line.as_bytes();
        let mut offset = 0usize;
        while offset < line.len() && !self.findings_capped() {
            let Some(rel) = line[offset..].find(GL_PREFIX) else {
                break;
            };
            let pos = offset + rel;
            let tail_start = pos + GL_PREFIX.len();
            let run = bytes[tail_start..]
                .iter()
                .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_' || **b == b'-')
                .count();
            if is_left_word_boundary(bytes, pos) && run >= 20 {
                let end = tail_start + run;
                self.record_match("gitlab_pat", &line[pos..end], None);
                offset = end;
            } else {
                offset = tail_start;
            }
        }
    }

    fn detect_private_key_pem(&mut self, line: &str) {
        let mut offset = 0usize;
        while offset < line.len() && !self.findings_capped() {
            let Some(rel) = line[offset..].find(PEM_OPEN) else {
                break;
            };
            let pos = offset + rel;
            let after_open = &line[pos + PEM_OPEN.len()..];
            let mut matched_len = None;
            for &kind in PEM_KINDS {
                if let Some(after_kind) = after_open.strip_prefix(kind)
                    && after_kind.starts_with(PEM_CLOSE_TAIL)
                {
                    matched_len = Some(PEM_OPEN.len() + kind.len() + PEM_CLOSE_TAIL.len());
                    break;
                }
            }
            if let Some(mlen) = matched_len {
                let end = pos + mlen;
                self.record_match("private_key_pem", &line[pos..end], None);
                offset = end;
            } else {
                offset = pos + PEM_OPEN.len();
            }
        }
    }

    fn detect_stripe_live_key(&mut self, line: &str) {
        let bytes = line.as_bytes();
        for &prefix in STRIPE_PREFIXES {
            let mut offset = 0usize;
            while offset < line.len() && !self.findings_capped() {
                let Some(rel) = line[offset..].find(prefix) else {
                    break;
                };
                let pos = offset + rel;
                let tail_start = pos + prefix.len();
                let run = bytes[tail_start..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                if is_left_word_boundary(bytes, pos) && run >= 24 {
                    let end = tail_start + run;
                    self.record_match("stripe_live_key", &line[pos..end], None);
                    offset = end;
                } else {
                    offset = tail_start;
                }
            }
        }
    }

    fn detect_slack_token(&mut self, line: &str) {
        let bytes = line.as_bytes();
        let mut offset = 0usize;
        while offset < line.len() && !self.findings_capped() {
            let Some(rel) = line[offset..].find(SLACK_HEAD) else {
                break;
            };
            let pos = offset + rel;
            let tail_start = pos + 5;
            if is_left_word_boundary(bytes, pos)
                && tail_start < bytes.len()
                && matches!(bytes[pos + 3], b'b' | b'a' | b'p' | b'r' | b's')
                && bytes[pos + 4] == b'-'
            {
                let mut run = bytes[tail_start..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric() || **b == b'-')
                    .count();
                while run > 0 && bytes[tail_start + run - 1] == b'-' {
                    run -= 1;
                }
                let tail = &bytes[tail_start..tail_start + run];
                let has_digit = tail.iter().any(u8::is_ascii_digit);
                let has_alpha_or_dash =
                    tail.iter().any(u8::is_ascii_alphabetic) || tail.contains(&b'-');
                if tail.len() >= 10 && has_digit && has_alpha_or_dash {
                    let end = tail_start + run;
                    self.record_match("slack_token", &line[pos..end], None);
                    offset = end;
                    continue;
                }
            }
            offset = pos + SLACK_HEAD.len();
        }
    }

    fn detect_high_entropy_secret(&mut self, line: &str) {
        let lower = line.to_ascii_lowercase();
        let bytes = line.as_bytes();
        let lower_bytes = lower.as_bytes();

        for &kw in SECRET_ASSIGNMENT_KEYS {
            let mut offset = 0usize;
            while offset < lower.len() && !self.findings_capped() {
                let Some(rel) = lower[offset..].find(kw) else {
                    break;
                };
                let pos = offset + rel;
                let kw_end = pos + kw.len();
                offset = kw_end;

                // Ensure the keyword is not glued inside a longer English word
                // (e.g. `tokenizer`, `secretariat`), while allowing identifier
                // prefixes/suffixes separated by `_` or `-` (e.g. `MY_API_KEY`).
                if pos > 0 && lower_bytes[pos - 1].is_ascii_alphabetic() {
                    continue;
                }
                if kw_end < lower_bytes.len() && lower_bytes[kw_end].is_ascii_alphabetic() {
                    continue;
                }

                let mut cursor = kw_end;
                // Allow optional identifier suffix like `_id`/`_val`/`1` (bounded).
                let suffix_limit = (cursor + 16).min(bytes.len());
                while cursor < suffix_limit
                    && (bytes[cursor].is_ascii_alphanumeric()
                        || bytes[cursor] == b'_'
                        || bytes[cursor] == b'-')
                {
                    cursor += 1;
                }
                // Optional closing quote on JSON/YAML/TOML key names.
                if cursor < bytes.len() && matches!(bytes[cursor], b'"' | b'\'' | b'`') {
                    cursor += 1;
                }
                while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
                    cursor += 1;
                }
                if cursor >= bytes.len() {
                    continue;
                }

                // Expect `=`, `:=`, or `:` (never `==` or `::`).
                let (op_is_colon, after_op) = match bytes[cursor] {
                    b'=' => {
                        if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'=' {
                            continue;
                        }
                        (false, cursor + 1)
                    }
                    b':' => {
                        if cursor + 1 < bytes.len() && bytes[cursor + 1] == b':' {
                            continue;
                        }
                        if cursor + 1 < bytes.len() && bytes[cursor + 1] == b'=' {
                            (false, cursor + 2)
                        } else {
                            (true, cursor + 1)
                        }
                    }
                    _ => continue,
                };

                if let Some((val, ent)) = extract_and_score_candidate(line, after_op) {
                    self.record_match("high_entropy_secret", val, Some(ent));
                    continue;
                }

                // Support typed declarations such as `const API_KEY: &str = "<secret>";`.
                if op_is_colon {
                    let search_end = (after_op + 48).min(bytes.len());
                    for (rel_idx, &b) in bytes[after_op..search_end].iter().enumerate() {
                        if matches!(b, b';' | b'"' | b'\'' | b'`') {
                            break;
                        }
                        if b == b'=' {
                            let eq_idx = after_op + rel_idx;
                            if eq_idx + 1 < bytes.len() && bytes[eq_idx + 1] == b'=' {
                                break;
                            }
                            if let Some((val, ent)) = extract_and_score_candidate(line, eq_idx + 1)
                            {
                                self.record_match("high_entropy_secret", val, Some(ent));
                            }
                            break;
                        }
                    }
                }
            }
        }
    }
}

fn is_left_word_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_')
}

fn normalize_rel_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_string()
}

fn extract_and_score_candidate(line: &str, start: usize) -> Option<(&str, f64)> {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }

    let val = if matches!(bytes[i], b'"' | b'\'' | b'`') {
        let quote = bytes[i];
        let val_start = i + 1;
        let mut j = val_start;
        let mut escaped = false;
        while j < bytes.len() {
            let b = bytes[j];
            if escaped {
                escaped = false;
                j += 1;
                continue;
            }
            if b == b'\\' {
                escaped = true;
                j += 1;
                continue;
            }
            if b == quote {
                break;
            }
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != quote {
            return None;
        }
        &line[val_start..j]
    } else {
        let val_start = i;
        let mut j = val_start;
        while j < bytes.len()
            && !bytes[j].is_ascii_whitespace()
            && !matches!(
                bytes[j],
                b';' | b','
                    | b')'
                    | b']'
                    | b'}'
                    | b'('
                    | b'['
                    | b'{'
                    | b'"'
                    | b'\''
                    | b'`'
                    | b'<'
                    | b'>'
            )
        {
            j += 1;
        }
        &line[val_start..j]
    };

    if !(HIGH_ENTROPY_MIN_LEN..=HIGH_ENTROPY_MAX_LEN).contains(&val.len()) {
        return None;
    }
    if val
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }

    let lower_val = val.to_ascii_lowercase();
    if PLACEHOLDER_SUBSTRINGS
        .iter()
        .any(|needle| lower_val.contains(needle))
    {
        return None;
    }

    let has_upper = val.bytes().any(|b| b.is_ascii_uppercase());
    let has_lower = val.bytes().any(|b| b.is_ascii_lowercase());
    let has_digit = val.bytes().any(|b| b.is_ascii_digit());
    let has_symbol = val
        .bytes()
        .any(|b| b.is_ascii_graphic() && !b.is_ascii_alphanumeric());
    let class_count = usize::from(has_upper)
        + usize::from(has_lower)
        + usize::from(has_digit)
        + usize::from(has_symbol);
    if class_count < 3 {
        return None;
    }

    let ent = shannon_entropy(val);
    if ent < HIGH_ENTROPY_THRESHOLD {
        return None;
    }
    Some((val, ent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn syn_aws_akia() -> String {
        format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE")
    }

    fn syn_aws_asia() -> String {
        format!("{}{}", "ASIA", "7Q2W4E6R8T0Y1U3I")
    }

    fn syn_gh_classic() -> String {
        format!("{}{}", "ghp_", "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5")
    }

    fn syn_gh_fine() -> String {
        format!(
            "{}{}{}",
            "github_pat_", "11ABCDEFG22", "_hIjKlMnOpQrStUvWxYz0123456789"
        )
    }

    fn syn_gitlab() -> String {
        format!("{}{}", "glpat-", "aB3dE5fG7hI9jK1lM3nO5pQ")
    }

    fn syn_pem(kind: &str) -> String {
        if kind.is_empty() {
            format!("-----{} {}-----", "BEGIN", "PRIVATE KEY")
        } else {
            format!("-----{} {kind} {}-----", "BEGIN", "PRIVATE KEY")
        }
    }

    fn syn_stripe() -> String {
        format!("{}{}", "sk_live_", "51AbCdEfGhIjKlMnOpQrStUvWxYz0123")
    }

    fn syn_slack() -> String {
        format!("{}{}-{}", "xox", "b", "1234567890-abcdefGHIJ123")
    }

    fn syn_high_entropy_val() -> String {
        format!("{}{}", "k9X!mP4#qR7%vN2$", "wL8&zB5*cT3^fH6y")
    }

    #[test]
    fn detects_all_seven_secret_classes_and_redacts_previews() {
        let policy = SecretScanPolicy::new();
        let samples: Vec<(&str, String, String)> = vec![
            (
                "aws_access_key_id",
                syn_aws_akia(),
                format!("aws_id = \"{}\"\n", syn_aws_akia()),
            ),
            (
                "aws_access_key_id",
                syn_aws_asia(),
                format!("TEMP_KEY={}\n", syn_aws_asia()),
            ),
            (
                "github_pat",
                syn_gh_classic(),
                format!("token: {}\n", syn_gh_classic()),
            ),
            (
                "github_pat",
                syn_gh_fine(),
                format!("GH={}\n", syn_gh_fine()),
            ),
            (
                "gitlab_pat",
                syn_gitlab(),
                format!("GL_TOKEN=\"{}\"\n", syn_gitlab()),
            ),
            (
                "private_key_pem",
                syn_pem("RSA"),
                format!("{}\nMIIE_BODY\n", syn_pem("RSA")),
            ),
            (
                "private_key_pem",
                syn_pem("OPENSSH"),
                format!("{}\n", syn_pem("OPENSSH")),
            ),
            ("private_key_pem", syn_pem(""), format!("{}\n", syn_pem(""))),
            (
                "stripe_live_key",
                syn_stripe(),
                format!("stripe = '{}'\n", syn_stripe()),
            ),
            (
                "slack_token",
                syn_slack(),
                format!("slack_bot={}\n", syn_slack()),
            ),
            (
                "high_entropy_secret",
                syn_high_entropy_val(),
                format!("client_secret = \"{}\"\n", syn_high_entropy_val()),
            ),
        ];

        for (expected_rule, raw_secret, payload) in samples {
            let mut cur = Cursor::new(payload.as_bytes());
            let findings = scan_reader(&mut cur, "src/config.rs", &policy).unwrap();
            assert_eq!(
                findings.len(),
                1,
                "expected 1 finding for rule {expected_rule}, got {findings:?}"
            );
            let f = &findings[0];
            assert_eq!(f.rule_id, expected_rule);
            assert_eq!(f.path, "src/config.rs");
            assert_eq!(f.line, 1);
            assert_eq!(f.secret_sha256, secret_sha256_hex(&raw_secret));
            assert!(f.redacted_preview.ends_with("...<redacted>"));
            assert!(
                !f.redacted_preview.contains(&raw_secret),
                "preview must NEVER contain full raw secret"
            );
            let msg = format_remediation_message(&findings);
            assert!(
                !msg.contains(&raw_secret),
                "remediation message must NEVER contain full raw secret"
            );
            assert!(msg.contains(&f.secret_sha256));
            if expected_rule == "high_entropy_secret" {
                assert!(f.entropy.is_some_and(|e| e >= HIGH_ENTROPY_THRESHOLD));
            }
        }
    }

    #[test]
    fn chunk_boundary_splitting_detects_secrets_for_1_7_and_64k_chunks() {
        let policy = SecretScanPolicy::new();
        let aws = syn_aws_akia();
        let gh = syn_gh_classic();
        let pem = syn_pem("EC");
        let high = syn_high_entropy_val();
        let doc = format!(
            "line1 clean\r\nkey1={aws}\n{pem}\r\n{gh}\nconst API_KEY: &str = \"{high}\";\n"
        );
        let bytes = doc.as_bytes();

        for chunk_size in [1usize, 7, 13, 64, STREAM_CHUNK_BYTES] {
            let mut scanner = StreamingSecretScanner::new("chunked.rs", &policy);
            for part in bytes.chunks(chunk_size) {
                scanner.push_chunk(part);
            }
            let findings = scanner.finish();
            assert_eq!(
                findings.len(),
                4,
                "chunk_size={chunk_size} findings={findings:?}"
            );
            assert_eq!(findings[0].rule_id, "aws_access_key_id");
            assert_eq!(findings[0].line, 2);
            assert_eq!(findings[1].rule_id, "private_key_pem");
            assert_eq!(findings[1].line, 3);
            assert_eq!(findings[2].rule_id, "github_pat");
            assert_eq!(findings[2].line, 4);
            assert_eq!(findings[3].rule_id, "high_entropy_secret");
            assert_eq!(findings[3].line, 5);
        }
    }

    #[test]
    fn binary_blobs_are_skipped_automatically() {
        let policy = SecretScanPolicy::new();
        let mut blob = Vec::new();
        blob.extend_from_slice(format!("k={}\n", syn_aws_akia()).as_bytes());
        blob.resize(1024, b'A');
        blob.push(0x00); // NUL within first 8 KiB
        blob.extend_from_slice(format!("g={}\n", syn_gh_classic()).as_bytes());

        let mut scanner = StreamingSecretScanner::new("image.bin", &policy);
        for chunk in blob.chunks(128) {
            scanner.push_chunk(chunk);
        }
        assert!(scanner.is_binary());
        let findings = scanner.finish();
        assert!(findings.is_empty(), "binary blob must produce 0 findings");
    }

    #[test]
    fn two_mib_single_long_line_keeps_bounded_buffer_and_detects_straddling_secret() {
        let policy = SecretScanPolicy::new();
        let total_len = 2 * 1024 * 1024;
        let aws = syn_aws_akia();
        let gh = syn_gh_classic();

        // Build a 2 MiB single line with NO newlines and secrets placed right across
        // MAX_LINE_SCAN_BYTES (4096) and near the 2 MiB end.
        let mut stream = vec![b' '; total_len];
        let pos1 = MAX_LINE_SCAN_BYTES - 8;
        stream[pos1..pos1 + aws.len()].copy_from_slice(aws.as_bytes());
        let pos2 = total_len - 128;
        stream[pos2..pos2 + gh.len()].copy_from_slice(gh.as_bytes());

        let mut scanner = StreamingSecretScanner::new("minified.js", &policy);
        for chunk in stream.chunks(STREAM_CHUNK_BYTES) {
            scanner.push_chunk(chunk);
            assert!(
                scanner.buffer_len() <= MAX_LINE_SCAN_BYTES,
                "line buffer exceeded MAX_LINE_SCAN_BYTES: {}",
                scanner.buffer_len()
            );
            assert!(
                scanner.buffer_capacity() <= MAX_LINE_SCAN_BYTES * 2,
                "line buffer capacity grew unbounded: {}",
                scanner.buffer_capacity()
            );
        }
        let findings = scanner.finish();
        assert_eq!(findings.len(), 2, "findings={findings:?}");
        assert_eq!(findings[0].rule_id, "aws_access_key_id");
        assert_eq!(findings[1].rule_id, "github_pat");
    }

    #[test]
    fn inline_suppression_and_allowlist_controls() {
        let aws = syn_aws_akia();
        let stripe = syn_stripe();
        let gitlab = syn_gitlab();

        // 1. Inline suppression increments audited suppressed_count.
        let inline_doc = format!("key = \"{aws}\" // arks:allow-secret\n");
        let empty_policy = SecretScanPolicy::new();
        let mut scanner = StreamingSecretScanner::new("fixture.rs", &empty_policy);
        scanner.push_chunk(inline_doc.as_bytes());
        assert_eq!(scanner.suppressed_count(), 1);
        assert!(scanner.finish().is_empty());

        // 2. Allowlist via exact SHA-256 + rule:path_prefix.
        let allow_text = format!(
            "# comment line\n\n{}\nstripe_live_key:fixtures/payments/\n",
            secret_sha256_hex(&aws)
        );
        let policy = SecretScanPolicy::from_allowlist_text(&allow_text);

        let mut cur1 = Cursor::new(format!("a={aws}\n").into_bytes());
        assert!(
            scan_reader(&mut cur1, "src/any.rs", &policy)
                .unwrap()
                .is_empty()
        );

        let mut cur2 = Cursor::new(format!("s={stripe}\n").into_bytes());
        assert!(
            scan_reader(&mut cur2, "fixtures/payments/demo.rs", &policy)
                .unwrap()
                .is_empty()
        );

        let mut cur3 = Cursor::new(format!("s={stripe}\n").into_bytes());
        assert_eq!(
            scan_reader(&mut cur3, "src/live.rs", &policy)
                .unwrap()
                .len(),
            1
        );

        let mut cur4 = Cursor::new(format!("g={gitlab}\n").into_bytes());
        assert_eq!(
            scan_reader(&mut cur4, "fixtures/payments/demo.rs", &policy)
                .unwrap()
                .len(),
            1
        );

        // 3. Bypass reason parsing.
        assert_eq!(SecretScanPolicy::parse_bypass_reason(None), None);
        assert_eq!(SecretScanPolicy::parse_bypass_reason(Some("   ")), None);
        assert_eq!(
            SecretScanPolicy::parse_bypass_reason(Some("  incident-123  ")),
            Some("incident-123".to_string())
        );
    }

    #[test]
    fn zero_false_positives_on_normal_rust_json_and_hex_oids() {
        let policy = SecretScanPolicy::new();
        let aws = syn_aws_akia();
        let mut sample = String::from(
            r#"
// Normal Rust code, JSON fixtures, and Git SHA-1 / SHA-256 hex OIDs.
pub const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
pub const EMPTY_BLOB_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
let token_hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
let api_key = "example_NotARealSecret123!@#4567890";
let password = "changeme_SuperSecret987!@#4567890";
let client_secret = "placeholder_AbCdEf123456!@#$%^&*";
let secret_val = "dummy_XyZ987654321!@#$%^&*()";
let auth_token = "xxxx_AbCdEf123456!@#$%^&*()";
let tokenizer = "K9x!mP4#qR7%vN2$wL8&zB5*cT3^fH6y";
let sk_test = "sk_test_51AbCdEfGhIjKlMnOpQrStUvWxYz0123";
{"commit": "b6fc4c620b67d95f953a5c1c1230aaab5db5a1b0", "status": "ok"}
"#,
        );
        sample.push_str(&format!(
            "let not_aws = \"FOO{aws}\";\nlet too_long_aws = \"{aws}Z\";\n"
        ));
        let mut cur = Cursor::new(sample.as_bytes());
        let findings = scan_reader(&mut cur, "src/lib.rs", &policy).unwrap();
        assert!(
            findings.is_empty(),
            "normal code must produce 0 false positives, got {findings:?}"
        );
    }

    #[test]
    fn findings_capped_at_max_per_blob() {
        let policy = SecretScanPolicy::new();
        let aws = syn_aws_akia();
        let mut dense = String::new();
        for i in 0..50 {
            dense.push_str(&format!("line_{i} = \"{aws}\"\n"));
        }
        let mut cur = Cursor::new(dense.as_bytes());
        let findings = scan_reader(&mut cur, "dense.txt", &policy).unwrap();
        assert_eq!(findings.len(), MAX_FINDINGS_PER_BLOB);
    }
}
