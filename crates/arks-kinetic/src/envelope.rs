//! Stable `ChangeUid`, `KineticEnvelope`, mutation lineage, provenance headers,
//! and portable `Arks-Change-Id` Git commit trailer codec.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §3.2, OD-2.

use crate::atomic::now_ms;
use crate::error::KineticError;
use arks_oid::Oid;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// Crockford Base32 lowercase alphabet (omits `i`, `l`, `o`, `u` for readability).
const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Standard portable Git commit trailer key (OD-2).
pub const CHANGE_ID_TRAILER_KEY: &str = "Arks-Change-Id";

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

/// Extract `Arks-Change-Id: <crockford-base32>` from a standard Git commit message.
pub fn extract_change_id_trailer(message: &str) -> Option<ChangeUid> {
    let prefix = format!("{CHANGE_ID_TRAILER_KEY}:");
    for line in message.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            if let Ok(uid) = ChangeUid::parse_base32(rest.trim()) {
                return Some(uid);
            }
        }
    }
    None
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

    let trimmed_end = message.trim_end_matches('\n');
    if trimmed_end.is_empty() {
        return format!("{trailer_line}\n");
    }

    // If the final paragraph already looks like Git trailers (`Key: Value`),
    // append directly; otherwise separate with a blank line per git-interpret-trailers.
    let last_line = trimmed_end.lines().last().unwrap_or("");
    let ends_with_trailer = is_trailer_line(last_line);
    if ends_with_trailer {
        format!("{trimmed_end}\n{trailer_line}\n")
    } else {
        format!("{trimmed_end}\n\n{trailer_line}\n")
    }
}

fn is_trailer_line(line: &str) -> bool {
    let Some((key, val)) = line.split_once(": ") else {
        return false;
    };
    !key.is_empty()
        && !val.trim().is_empty()
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
