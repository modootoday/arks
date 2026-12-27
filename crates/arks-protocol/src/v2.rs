//! Git Wire Protocol v2 request encoders and response section parsers.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-v2>
//!
//! Covers:
//! - `ls-refs` (`symrefs`, `peel`, `unborn`, `ref-prefix`)
//! - `fetch` (`want`, `have`, `want-ref`, `shallow`, `deepen`, `deepen-relative`,
//!   `deepen-since`, `deepen-not`, `filter`, `packfile-uris`, `include-tag`,
//!   `ofs-delta`, `no-progress`, `thin-pack`, `done`, `server-option`)
//! - `object-info` (`size`, `oid <hex>`)
//! - Response section parsing across `delim-pkt` (`0001`) and `flush-pkt` (`0000`) /
//!   `response-end-pkt` (`0002`): `acknowledgments`, `shallow-info`, `wanted-refs`,
//!   `packfile-uris`, `packfile` (with side-band-64k demux).

use crate::error::ProtocolError;
use crate::pkt_line::{Packet, decode_packet, decode_text_line, encode_packet, encode_text_line};

/// Protocol v2 `command=ls-refs` request parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V2LsRefsRequest {
    pub symrefs: bool,
    pub peel: bool,
    pub unborn: bool,
    pub ref_prefixes: Vec<String>,
    pub server_options: Vec<String>,
    pub agent: Option<String>,
    pub object_format: Option<String>,
}

/// One parsed ref entry returned by `command=ls-refs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2RefEntry {
    /// Hex OID, or `"unborn"` when `unborn` was requested on an unborn HEAD.
    pub oid: String,
    pub name: String,
    pub symref_target: Option<String>,
    pub peeled: Option<String>,
}

/// Protocol v2 `command=fetch` request parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V2FetchRequest {
    pub wants: Vec<String>,
    pub haves: Vec<String>,
    pub want_refs: Vec<String>,
    pub shallows: Vec<String>,
    pub deepen: Option<u32>,
    pub deepen_relative: bool,
    pub deepen_since: Option<i64>,
    pub deepen_not: Vec<String>,
    pub filter: Option<String>,
    pub packfile_uris: Vec<String>,
    pub include_tag: bool,
    pub ofs_delta: bool,
    pub thin_pack: bool,
    pub no_progress: bool,
    pub done: bool,
    pub server_options: Vec<String>,
    pub agent: Option<String>,
    pub object_format: Option<String>,
}

/// Parsed sections of a Protocol v2 `command=fetch` response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V2FetchResponse {
    pub acknowledgments: Vec<String>,
    pub shallow: Vec<String>,
    pub unshallow: Vec<String>,
    /// `(oid_hex, refname)` entries from the `wanted-refs` section.
    pub wanted_refs: Vec<(String, String)>,
    /// `(hash, uri)` entries from the `packfile-uris` section.
    pub packfile_uris: Vec<(String, String)>,
    /// Demultiplexed side-band-1 packfile bytes from the `packfile` section.
    pub packfile: Vec<u8>,
    /// Side-band-2 progress messages.
    pub progress: Vec<String>,
    pub saw_ready: bool,
    pub saw_packfile: bool,
}

/// One parsed `<oid> <size>` entry returned by `command=object-info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2ObjectInfoEntry {
    pub oid: String,
    pub size: u64,
}

fn push_v2_caps(
    out: &mut Vec<u8>,
    agent: Option<&str>,
    object_format: Option<&str>,
    server_options: &[String],
) -> Result<(), ProtocolError> {
    if let Some(a) = agent
        && !a.is_empty()
    {
        out.extend(encode_text_line(&format!("agent={a}"))?);
    }
    if let Some(fmt) = object_format
        && !fmt.is_empty()
    {
        out.extend(encode_text_line(&format!("object-format={fmt}"))?);
    }
    for opt in server_options {
        if !opt.is_empty() {
            out.extend(encode_text_line(&format!("server-option={opt}"))?);
        }
    }
    Ok(())
}

/// Encode a Protocol v2 `command=ls-refs` request pkt-line stream.
pub fn encode_v2_ls_refs(req: &V2LsRefsRequest) -> Result<Vec<u8>, ProtocolError> {
    let mut out = encode_text_line("command=ls-refs")?;
    push_v2_caps(
        &mut out,
        req.agent.as_deref(),
        req.object_format.as_deref(),
        &req.server_options,
    )?;
    out.extend(encode_packet(&Packet::Delim)?);
    if req.peel {
        out.extend(encode_text_line("peel")?);
    }
    if req.symrefs {
        out.extend(encode_text_line("symrefs")?);
    }
    if req.unborn {
        out.extend(encode_text_line("unborn")?);
    }
    for prefix in &req.ref_prefixes {
        out.extend(encode_text_line(&format!("ref-prefix {prefix}"))?);
    }
    out.extend(encode_packet(&Packet::Flush)?);
    Ok(out)
}

/// Encode a Protocol v2 `command=fetch` request pkt-line stream.
pub fn encode_v2_fetch(req: &V2FetchRequest) -> Result<Vec<u8>, ProtocolError> {
    let mut out = encode_text_line("command=fetch")?;
    push_v2_caps(
        &mut out,
        req.agent.as_deref(),
        req.object_format.as_deref(),
        &req.server_options,
    )?;
    out.extend(encode_packet(&Packet::Delim)?);
    if req.thin_pack {
        out.extend(encode_text_line("thin-pack")?);
    }
    if req.no_progress {
        out.extend(encode_text_line("no-progress")?);
    }
    if req.include_tag {
        out.extend(encode_text_line("include-tag")?);
    }
    if req.ofs_delta {
        out.extend(encode_text_line("ofs-delta")?);
    }
    for oid in &req.shallows {
        out.extend(encode_text_line(&format!("shallow {oid}"))?);
    }
    if let Some(depth) = req.deepen {
        out.extend(encode_text_line(&format!("deepen {depth}"))?);
    }
    if req.deepen_relative {
        out.extend(encode_text_line("deepen-relative")?);
    }
    if let Some(ts) = req.deepen_since {
        out.extend(encode_text_line(&format!("deepen-since {ts}"))?);
    }
    for r in &req.deepen_not {
        out.extend(encode_text_line(&format!("deepen-not {r}"))?);
    }
    if let Some(spec) = req.filter.as_deref() {
        out.extend(encode_text_line(&format!("filter {spec}"))?);
    }
    if !req.packfile_uris.is_empty() {
        out.extend(encode_text_line(&format!(
            "packfile-uris {}",
            req.packfile_uris.join(",")
        ))?);
    }
    for r in &req.want_refs {
        out.extend(encode_text_line(&format!("want-ref {r}"))?);
    }
    for oid in &req.wants {
        out.extend(encode_text_line(&format!("want {oid}"))?);
    }
    for oid in &req.haves {
        out.extend(encode_text_line(&format!("have {oid}"))?);
    }
    if req.done {
        out.extend(encode_text_line("done")?);
    }
    out.extend(encode_packet(&Packet::Flush)?);
    Ok(out)
}

/// Encode a Protocol v2 `command=object-info` request (`size` + `oid <hex>` lines).
pub fn encode_v2_object_info(
    oids: &[impl AsRef<str>],
    agent: Option<&str>,
    object_format: Option<&str>,
) -> Result<Vec<u8>, ProtocolError> {
    let mut out = encode_text_line("command=object-info")?;
    push_v2_caps(&mut out, agent, object_format, &[])?;
    out.extend(encode_packet(&Packet::Delim)?);
    out.extend(encode_text_line("size")?);
    for oid in oids {
        out.extend(encode_text_line(&format!("oid {}", oid.as_ref()))?);
    }
    out.extend(encode_packet(&Packet::Flush)?);
    Ok(out)
}

/// Parse a Protocol v2 `ls-refs` response pkt-line stream.
pub fn parse_v2_ls_refs_response(input: &[u8]) -> Result<Vec<V2RefEntry>, String> {
    let mut offset = 0usize;
    let mut refs = Vec::new();
    while offset < input.len() {
        let (pkt, n) = decode_packet(&input[offset..]).map_err(|e| e.to_string())?;
        offset += n;
        match pkt {
            Packet::Flush | Packet::ResponseEnd => break,
            Packet::Delim => continue,
            Packet::Data(payload) => {
                let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                if line.starts_with("ERR ") {
                    return Err(line);
                }
                let mut parts = line.split(' ');
                let Some(oid) = parts.next().filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Some(name) = parts.next().filter(|s| !s.is_empty()) else {
                    return Err(format!("malformed ls-refs line `{line}`"));
                };
                let mut symref_target = None;
                let mut peeled = None;
                for attr in parts {
                    if let Some(target) = attr.strip_prefix("symref-target:") {
                        symref_target = Some(target.to_string());
                    } else if let Some(p) = attr.strip_prefix("peeled:") {
                        peeled = Some(p.to_string());
                    }
                }
                refs.push(V2RefEntry {
                    oid: oid.to_string(),
                    name: name.to_string(),
                    symref_target,
                    peeled,
                });
            }
        }
    }
    Ok(refs)
}

/// Parse a Protocol v2 `object-info` response pkt-line stream (`size` + `<oid> <raw_size>`).
pub fn parse_v2_object_info_response(input: &[u8]) -> Result<Vec<V2ObjectInfoEntry>, String> {
    let mut offset = 0usize;
    let mut entries = Vec::new();
    let mut saw_size_header = false;
    while offset < input.len() {
        let (pkt, n) = decode_packet(&input[offset..]).map_err(|e| e.to_string())?;
        offset += n;
        match pkt {
            Packet::Flush | Packet::ResponseEnd => break,
            Packet::Delim => continue,
            Packet::Data(payload) => {
                let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                if line.starts_with("ERR ") {
                    return Err(line);
                }
                if !saw_size_header && line.trim() == "size" {
                    saw_size_header = true;
                    continue;
                }
                let Some((oid, sz_str)) = line.split_once(' ') else {
                    return Err(format!("malformed object-info line `{line}`"));
                };
                let size = sz_str
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| format!("invalid object-info size in `{line}`"))?;
                entries.push(V2ObjectInfoEntry {
                    oid: oid.trim().to_string(),
                    size,
                });
            }
        }
    }
    Ok(entries)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchSection {
    None,
    Acknowledgments,
    ShallowInfo,
    WantedRefs,
    PackfileUris,
    Packfile,
    Unknown,
}

/// Parse all sections of a Protocol v2 `fetch` response separated by `delim-pkt` (`0001`)
/// and terminated by `flush-pkt` (`0000`) or `response-end-pkt` (`0002`).
pub fn parse_v2_fetch_sections(input: &[u8]) -> Result<V2FetchResponse, String> {
    let mut offset = 0usize;
    let mut section = FetchSection::None;
    let mut out = V2FetchResponse::default();
    let mut ended = false;

    while offset < input.len() {
        let (pkt, n) = decode_packet(&input[offset..]).map_err(|e| e.to_string())?;
        offset += n;
        match pkt {
            Packet::Flush | Packet::ResponseEnd => {
                ended = true;
                break;
            }
            Packet::Delim => {
                section = FetchSection::None;
            }
            Packet::Data(payload) => {
                if payload.is_empty() {
                    continue;
                }
                if section == FetchSection::None {
                    let header = decode_text_line(&payload).map_err(|e| e.to_string())?;
                    if header.starts_with("ERR ") {
                        return Err(header);
                    }
                    section = match header.trim() {
                        "acknowledgments" => FetchSection::Acknowledgments,
                        "shallow-info" => FetchSection::ShallowInfo,
                        "wanted-refs" => FetchSection::WantedRefs,
                        "packfile-uris" => FetchSection::PackfileUris,
                        "packfile" => {
                            out.saw_packfile = true;
                            FetchSection::Packfile
                        }
                        _ => FetchSection::Unknown,
                    };
                    continue;
                }

                match section {
                    FetchSection::Packfile => match payload[0] {
                        1 => out.packfile.extend_from_slice(&payload[1..]),
                        2 => out
                            .progress
                            .push(String::from_utf8_lossy(&payload[1..]).into_owned()),
                        3 => {
                            let msg = String::from_utf8_lossy(&payload[1..]);
                            return Err(format!("remote: {msg}"));
                        }
                        _ => {
                            let text = decode_text_line(&payload).unwrap_or_default();
                            if text.starts_with("ERR ") {
                                return Err(text);
                            }
                        }
                    },
                    FetchSection::Acknowledgments => {
                        let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                        if line.starts_with("ERR ") {
                            return Err(line);
                        }
                        if line.trim() == "ready" {
                            out.saw_ready = true;
                        }
                        out.acknowledgments.push(line);
                    }
                    FetchSection::ShallowInfo => {
                        let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                        if let Some(hex) = line.strip_prefix("shallow ") {
                            out.shallow.push(hex.trim().to_string());
                        } else if let Some(hex) = line.strip_prefix("unshallow ") {
                            out.unshallow.push(hex.trim().to_string());
                        } else if line.starts_with("ERR ") {
                            return Err(line);
                        }
                    }
                    FetchSection::WantedRefs => {
                        let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                        if line.starts_with("ERR ") {
                            return Err(line);
                        }
                        let Some((oid, refname)) = line.split_once(' ') else {
                            return Err(format!("malformed wanted-refs line `{line}`"));
                        };
                        out.wanted_refs
                            .push((oid.trim().to_string(), refname.trim().to_string()));
                    }
                    FetchSection::PackfileUris => {
                        let line = decode_text_line(&payload).map_err(|e| e.to_string())?;
                        if line.starts_with("ERR ") {
                            return Err(line);
                        }
                        let Some((hash, uri)) = line.split_once(' ') else {
                            return Err(format!("malformed packfile-uris line `{line}`"));
                        };
                        out.packfile_uris
                            .push((hash.trim().to_string(), uri.trim().to_string()));
                    }
                    FetchSection::Unknown | FetchSection::None => {}
                }
            }
        }
    }
    if !ended {
        // The connection ended before the answer did.
        return Err("expected flush after ref listing".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_refs_encode_and_parse_roundtrip() {
        let req = V2LsRefsRequest {
            symrefs: true,
            peel: true,
            unborn: false,
            ref_prefixes: vec!["refs/heads/".into(), "refs/tags/".into()],
            server_options: vec!["trace=1".into()],
            agent: Some("arks/2.0.0".into()),
            object_format: Some("sha1".into()),
        };
        let wire = encode_v2_ls_refs(&req).unwrap();
        let text = String::from_utf8_lossy(&wire);
        assert!(text.contains("command=ls-refs"));
        assert!(text.contains("agent=arks/2.0.0"));
        assert!(text.contains("server-option=trace=1"));
        assert!(text.contains("0001"));
        assert!(text.contains("ref-prefix refs/heads/"));
        assert!(text.ends_with("0000"));

        let mut resp = encode_text_line(
            "0123456789abcdef0123456789abcdef01234567 HEAD symref-target:refs/heads/main",
        )
        .unwrap();
        resp.extend(
            encode_text_line(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa refs/tags/v1 peeled:0123456789abcdef0123456789abcdef01234567",
            )
            .unwrap(),
        );
        resp.extend(encode_packet(&Packet::Flush).unwrap());
        let refs = parse_v2_ls_refs_response(&resp).unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].name, "HEAD");
        assert_eq!(refs[0].symref_target.as_deref(), Some("refs/heads/main"));
        assert_eq!(refs[1].name, "refs/tags/v1");
        assert_eq!(
            refs[1].peeled.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
    }

    #[test]
    fn fetch_sections_parse_all_five_v2_sections() {
        let req = V2FetchRequest {
            wants: vec!["1111111111111111111111111111111111111111".into()],
            want_refs: vec!["refs/heads/main".into()],
            deepen: Some(2),
            filter: Some("blob:none".into()),
            packfile_uris: vec!["https".into()],
            ofs_delta: true,
            done: true,
            server_options: vec!["k=v".into()],
            ..V2FetchRequest::default()
        };
        let wire = encode_v2_fetch(&req).unwrap();
        let wire_s = String::from_utf8_lossy(&wire);
        assert!(wire_s.contains("command=fetch"));
        assert!(wire_s.contains("server-option=k=v"));
        assert!(wire_s.contains("want-ref refs/heads/main"));
        assert!(wire_s.contains("deepen 2"));
        assert!(wire_s.contains("filter blob:none"));
        assert!(wire_s.contains("packfile-uris https"));

        let mut resp = Vec::new();
        resp.extend(encode_text_line("acknowledgments").unwrap());
        resp.extend(encode_text_line("ready").unwrap());
        resp.extend(encode_packet(&Packet::Delim).unwrap());
        resp.extend(encode_text_line("shallow-info").unwrap());
        resp.extend(encode_text_line("shallow 2222222222222222222222222222222222222222").unwrap());
        resp.extend(
            encode_text_line("unshallow 3333333333333333333333333333333333333333").unwrap(),
        );
        resp.extend(encode_packet(&Packet::Delim).unwrap());
        resp.extend(encode_text_line("wanted-refs").unwrap());
        resp.extend(
            encode_text_line("1111111111111111111111111111111111111111 refs/heads/main").unwrap(),
        );
        resp.extend(encode_packet(&Packet::Delim).unwrap());
        resp.extend(encode_text_line("packfile-uris").unwrap());
        resp.extend(
            encode_text_line(
                "4444444444444444444444444444444444444444 https://cdn.example.invalid/p.pack",
            )
            .unwrap(),
        );
        resp.extend(encode_packet(&Packet::Delim).unwrap());
        resp.extend(encode_text_line("packfile").unwrap());
        let mut band2 = vec![2u8];
        band2.extend_from_slice(b"counting objects\n");
        resp.extend(encode_packet(&Packet::Data(band2)).unwrap());
        let mut band1 = vec![1u8];
        band1.extend_from_slice(b"PACK\x00\x00\x00\x02\x00\x00\x00\x00");
        resp.extend(encode_packet(&Packet::Data(band1)).unwrap());
        resp.extend(encode_packet(&Packet::Flush).unwrap());

        let parsed = parse_v2_fetch_sections(&resp).unwrap();
        assert!(parsed.saw_ready);
        assert!(parsed.saw_packfile);
        assert_eq!(
            parsed.shallow,
            vec!["2222222222222222222222222222222222222222"]
        );
        assert_eq!(
            parsed.unshallow,
            vec!["3333333333333333333333333333333333333333"]
        );
        assert_eq!(
            parsed.wanted_refs,
            vec![(
                "1111111111111111111111111111111111111111".into(),
                "refs/heads/main".into()
            )]
        );
        assert_eq!(
            parsed.packfile_uris,
            vec![(
                "4444444444444444444444444444444444444444".into(),
                "https://cdn.example.invalid/p.pack".into()
            )]
        );
        assert!(parsed.packfile.starts_with(b"PACK"));
        assert_eq!(parsed.progress, vec!["counting objects\n"]);

        let cut = parse_v2_fetch_sections(&resp[..resp.len() - 4]).unwrap_err();
        assert_eq!(cut, "expected flush after ref listing");
    }

    #[test]
    fn object_info_encode_and_parse_roundtrip() {
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let wire = encode_v2_object_info(&[oid], Some("arks/2.0.0"), None).unwrap();
        let text = String::from_utf8_lossy(&wire);
        assert!(text.contains("command=object-info"));
        assert!(text.contains("size"));
        assert!(text.contains(&format!("oid {oid}")));

        let mut resp = encode_text_line("size").unwrap();
        resp.extend(encode_text_line(&format!("{oid} 42")).unwrap());
        resp.extend(encode_packet(&Packet::Flush).unwrap());
        let entries = parse_v2_object_info_response(&resp).unwrap();
        assert_eq!(
            entries,
            vec![V2ObjectInfoEntry {
                oid: oid.into(),
                size: 42
            }]
        );
    }
}
