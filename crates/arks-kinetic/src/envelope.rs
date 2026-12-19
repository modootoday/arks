//! Stable `ChangeUid`, `KineticEnvelope`, mutation lineage, provenance headers,
//! and portable `Arks-Change-Id` Git commit trailer codec.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.2, OD-2.

use crate::atomic::now_ms;
use crate::error::KineticError;
use arks_lease::trailers::{
    is_valid_stable_change_id, parse_clone_free_trailers, visit_unmasked_trailer_lines,
};
use arks_oid::Oid;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Crockford Base32 lowercase alphabet (omits `i`, `l`, `o`, `u` for readability).
const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Standard portable Git commit trailer key (OD-2).
pub const CHANGE_ID_TRAILER_KEY: &str = "Arks-Change-Id";

/// Standard Gerrit / classic Git commit trailer key recognized as a fallback change identifier.
pub const STANDARD_CHANGE_ID_TRAILER_KEY: &str = "Change-Id";

/// Optional stack grouping trailer key (`Arks-Stack: <stack-id>`).
pub const STACK_TRAILER_KEY: &str = "Arks-Stack";

static UID_SEQ: AtomicU64 = AtomicU64::new(0);

/// 128-bit stable logical change identity preserved across commit rewrites
/// (`amend`, `rebase`, `split`, `absorb`, `restack`, `converge`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChangeUid([u8; 16]);

impl ChangeUid {
    /// Construct from raw 16 bytes.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Raw 16-byte representation.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Generate a fresh time-ordered, collision-resistant 128-bit `ChangeUid`
    /// (48-bit millisecond timestamp prefix + 80-bit SHA-256 entropy mix).
    pub fn generate() -> Self {
        let ts = now_ms();
        let seq = UID_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tid = format!("{:?}", std::thread::current().id());

        let mut hasher = Sha256::new();
        hasher.update(b"arks-change-uid-v2\0");
        hasher.update(ts.to_be_bytes());
        hasher.update(seq.to_be_bytes());
        hasher.update(pid.to_be_bytes());
        hasher.update(tid.as_bytes());
        let hash = hasher.finalize();

        let mut bytes = [0u8; 16];
        // Uniformly distributed 128-bit ID so short Crockford Base32 prefixes (`k-xxxxxxxx`)
        // are immediately unique even across bursts of commits within the same millisecond.
        bytes.copy_from_slice(&hash[0..16]);
        Self(bytes)
    }

    /// Deterministically synthesize a `ChangeUid` for a stock-Git commit that
    /// carries neither a `meta` envelope nor an `Arks-Change-Id` trailer.
    pub fn synthetic_for_commit(oid: &Oid) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"arks-synth-change-v2\0");
        hasher.update(oid.as_bytes());
        let hash = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash[0..16]);
        Self(bytes)
    }

    /// Deterministically derive a stable 128-bit `ChangeUid` from a change trailer
    /// string (`Arks-Change-Id` or `Change-Id`).
    ///
    /// If `raw` is already a canonical 26-character Crockford Base32 `ChangeUid`,
    /// returns it verbatim; otherwise derives a collision-resistant 128-bit ID.
    pub fn from_change_id_string(raw: &str) -> Self {
        if let Ok(uid) = Self::parse_base32(raw) {
            return uid;
        }
        let mut hasher = Sha256::new();
        hasher.update(b"arks-trailer-change-id-v2\0");
        hasher.update(raw.trim().as_bytes());
        let hash = hasher.finalize();
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&hash[0..16]);
        Self(bytes)
    }

    /// Encode as a canonical 26-character lowercase Crockford Base32 string.
    pub fn to_base32(&self) -> String {
        // 128 bits = 25 * 5 + 3 bits; pad with 2 trailing zero bits -> 26 chars.
        let mut out = String::with_capacity(26);
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for &byte in &self.0 {
            acc = (acc << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                let idx = ((acc >> bits) & 0x1f) as usize;
                out.push(CROCKFORD_ALPHABET[idx] as char);
            }
        }
        if bits > 0 {
            let idx = ((acc << (5 - bits)) & 0x1f) as usize;
            out.push(CROCKFORD_ALPHABET[idx] as char);
        }
        out
    }

    /// Short display prefix (`len` characters, clamped to 4..=26).
    pub fn short(&self, len: usize) -> String {
        let full = self.to_base32();
        let take = len.clamp(4, full.len());
        full[..take].to_string()
    }

    /// Parse a canonical 26-character Crockford Base32 `ChangeUid` (accepting
    /// optional `k-` prefix and case-insensitive Crockford equivalents `i/l->1`, `o->0`).
    pub fn parse_base32(input: &str) -> Result<Self, KineticError> {
        let trimmed = input.trim();
        let stripped = trimmed
            .strip_prefix("k-")
            .or_else(|| trimmed.strip_prefix("K-"))
            .unwrap_or(trimmed);
        if stripped.len() != 26 {
            return Err(KineticError::InvalidFormat(format!(
                "ChangeUid must be 26 Crockford Base32 chars, got {} (`{input}`)",
                stripped.len()
            )));
        }
        let mut bytes = [0u8; 16];
        let mut out_idx = 0usize;
        let mut acc: u32 = 0;
        let mut bits: u32 = 0;
        for ch in stripped.bytes() {
            let val = decode_crockford_byte(ch).ok_or_else(|| {
                KineticError::InvalidFormat(format!("invalid Crockford Base32 char in `{input}`"))
            })?;
            acc = (acc << 5) | u32::from(val);
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                if out_idx < 16 {
                    bytes[out_idx] = ((acc >> bits) & 0xff) as u8;
                    out_idx += 1;
                }
            }
        }
        if out_idx != 16 {
            return Err(KineticError::InvalidFormat(format!(
                "incomplete ChangeUid decode for `{input}`"
            )));
        }
        Ok(Self(bytes))
    }

    /// Parse a 32-character hexadecimal 16-byte `ChangeUid` (optional `k-` prefix).
    pub fn parse_hex(input: &str) -> Result<Self, KineticError> {
        let trimmed = input.trim();
        let stripped = trimmed
            .strip_prefix("k-")
            .or_else(|| trimmed.strip_prefix("K-"))
            .unwrap_or(trimmed);
        if stripped.len() != 32 {
            return Err(KineticError::InvalidFormat(format!(
                "hex ChangeUid must be 32 hex chars, got {} (`{input}`)",
                stripped.len()
            )));
        }
        let raw = stripped.as_bytes();
        let mut bytes = [0u8; 16];
        for i in 0..16 {
            let hi = decode_hex_nibble(raw[2 * i]).ok_or_else(|| {
                KineticError::InvalidFormat(format!("invalid hex char in `{input}`"))
            })?;
            let lo = decode_hex_nibble(raw[2 * i + 1]).ok_or_else(|| {
                KineticError::InvalidFormat(format!("invalid hex char in `{input}`"))
            })?;
            bytes[i] = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }

    /// Parse either canonical 26-char Crockford Base32 or 32-char 16-byte hex `ChangeUid`.
    pub fn parse_flexible(input: &str) -> Result<Self, KineticError> {
        let trimmed = input.trim();
        let stripped = trimmed
            .strip_prefix("k-")
            .or_else(|| trimmed.strip_prefix("K-"))
            .unwrap_or(trimmed);
        if stripped.len() == 32 {
            Self::parse_hex(trimmed)
        } else {
            Self::parse_base32(trimmed)
        }
    }

    /// True if this `ChangeUid`'s canonical Base32 form starts with `prefix`
    /// (case-insensitive, ignoring optional `k-` prefix).
    pub fn matches_prefix(&self, prefix: &str) -> bool {
        let norm = normalize_prefix(prefix);
        !norm.is_empty() && self.to_base32().starts_with(&norm)
    }
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn normalize_prefix(input: &str) -> String {
    let stripped = input
        .trim()
        .strip_prefix("k-")
        .or_else(|| input.trim().strip_prefix("K-"))
        .unwrap_or(input.trim());
    stripped
        .bytes()
        .filter_map(|b| {
            decode_crockford_byte(b).map(|v| CROCKFORD_ALPHABET[usize::from(v)] as char)
        })
        .collect()
}

fn decode_crockford_byte(b: u8) -> Option<u8> {
    match b.to_ascii_lowercase() {
        b'0' | b'o' => Some(0),
        b'1' | b'i' | b'l' => Some(1),
        b'2' => Some(2),
        b'3' => Some(3),
        b'4' => Some(4),
        b'5' => Some(5),
        b'6' => Some(6),
        b'7' => Some(7),
        b'8' => Some(8),
        b'9' => Some(9),
        b'a' => Some(10),
        b'b' => Some(11),
        b'c' => Some(12),
        b'd' => Some(13),
        b'e' => Some(14),
        b'f' => Some(15),
        b'g' => Some(16),
        b'h' => Some(17),
        b'j' => Some(18),
        b'k' => Some(19),
        b'm' => Some(20),
        b'n' => Some(21),
        b'p' => Some(22),
        b'q' => Some(23),
        b'r' => Some(24),
        b's' => Some(25),
        b't' => Some(26),
        b'v' => Some(27),
        b'w' => Some(28),
        b'x' => Some(29),
        b'y' => Some(30),
        b'z' => Some(31),
        _ => None,
    }
}

impl fmt::Debug for ChangeUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChangeUid({})", self.to_base32())
    }
}

impl fmt::Display for ChangeUid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_base32())
    }
}

impl Serialize for ChangeUid {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_base32())
    }
}

impl<'de> Deserialize<'de> for ChangeUid {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_base32(&s).map_err(serde::de::Error::custom)
    }
}

/// Cause recorded on a lineage edge when a commit evolves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MutationCause {
    Create,
    Amend,
    Rebase,
    Split,
    Fold,
    Absorb,
    Restack,
    Converge,
    Resolve,
    AgentRefine,
    Land,
    ExternalImport,
}

impl MutationCause {
    /// Canonical kebab-case string representation matching serde serialization.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Amend => "amend",
            Self::Rebase => "rebase",
            Self::Split => "split",
            Self::Fold => "fold",
            Self::Absorb => "absorb",
            Self::Restack => "restack",
            Self::Converge => "converge",
            Self::Resolve => "resolve",
            Self::AgentRefine => "agent-refine",
            Self::Land => "land",
            Self::ExternalImport => "external-import",
        }
    }

    /// Parse a canonical kebab-case (or common alias) cause string.
    pub fn parse_str(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "create" => Some(Self::Create),
            "amend" | "user-amend" => Some(Self::Amend),
            "rebase" | "user-rebase" => Some(Self::Rebase),
            "split" => Some(Self::Split),
            "fold" => Some(Self::Fold),
            "absorb" => Some(Self::Absorb),
            "restack" => Some(Self::Restack),
            "converge" => Some(Self::Converge),
            "resolve" => Some(Self::Resolve),
            "agent-refine" => Some(Self::AgentRefine),
            "land" => Some(Self::Land),
            "external-import" | "notes-import" => Some(Self::ExternalImport),
            _ => None,
        }
    }
}

/// Immutable evolution lineage edge pointing from a revision to its predecessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationEdge {
    pub old_commit_oid: String,
    pub cause: MutationCause,
    pub timestamp_ms: u64,
    pub actor: String,
}

/// Visibility / mutability lifecycle of a Kinetic revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Draft,
    Public,
    Archived,
}

/// Actor classification for structured provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    #[default]
    Human,
    Agent,
    Ci,
}

/// Optional structured intent & verification provenance bound to a revision.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProvenanceHeader {
    pub actor_kind: ActorKind,
    pub actor_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attestation_oids: Vec<String>,
}

/// Immutable Kinetic metadata envelope associated with a Canonical Git Commit OID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KineticEnvelope {
    pub commit_oid: String,
    pub change_uid: ChangeUid,
    #[serde(default)]
    pub predecessors: Vec<MutationEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceHeader>,
    #[serde(default)]
    pub visibility: Visibility,
}

impl KineticEnvelope {
    /// Create a fresh Draft envelope for a newly written commit.
    pub fn new_draft(commit_oid: &Oid, change_uid: ChangeUid) -> Self {
        Self {
            commit_oid: commit_oid.to_hex(),
            change_uid,
            predecessors: Vec::new(),
            conflict_ref: None,
            provenance: None,
            visibility: Visibility::Draft,
        }
    }

    /// True if this revision carries an unresolved algebraic conflict manifest.
    pub fn has_conflicts(&self) -> bool {
        self.conflict_ref.is_some()
    }
}

/// Extract `Arks-Change-Id: <crockford-base32>` from a standard Git commit message
/// or pull-request body outside ignored Markdown/HTML blocks (CommonMark fenced
/// code blocks, HTML comments, 4-space/tab indented code blocks, blockquotes, and
/// inline code spans).
pub fn extract_change_id_trailer(message: &str) -> Option<ChangeUid> {
    let mut found: Option<ChangeUid> = None;
    visit_unmasked_trailer_lines(message, |after_indent| {
        let trimmed = after_indent.trim_end_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.contains('`') {
            return;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            return;
        };
        if !raw_key.eq_ignore_ascii_case(CHANGE_ID_TRAILER_KEY) {
            return;
        }
        let val = raw_val.trim_matches([' ', '\t']);
        if val.is_empty()
            || val
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            return;
        }
        if let Ok(uid) = ChangeUid::parse_base32(val) {
            found = Some(uid);
        }
    });
    found
}

/// Idempotently insert or update `Arks-Change-Id: <uid>` as a standard Git trailer.
pub fn upsert_change_id_trailer(message: &str, uid: ChangeUid) -> String {
    let trailer_line = format!("{CHANGE_ID_TRAILER_KEY}: {}", uid.to_base32());
    let prefix = format!("{CHANGE_ID_TRAILER_KEY}:");

    let mut lines: Vec<String> = message.lines().map(ToOwned::to_owned).collect();
    let mut replaced = false;
    for line in lines.iter_mut().rev() {
        if line.trim().starts_with(&prefix) {
            *line = trailer_line.clone();
            replaced = true;
            break;
        }
    }
    if replaced {
        let mut out = lines.join("\n");
        if message.ends_with('\n') || !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }

    // Empty or whitespace-only messages must keep an empty commit subject in stock `git log`
    // (#980): prepending a `Arks-Change-Id:` line turns the trailer into line 1 (subject).
    if message.trim().is_empty() {
        return message.to_string();
    }
    let trimmed_end = message.trim_end_matches('\n');

    // Only append directly into the final paragraph when it is a genuine Git trailer block
    // preceded by at least one blank line per git-interpret-trailers(1). A single-line
    // subject containing a colon (e.g. `swarm: integrate ...` or `feat: ...`) MUST get a
    // blank line separator before `Arks-Change-Id:`.
    if has_trailing_trailer_block(trimmed_end) {
        format!("{trimmed_end}\n{trailer_line}\n")
    } else {
        format!("{trimmed_end}\n\n{trailer_line}\n")
    }
}

/// Remove any `Arks-Change-Id:` trailer lines while collapsing redundant trailing blank lines.
pub fn strip_change_id_trailers(message: &str) -> String {
    let prefix = format!("{CHANGE_ID_TRAILER_KEY}:");
    let kept: Vec<&str> = message
        .lines()
        .filter(|line| !line.trim().starts_with(&prefix))
        .collect();
    let trimmed = kept.join("\n");
    let trimmed = trimmed.trim_end_matches('\n');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

fn has_trailing_trailer_block(trimmed_end: &str) -> bool {
    let normalized = trimmed_end.replace("\r\n", "\n");
    let Some((before, last_para)) = normalized.rsplit_once("\n\n") else {
        return false;
    };
    if before.trim().is_empty() || last_para.trim().is_empty() {
        return false;
    }
    let mut saw_trailer = false;
    for line in last_para.lines() {
        if is_trailer_line(line) {
            saw_trailer = true;
        } else if saw_trailer && (line.starts_with(' ') || line.starts_with('\t')) {
            // Indented trailer continuation line.
            continue;
        } else {
            return false;
        }
    }
    saw_trailer
}

fn is_trailer_line(line: &str) -> bool {
    let Some((key, val)) = line.split_once(": ") else {
        return false;
    };
    !key.is_empty()
        && !val.trim().is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn normalize_valid_change_id_value(raw: &str) -> Option<String> {
    let val = raw.trim_matches([' ', '\t']);
    if val.is_empty()
        || val
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    if val.starts_with("chg-") || val.starts_with("arks-chg-") || val.starts_with('I') {
        return is_valid_stable_change_id(val).then(|| val.to_string());
    }
    if let Ok(uid) = ChangeUid::parse_base32(val) {
        return Some(uid.to_base32());
    }
    None
}

fn extract_change_id_strings_inner(message: &str) -> (Option<String>, Option<String>) {
    let mut arks_id: Option<String> = None;
    let mut std_id: Option<String> = None;

    visit_unmasked_trailer_lines(message, |after_indent| {
        let trimmed = after_indent.trim_end_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.contains('`') {
            return;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
            return;
        };
        let target = if raw_key.eq_ignore_ascii_case(CHANGE_ID_TRAILER_KEY) {
            &mut arks_id
        } else if raw_key.eq_ignore_ascii_case(STANDARD_CHANGE_ID_TRAILER_KEY) {
            &mut std_id
        } else {
            return;
        };
        if let Some(norm) = normalize_valid_change_id_value(raw_val) {
            *target = Some(norm);
        }
    });
    (arks_id, std_id)
}

/// Extract a logical change identifier string from a commit message or PR body,
/// preferring `Arks-Change-Id:` over fallback `Change-Id:`, while cleanly ignoring
/// CommonMark fenced code blocks (`` ``` `` and `~~~` with 0-3 leading spaces),
/// single- and multi-line HTML comments (`<!-- ... -->`), 4-space/tab indented
/// code blocks, blockquotes (`>`), and inline code spans.
///
/// Accepted value forms:
/// - `chg-[0-9a-f]{8,16}`
/// - `arks-chg-[A-Za-z0-9_-]{4,64}`
/// - `I[0-9a-f]{8,64}` (standard Gerrit / classic Git `Change-Id`)
/// - 26-character Crockford Base32 `ChangeUid` (with optional `k-` prefix)
pub fn extract_any_change_id_string(message: &str) -> Option<String> {
    let (arks_id, std_id) = extract_change_id_strings_inner(message);
    arks_id.or(std_id)
}

/// Extract all distinct valid change identifier strings from `Arks-Change-Id:`
/// and `Change-Id:` trailers outside ignored Markdown/HTML blocks (preferred first).
pub fn extract_all_change_id_strings(message: &str) -> Vec<String> {
    let (arks_id, std_id) = extract_change_id_strings_inner(message);
    let mut out = Vec::new();
    if let Some(id) = arks_id {
        out.push(id);
    }
    if let Some(id) = std_id
        && !out.contains(&id)
    {
        out.push(id);
    }
    out
}

/// Extract optional `Arks-Stack: <stack-id>` trailer outside ignored Markdown/HTML
/// blocks, enforcing strict canonical stack ID validation (`arks_lease::is_valid_stack_id`).
pub fn extract_stack_trailer(message: &str) -> Option<String> {
    parse_clone_free_trailers(message).arks_stack
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_any_change_id_supports_all_three_formats() {
        let uid = ChangeUid::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ]);
        let b32 = uid.to_base32();

        let msg_b32 = format!("feat: base32\n\n{CHANGE_ID_TRAILER_KEY}: {b32}\n");
        assert_eq!(extract_any_change_id_string(&msg_b32), Some(b32.clone()));
        assert_eq!(extract_change_id_trailer(&msg_b32), Some(uid));

        let msg_prefixed =
            format!("feat: arks-chg\n\n{CHANGE_ID_TRAILER_KEY}: arks-chg-alpha_01\n");
        assert_eq!(
            extract_any_change_id_string(&msg_prefixed),
            Some("arks-chg-alpha_01".to_string())
        );

        for short_chg in ["chg-01234567", "chg-7f3a9c2e1b4d"] {
            let msg_chg = format!("feat: chg\n\n{CHANGE_ID_TRAILER_KEY}: {short_chg}\n");
            assert_eq!(
                extract_any_change_id_string(&msg_chg),
                Some(short_chg.to_string())
            );
        }

        // 26-char Gerrit ID (`I` + 25 lowercase hex) must remain verbatim and not be Base32-decoded.
        let gerrit_26 = "I0123456789abcdef012345678";
        assert_eq!(gerrit_26.len(), 26);
        let msg_gerrit_26 =
            format!("feat: gerrit26\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {gerrit_26}\n");
        assert_eq!(
            extract_any_change_id_string(&msg_gerrit_26),
            Some(gerrit_26.to_string())
        );

        let gerrit = "I0123456789abcdef0123456789abcdef01234567";
        let msg_gerrit = format!("feat: gerrit\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {gerrit}\n");
        assert_eq!(
            extract_any_change_id_string(&msg_gerrit),
            Some(gerrit.to_string())
        );

        let msg_both = format!(
            "feat: both\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {gerrit}\n{CHANGE_ID_TRAILER_KEY}: arks-chg-pref_99\n"
        );
        assert_eq!(
            extract_any_change_id_string(&msg_both),
            Some("arks-chg-pref_99".to_string())
        );
        assert_eq!(
            extract_all_change_id_strings(&msg_both),
            vec!["arks-chg-pref_99".to_string(), gerrit.to_string()]
        );
    }

    #[test]
    fn extract_any_change_id_ignores_markdown_fenced_code_blocks() {
        let pr_body = "\
Summary of change.

```text
Arks-Change-Id: arks-chg-fake_example_1
Change-Id: Ideadbeefdeadbeefdeadbeefdeadbeefdeadbeef
Arks-Stack: fake-stack
```

~~~markdown
Arks-Change-Id: arks-chg-fake_example_2
Change-Id: Icafebabecafebabecafebabecafebabecafebabe
~~~
";
        assert_eq!(extract_any_change_id_string(pr_body), None);
        assert_eq!(extract_stack_trailer(pr_body), None);

        let pr_body_with_real = format!(
            "{pr_body}\n{STANDARD_CHANGE_ID_TRAILER_KEY}: I1122334455667788\n{STACK_TRAILER_KEY}: stack/v2\n"
        );
        assert_eq!(
            extract_any_change_id_string(&pr_body_with_real),
            Some("I1122334455667788".to_string())
        );
        assert_eq!(
            extract_stack_trailer(&pr_body_with_real),
            Some("stack/v2".to_string())
        );
    }

    #[test]
    fn extract_any_change_id_rejects_malformed_tokens() {
        let bad_cases = [
            "Arks-Change-Id: arks-chg-ab",
            "Arks-Change-Id: chg-1234567",
            "Arks-Change-Id: chg-0123456g",
            "Arks-Change-Id: chg-0123456789abcdef0",
            "Change-Id: I1234567",
            "Change-Id: I12345678XYZ",
            "Change-Id: I12345678 extra",
            "Arks-Change-Id: not-valid-at-all",
        ];
        for msg in bad_cases {
            assert_eq!(
                extract_any_change_id_string(msg),
                None,
                "must reject `{msg}`"
            );
        }
    }

    #[test]
    fn from_change_id_string_is_deterministic_and_preserves_base32() {
        let uid = ChangeUid::generate();
        assert_eq!(ChangeUid::from_change_id_string(&uid.to_base32()), uid);
        let a = ChangeUid::from_change_id_string("I0123456789abcdef");
        let b = ChangeUid::from_change_id_string("I0123456789abcdef");
        let c = ChangeUid::from_change_id_string("Ifedcba9876543210");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn extract_trailers_suppress_html_comments_fences_indents_and_blockquotes() {
        let real_uid = ChangeUid::from_bytes([
            0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
            0x99, 0x00,
        ]);
        let fake_uid = ChangeUid::from_bytes([
            0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0,
            0xf0, 0x01,
        ]);
        let real_b32 = real_uid.to_base32();
        let fake_b32 = fake_uid.to_base32();

        let masked_cases = [
            // Single-line and multi-line HTML comments.
            format!(
                "<!-- {CHANGE_ID_TRAILER_KEY}: {fake_b32} -->\n<!-- {STACK_TRAILER_KEY}: fake-html -->\n"
            ),
            format!(
                "<!--\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n{STANDARD_CHANGE_ID_TRAILER_KEY}: Ideadbeef\n{STACK_TRAILER_KEY}: fake-multiline\n-->\n"
            ),
            // Unclosed HTML comment running to EOF.
            format!(
                "<!-- template\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n{STACK_TRAILER_KEY}: fake-unclosed\n"
            ),
            // 4-backtick fence containing inner 3-backtick line that must not close early.
            format!(
                "````markdown\n```\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n```\n{STANDARD_CHANGE_ID_TRAILER_KEY}: I11111111\n{STACK_TRAILER_KEY}: fake-nested\n````\n"
            ),
            // 4-tilde fence containing inner 3-tilde line.
            format!(
                "~~~~\n~~~\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n{STACK_TRAILER_KEY}: fake-tilde\n~~~~\n"
            ),
            // 3-space indented fence.
            format!(
                "   ```text\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n{STACK_TRAILER_KEY}: fake-indent-fence\n   ```\n"
            ),
            // Unclosed fence running to EOF.
            format!("```\n{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n{STACK_TRAILER_KEY}: fake-eof\n"),
            // 4-space indented code block.
            format!(
                "Indented:\n\n    {CHANGE_ID_TRAILER_KEY}: {fake_b32}\n    {STANDARD_CHANGE_ID_TRAILER_KEY}: I22222222\n    {STACK_TRAILER_KEY}: fake-4space\n"
            ),
            // Tab-indented and mixed space+tab indented code lines.
            format!(
                "Tabs:\n\t{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n  \t{STANDARD_CHANGE_ID_TRAILER_KEY}: I33333333\n\t{STACK_TRAILER_KEY}: fake-tab\n"
            ),
            // Blockquote lines (including leading spaces and nested quotes).
            format!(
                "> {CHANGE_ID_TRAILER_KEY}: {fake_b32}\n  > > {STANDARD_CHANGE_ID_TRAILER_KEY}: I44444444\n> {STACK_TRAILER_KEY}: fake-quote\n"
            ),
            // Inline code spans.
            format!(
                "`{CHANGE_ID_TRAILER_KEY}: {fake_b32}`\n{CHANGE_ID_TRAILER_KEY}: `{fake_b32}`\n"
            ),
        ];

        for (idx, sample) in masked_cases.iter().enumerate() {
            assert_eq!(
                extract_change_id_trailer(sample),
                None,
                "case #{idx}: extract_change_id_trailer leaked masked trailer"
            );
            assert_eq!(
                extract_any_change_id_string(sample),
                None,
                "case #{idx}: extract_any_change_id_string leaked masked trailer"
            );
            assert!(
                extract_all_change_id_strings(sample).is_empty(),
                "case #{idx}: extract_all_change_id_strings leaked masked trailer"
            );
            assert_eq!(
                extract_stack_trailer(sample),
                None,
                "case #{idx}: extract_stack_trailer leaked masked trailer"
            );
        }

        // Real trailer placed BEFORE masked examples must win cleanly over later masked trailers.
        let mixed = format!(
            concat!(
                "Note: literal `<!--` inside inline code must not hide real trailers.\n\n",
                "{CHANGE_ID_TRAILER_KEY}: {real_b32}\n",
                "{STACK_TRAILER_KEY}: wave-6a/lane-1_v2.0\n\n",
                "```html\n",
                "<!-- unclosed comment inside fence\n",
                "{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n",
                "{STACK_TRAILER_KEY}: fake-in-fence\n",
                "```\n\n",
                "<!--\n",
                "```\n",
                "{CHANGE_ID_TRAILER_KEY}: {fake_b32}\n",
                "-->\n\n",
                "> {CHANGE_ID_TRAILER_KEY}: {fake_b32}\n",
                "    {CHANGE_ID_TRAILER_KEY}: {fake_b32}\n",
                "\t{STACK_TRAILER_KEY}: fake-in-tab\n",
            ),
            CHANGE_ID_TRAILER_KEY = CHANGE_ID_TRAILER_KEY,
            STACK_TRAILER_KEY = STACK_TRAILER_KEY,
            real_b32 = real_b32,
            fake_b32 = fake_b32,
        );
        assert_eq!(extract_change_id_trailer(&mixed), Some(real_uid));
        assert_eq!(extract_any_change_id_string(&mixed), Some(real_b32.clone()));
        assert_eq!(extract_all_change_id_strings(&mixed), vec![real_b32]);
        assert_eq!(
            extract_stack_trailer(&mixed),
            Some("wave-6a/lane-1_v2.0".to_string())
        );
    }

    #[test]
    fn extract_stack_trailer_enforces_strict_stack_id_validation() {
        let too_long = format!("s{}", "x".repeat(64));
        let invalid_stacks = [
            "",
            "a",
            "../escape",
            "nested/../escape",
            "bad..traversal",
            "/leading/slash",
            "trailing/slash/",
            "double//slash",
            "-leading-dash",
            ".leading-dot",
            "_leading-underscore",
            "has space",
            "bad:colon",
            &too_long,
        ];
        for bad in invalid_stacks {
            let msg = format!("feat: stack check\n\n{STACK_TRAILER_KEY}: {bad}\n");
            assert_eq!(
                extract_stack_trailer(&msg),
                None,
                "must reject invalid stack id `{bad}`"
            );
        }

        let max_valid = format!("s{}", "x".repeat(63));
        for good in ["ab", "wave-6a/lane-1_v2.0", max_valid.as_str()] {
            let msg = format!("feat: stack check\n\n{STACK_TRAILER_KEY}: {good}\n");
            assert_eq!(
                extract_stack_trailer(&msg),
                Some(good.to_string()),
                "must accept valid stack id `{good}`"
            );
        }
    }

    #[test]
    fn upsert_change_id_trailer_inserts_blank_line_after_subject_or_body_without_trailers() {
        let uid = ChangeUid([7u8; 16]);
        let b32 = uid.to_base32();

        // Regression (#771): `swarm: integrate ...` single-line subject has `:` + space
        // and MUST still be separated from `Arks-Change-Id:` by a blank line.
        let subj_only = "swarm: integrate 1 agent revision(s) onto main\n";
        assert_eq!(
            upsert_change_id_trailer(subj_only, uid),
            format!("swarm: integrate 1 agent revision(s) onto main\n\nArks-Change-Id: {b32}\n")
        );

        let with_body = "feat: add policy check\n\nFirst body paragraph.\n";
        assert_eq!(
            upsert_change_id_trailer(with_body, uid),
            format!("feat: add policy check\n\nFirst body paragraph.\n\nArks-Change-Id: {b32}\n")
        );

        // Existing trailer block after a blank line receives trailer directly without extra blank line.
        let with_trailer_block = "feat: signed\n\nSigned-off-by: Dev <dev@example.com>\n";
        assert_eq!(
            upsert_change_id_trailer(with_trailer_block, uid),
            format!(
                "feat: signed\n\nSigned-off-by: Dev <dev@example.com>\nArks-Change-Id: {b32}\n"
            )
        );

        assert_eq!(
            strip_change_id_trailers(&upsert_change_id_trailer(with_body, uid)),
            "feat: add policy check\n\nFirst body paragraph.\n"
        );

        assert_eq!(upsert_change_id_trailer("", uid), "");
        assert_eq!(upsert_change_id_trailer("   \n", uid), "   \n");
    }
}
