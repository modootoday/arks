//! Ref advertisement helpers (HTTP smart vs pack-protocol duplex).
//!
//! HTTP: `# service=$name` + flush + refs (gitprotocol-http).
//! SSH / git:// / file duplex: refs only (gitprotocol-pack) — no HTTP service pkt-line.
//! Cite: gitprotocol-http / gitprotocol-pack.

use crate::error::ServerError;
use arks_oid::Oid;
use arks_protocol::{Packet, encode_packet, encode_text_line, v1_advertisement_payload};

/// Returns `true` when `name` lies inside the internal `refs/arks/*` namespace
/// (Kinetic GC keep-refs, Commit Fabric drafts, internal server state) that
/// must stay hidden from classic Git wire advertisements and dumb ref reads (`INT-S02`).
pub(crate) fn is_internal_arks_ref(name: &str) -> bool {
    name.eq_ignore_ascii_case("refs/arks")
        || name
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("refs/arks/"))
}

/// Encode a smart-HTTP service advertisement (`# service=` prefix).
pub fn encode_http_advertisement(
    service: &str,
    caps: &[String],
    refs: &[(String, Oid)],
) -> Result<Vec<u8>, ServerError> {
    let mut out = encode_text_line(&format!("# service={service}"))
        .map_err(|e| ServerError::Protocol(e.to_string()))?;
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    out.extend(encode_ref_list(caps, refs)?);
    Ok(out)
}

/// Encode a pack-protocol (SSH / `git://` / stdio) ref advertisement — no HTTP service line.
pub fn encode_pack_advertisement(
    caps: &[String],
    refs: &[(String, Oid)],
) -> Result<Vec<u8>, ServerError> {
    encode_ref_list(caps, refs)
}

fn encode_ref_list(caps: &[String], refs: &[(String, Oid)]) -> Result<Vec<u8>, ServerError> {
    let visible: Vec<&(String, Oid)> = refs
        .iter()
        .filter(|(name, _)| !is_internal_arks_ref(name))
        .collect();
    let mut out = Vec::new();
    if visible.is_empty() {
        let zero = if caps.iter().any(|c| c == "object-format=sha256") {
            "0000000000000000000000000000000000000000000000000000000000000000"
        } else {
            "0000000000000000000000000000000000000000"
        };
        let head = format!("{zero} capabilities^{{}}");
        let payload = v1_advertisement_payload(&head, caps);
        out.extend(
            encode_packet(&Packet::Data(payload))
                .map_err(|e| ServerError::Protocol(e.to_string()))?,
        );
    } else {
        for (i, (name, oid)) in visible.iter().enumerate() {
            if i == 0 {
                let head = format!("{} {name}", oid.to_hex());
                let payload = v1_advertisement_payload(&head, caps);
                out.extend(
                    encode_packet(&Packet::Data(payload))
                        .map_err(|e| ServerError::Protocol(e.to_string()))?,
                );
            } else {
                out.extend(
                    encode_text_line(&format!("{} {name}", oid.to_hex()))
                        .map_err(|e| ServerError::Protocol(e.to_string()))?,
                );
            }
        }
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_arks_ref_classification() {
        assert!(is_internal_arks_ref("refs/arks"));
        assert!(is_internal_arks_ref("REFS/ARKS"));
        assert!(is_internal_arks_ref("Refs/Arks"));
        assert!(is_internal_arks_ref("refs/arks/keep/abc"));
        assert!(is_internal_arks_ref("refs/ARKS/keep/abc"));
        assert!(is_internal_arks_ref("REFS/ARKS/fabric/alice/change1"));
        assert!(is_internal_arks_ref("refs/arks/fabric/alice/change1"));
        assert!(!is_internal_arks_ref("refs/notes/arks/meta"));
        assert!(!is_internal_arks_ref("refs/notes/arks/ops"));
        assert!(!is_internal_arks_ref("refs/heads/main"));
        assert!(!is_internal_arks_ref("refs/heads/arks"));
        assert!(!is_internal_arks_ref("refs/arks-other/foo"));
        assert!(!is_internal_arks_ref("refs/tags/v1.0.0"));
        assert!(!is_internal_arks_ref("refs/a\u{00e5}/foo"));
    }

    #[test]
    fn encode_ref_list_hides_internal_arks_refs() {
        let oid = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        let refs = vec![
            ("refs/arks/keep/pin1".to_string(), oid),
            ("refs/ARKS/keep/pin2".to_string(), oid),
            ("REFS/ARKS/fabric/alice/c1".to_string(), oid),
            ("refs/notes/arks/meta".to_string(), oid),
            ("refs/heads/main".to_string(), oid),
        ];
        let body = encode_pack_advertisement(&["ofs-delta".into()], &refs).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("refs/heads/main"), "{text}");
        assert!(text.contains("refs/notes/arks/meta"), "{text}");
        assert!(!text.to_ascii_lowercase().contains("refs/arks"), "{text}");
    }
}
