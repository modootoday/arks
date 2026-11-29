//! Negotiated Git Protocol v2 `arks-kinetic-v1` extension framing.
//!
//! Advertised as a standard Protocol v2 capability line:
//! `arks-kinetic-v1=dag-segments,envelopes,fabric,push-onto`
//!
//! Per gitprotocol-v2, stock Git clients safely ignore unrecognized capabilities
//! in the server advertisement, preserving 100% stock-Git interoperability while
//! enabling Kinetic clients to stream lazy `K-DAG` segments, exchange
//! `KineticEnvelope` records, query Commit Fabric drafts, and negotiate
//! server-side atomic `push --onto`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §6.2, §8.3.

use crate::error::ProtocolError;
use crate::pkt_line::{Packet, decode_packet, decode_text_line, encode_packet, encode_text_line};

/// Protocol v2 command name for the Kinetic v1 extension.
pub const KINETIC_V1_COMMAND: &str = "arks-kinetic-v1";

/// Protocol v2 capability advertisement line emitted by Kinetic-capable `arks serve`.
pub const KINETIC_V1_CAPABILITY: &str = "arks-kinetic-v1=dag-segments,envelopes,fabric,push-onto";

/// Negotiated feature flags advertised under `arks-kinetic-v1=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KineticV1Features {
    pub dag_segments: bool,
    pub envelopes: bool,
    pub fabric: bool,
    pub push_onto: bool,
}

impl KineticV1Features {
    pub fn all() -> Self {
        Self {
            dag_segments: true,
            envelopes: true,
            fabric: true,
            push_onto: true,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.dag_segments || self.envelopes || self.fabric || self.push_onto
    }
}

/// Parse `arks-kinetic-v1=...` from a Protocol v2 capability advertisement list.
pub fn parse_kinetic_v1_capability(capabilities: &[String]) -> Option<KineticV1Features> {
    for line in capabilities {
        if line == KINETIC_V1_COMMAND {
            return Some(KineticV1Features::all());
        }
        if let Some(rest) = line.strip_prefix("arks-kinetic-v1=") {
            let mut feats = KineticV1Features::default();
            for token in rest
                .split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match token {
                    "dag-segments" => feats.dag_segments = true,
                    "envelopes" => feats.envelopes = true,
                    "fabric" => feats.fabric = true,
                    "push-onto" => feats.push_onto = true,
                    _ => {}
                }
            }
            return Some(feats);
        }
    }
    None
}

/// Typed request payloads carried inside Protocol v2 `command=arks-kinetic-v1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KineticV1Request {
    /// Request compact linear `K-DAG` segment headers for lazy monorepo sync.
    DagSegments { max_segments: Option<usize> },
    /// Request serialized `KineticEnvelope` records for the given Git commit OIDs.
    Envelopes { commit_oids: Vec<String> },
    /// Query Commit Fabric mirrored drafts by `ChangeUid` (or prefix) and optional actor.
    FabricLookup {
        change_uid: String,
        actor: Option<String>,
    },
    /// Query server-side atomic `push --onto` tip & endpoint metadata for a target ref.
    PushOntoInfo { target_ref: String },
}

/// Encode a `KineticV1Request` into standard Protocol v2 pkt-line command framing.
pub fn encode_kinetic_v1_request(req: &KineticV1Request) -> Result<Vec<u8>, ProtocolError> {
    let mut out = Vec::new();
    out.extend(encode_text_line(&format!("command={KINETIC_V1_COMMAND}"))?);
    out.extend(encode_text_line("agent=arks/2.0.0")?);
    out.extend(encode_packet(&Packet::Delim)?);

    match req {
        KineticV1Request::DagSegments { max_segments } => {
            out.extend(encode_text_line("op=dag-segments")?);
            if let Some(max) = max_segments {
                out.extend(encode_text_line(&format!("max-segments={max}"))?);
            }
        }
        KineticV1Request::Envelopes { commit_oids } => {
            out.extend(encode_text_line("op=envelopes")?);
            for oid in commit_oids {
                out.extend(encode_text_line(&format!("commit={oid}"))?);
            }
        }
        KineticV1Request::FabricLookup { change_uid, actor } => {
            out.extend(encode_text_line("op=fabric-lookup")?);
            out.extend(encode_text_line(&format!("change-uid={change_uid}"))?);
            if let Some(a) = actor {
                out.extend(encode_text_line(&format!("actor={a}"))?);
            }
        }
        KineticV1Request::PushOntoInfo { target_ref } => {
            out.extend(encode_text_line("op=push-onto-info")?);
            out.extend(encode_text_line(&format!("target-ref={target_ref}"))?);
        }
    }

    out.extend(encode_packet(&Packet::Flush)?);
    Ok(out)
}

/// Decode the argument lines of a Protocol v2 `command=arks-kinetic-v1` request.
pub fn decode_kinetic_v1_args(args: &[String]) -> Result<KineticV1Request, ProtocolError> {
    let mut op: Option<&str> = None;
    let mut max_segments: Option<usize> = None;
    let mut commit_oids: Vec<String> = Vec::new();
    let mut change_uid: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut target_ref: Option<String> = None;

    for arg in args {
        if let Some(v) = arg.strip_prefix("op=") {
            op = Some(v.trim());
        } else if let Some(v) = arg.strip_prefix("max-segments=") {
            let parsed = v.trim().parse::<usize>().map_err(|_| {
                ProtocolError::MalformedKineticArg(format!("invalid max-segments `{v}`"))
            })?;
            max_segments = Some(parsed);
        } else if let Some(v) = arg.strip_prefix("commit=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                commit_oids.push(trimmed.to_string());
            }
        } else if let Some(v) = arg.strip_prefix("change-uid=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                change_uid = Some(trimmed.to_string());
            }
        } else if let Some(v) = arg.strip_prefix("actor=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                actor = Some(trimmed.to_string());
            }
        } else if let Some(v) = arg.strip_prefix("target-ref=") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                target_ref = Some(trimmed.to_string());
            }
        }
    }

    match op {
        Some("dag-segments") => Ok(KineticV1Request::DagSegments { max_segments }),
        Some("envelopes") => Ok(KineticV1Request::Envelopes { commit_oids }),
        Some("fabric-lookup") => {
            let uid = change_uid.ok_or_else(|| {
                ProtocolError::MalformedKineticArg(
                    "fabric-lookup missing change-uid= argument".into(),
                )
            })?;
            Ok(KineticV1Request::FabricLookup {
                change_uid: uid,
                actor,
            })
        }
        Some("push-onto-info") => {
            let tref = target_ref.ok_or_else(|| {
                ProtocolError::MalformedKineticArg(
                    "push-onto-info missing target-ref= argument".into(),
                )
            })?;
            Ok(KineticV1Request::PushOntoInfo { target_ref: tref })
        }
        Some(other) => Err(ProtocolError::MalformedKineticArg(format!(
            "unknown arks-kinetic-v1 op `{other}`"
        ))),
        None => Err(ProtocolError::MalformedKineticArg(
            "arks-kinetic-v1 request missing op=".into(),
        )),
    }
}

/// Encode response payload lines followed by a Protocol v2 flush packet.
pub fn encode_kinetic_v1_response(lines: &[String]) -> Result<Vec<u8>, ProtocolError> {
    let mut out = Vec::new();
    for line in lines {
        out.extend(encode_text_line(line)?);
    }
    out.extend(encode_packet(&Packet::Flush)?);
    Ok(out)
}

/// Decode response payload lines from a Protocol v2 `arks-kinetic-v1` response body.
pub fn decode_kinetic_v1_response(bytes: &[u8]) -> Result<Vec<String>, ProtocolError> {
    let mut offset = 0usize;
    let mut lines = Vec::new();
    while offset < bytes.len() {
        let (pkt, n) = decode_packet(&bytes[offset..])?;
        offset += n;
        match pkt {
            Packet::Flush | Packet::ResponseEnd => break,
            Packet::Delim => continue,
            Packet::Data(payload) => {
                lines.push(decode_text_line(&payload)?);
            }
        }
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_negotiation_parses_all_and_partial_flags() {
        let caps = vec![
            "ls-refs".to_string(),
            KINETIC_V1_CAPABILITY.to_string(),
            "agent=arks/2.0.0".to_string(),
        ];
        let feats = parse_kinetic_v1_capability(&caps).expect("should detect capability");
        assert!(feats.dag_segments && feats.envelopes && feats.fabric && feats.push_onto);

        let partial = vec!["arks-kinetic-v1=fabric,push-onto".to_string()];
        let p = parse_kinetic_v1_capability(&partial).expect("partial");
        assert!(!p.dag_segments && !p.envelopes && p.fabric && p.push_onto);

        let absent = vec!["ls-refs".to_string(), "fetch=ofs-delta".to_string()];
        assert!(parse_kinetic_v1_capability(&absent).is_none());
    }

    #[test]
    fn request_and_response_roundtrip_all_variants() {
        let cases = vec![
            KineticV1Request::DagSegments {
                max_segments: Some(128),
            },
            KineticV1Request::Envelopes {
                commit_oids: vec!["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()],
            },
            KineticV1Request::FabricLookup {
                change_uid: "01ABC".into(),
                actor: Some("agent-1".into()),
            },
            KineticV1Request::PushOntoInfo {
                target_ref: "refs/heads/main".into(),
            },
        ];

        for req in cases {
            let wire = encode_kinetic_v1_request(&req).expect("encode");
            let mut offset = 0usize;
            let mut saw_cmd = false;
            let mut in_args = false;
            let mut args = Vec::new();
            while offset < wire.len() {
                let (pkt, n) = decode_packet(&wire[offset..]).expect("decode");
                offset += n;
                match pkt {
                    Packet::Flush => break,
                    Packet::Delim => in_args = true,
                    Packet::ResponseEnd => break,
                    Packet::Data(d) => {
                        let line = decode_text_line(&d).expect("text");
                        if line == format!("command={KINETIC_V1_COMMAND}") {
                            saw_cmd = true;
                        } else if in_args {
                            args.push(line);
                        }
                    }
                }
            }
            assert!(saw_cmd);
            let decoded = decode_kinetic_v1_args(&args).expect("decode args");
            assert_eq!(decoded, req);
        }

        let resp_lines = vec!["segment 0 base tip 5".to_string(), "status ok".to_string()];
        let encoded_resp = encode_kinetic_v1_response(&resp_lines).expect("encode resp");
        let decoded_resp = decode_kinetic_v1_response(&encoded_resp).expect("decode resp");
        assert_eq!(decoded_resp, resp_lines);
    }
}
