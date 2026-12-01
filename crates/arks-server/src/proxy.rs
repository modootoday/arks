//! Trusted reverse-proxy CIDR matching and RFC 7239 `Forwarded` / `X-Forwarded-*`
//! client resolution (governed by `serve-operations.sot.md` SO-PRX-1).
//!
//! Forwarding headers are honored **only** when the TCP peer address belongs to a
//! configured trusted proxy CIDR. Untrusted peers cannot spoof client IP, scheme, or host.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// A single IPv4 or IPv6 CIDR network range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpCidr {
    V4 { net: u32, mask: u32 },
    V6 { net: u128, mask: u128 },
}

impl IpCidr {
    /// Parse `"10.0.0.0/8"`, `"127.0.0.1"`, `"::1/128"`, or `"fc00::/7"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let (addr_str, prefix_opt) = match s.split_once('/') {
            Some((a, p)) => (a.trim(), Some(p.trim())),
            None => (s, None),
        };
        let ip: IpAddr = addr_str.parse().ok()?;
        match ip {
            IpAddr::V4(v4) => {
                let prefix: u32 = match prefix_opt {
                    Some(p) => p.parse().ok()?,
                    None => 32,
                };
                if prefix > 32 {
                    return None;
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u32 << (32 - prefix)
                };
                Some(Self::V4 {
                    net: u32::from(v4) & mask,
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                let prefix: u32 = match prefix_opt {
                    Some(p) => p.parse().ok()?,
                    None => 128,
                };
                if prefix > 128 {
                    return None;
                }
                let mask = if prefix == 0 {
                    0
                } else {
                    !0u128 << (128 - prefix)
                };
                Some(Self::V6 {
                    net: u128::from(v6) & mask,
                    mask,
                })
            }
        }
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        match (*self, ip) {
            (Self::V4 { net, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == net,
            (Self::V6 { net, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == net,
            (Self::V4 { net, mask }, IpAddr::V6(v6)) => v6
                .to_ipv4_mapped()
                .is_some_and(|v4| (u32::from(v4) & mask) == net),
            _ => false,
        }
    }
}

/// Configured set of trusted reverse proxies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedProxyConfig {
    cidrs: Vec<IpCidr>,
}

impl Default for TrustedProxyConfig {
    /// By default, only local loopback (`127.0.0.1/32`, `::1/128`) is trusted as a reverse proxy.
    /// Remote peers cannot spoof `Forwarded` or `X-Forwarded-*` headers unless explicitly listed.
    fn default() -> Self {
        Self::loopback_only()
    }
}

impl TrustedProxyConfig {
    /// Trust no proxies (ignore all forwarding headers even from loopback).
    pub fn none() -> Self {
        Self { cidrs: Vec::new() }
    }

    /// Trust only local loopback proxies (`127.0.0.1/32` and `::1/128`).
    pub fn loopback_only() -> Self {
        Self {
            cidrs: vec![
                IpCidr::V4 {
                    net: u32::from(Ipv4Addr::LOCALHOST),
                    mask: !0u32,
                },
                IpCidr::V6 {
                    net: u128::from(Ipv6Addr::LOCALHOST),
                    mask: !0u128,
                },
            ],
        }
    }

    /// Parse comma-separated CIDRs (e.g. `"127.0.0.1/32,10.0.0.0/8,::1/128"`).
    pub fn parse_list(csv: &str) -> Self {
        let cidrs = csv.split(',').filter_map(IpCidr::parse).collect();
        Self { cidrs }
    }

    /// Load from `ARKS_TRUSTED_PROXIES` environment variable if set; otherwise loopback-only.
    /// Setting `ARKS_TRUSTED_PROXIES=""` or `"none"` trusts zero proxies.
    pub fn from_env() -> Self {
        match std::env::var("ARKS_TRUSTED_PROXIES") {
            Ok(val) => {
                let t = val.trim();
                if t.is_empty() || t.eq_ignore_ascii_case("none") {
                    Self::none()
                } else {
                    Self::parse_list(t)
                }
            }
            Err(_) => Self::loopback_only(),
        }
    }

    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        self.cidrs.iter().any(|c| c.contains(ip))
    }
}

/// Client identity resolved from TCP peer and (when trusted) proxy headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedClient {
    pub ip: IpAddr,
    pub proto: Option<String>,
    pub host: Option<String>,
}

/// Resolve effective client IP, scheme, and host from TCP `peer_ip` and request `headers`
/// (ASCII-lowercase keys).
///
/// Honors RFC 7239 `Forwarded` first, falling back to `X-Forwarded-For` / `X-Forwarded-Proto`
/// / `X-Forwarded-Host`, **only** when `cfg.is_trusted(peer_ip)` is `true`.
pub fn resolve_client(
    peer_ip: IpAddr,
    headers: &[(String, String)],
    cfg: &TrustedProxyConfig,
) -> ResolvedClient {
    if !cfg.is_trusted(peer_ip) {
        return ResolvedClient {
            ip: peer_ip,
            proto: None,
            host: None,
        };
    }

    // 1. Prefer RFC 7239 `Forwarded` header when present.
    if let Some(fwd) = find_header(headers, "forwarded") {
        let parsed = parse_rfc7239_forwarded(fwd, peer_ip, cfg);
        return parsed;
    }

    // 2. Fallback to `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host`.
    let ip = find_header(headers, "x-forwarded-for")
        .and_then(|xff| rightmost_untrusted_ip(xff, cfg))
        .unwrap_or(peer_ip);
    let proto = find_header(headers, "x-forwarded-proto")
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "http" || s == "https");
    let host = find_header(headers, "x-forwarded-host")
        .and_then(|v| v.split(',').next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    ResolvedClient { ip, proto, host }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn rightmost_untrusted_ip(xff: &str, cfg: &TrustedProxyConfig) -> Option<IpAddr> {
    let ips: Vec<IpAddr> = xff
        .split(',')
        .filter_map(|part| parse_forwarded_ip(part.trim()))
        .collect();
    if ips.is_empty() {
        return None;
    }
    // Walk right-to-left skipping trusted proxies; return the first untrusted client IP.
    for &ip in ips.iter().rev() {
        if !cfg.is_trusted(ip) {
            return Some(ip);
        }
    }
    ips.first().copied()
}

/// Parse RFC 7239 `Forwarded: for=192.0.2.60;proto=https;host=example.com` (may contain
/// comma-separated hop entries; uses the first hop's `proto`/`host` and rightmost untrusted `for`).
fn parse_rfc7239_forwarded(raw: &str, peer_ip: IpAddr, cfg: &TrustedProxyConfig) -> ResolvedClient {
    let mut for_ips: Vec<IpAddr> = Vec::new();
    let mut proto: Option<String> = None;
    let mut host: Option<String> = None;

    for hop in raw.split(',') {
        for param in hop.split(';') {
            let Some((k, v)) = param.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"');
            match key.as_str() {
                "for" => {
                    if let Some(ip) = parse_forwarded_ip(val) {
                        for_ips.push(ip);
                    }
                }
                "proto" if proto.is_none() => {
                    let p = val.to_ascii_lowercase();
                    if p == "http" || p == "https" {
                        proto = Some(p);
                    }
                }
                "host" if host.is_none() && !val.is_empty() => {
                    host = Some(val.to_string());
                }
                _ => {}
            }
        }
    }

    let ip = for_ips
        .iter()
        .rev()
        .copied()
        .find(|&ip| !cfg.is_trusted(ip))
        .or_else(|| for_ips.first().copied())
        .unwrap_or(peer_ip);

    ResolvedClient { ip, proto, host }
}

/// Parse an IP address from a `for=` or `X-Forwarded-For` token, stripping optional quotes,
/// IPv6 brackets (`"[2001:db8::1]:4711"`), and IPv4 port (`"192.0.2.1:8080"`).
fn parse_forwarded_ip(raw: &str) -> Option<IpAddr> {
    let s = raw.trim().trim_matches('"');
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") || s.starts_with('_') {
        return None;
    }
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Some(rest) = s.strip_prefix('[') {
        let end = rest.find(']')?;
        return rest[..end].parse::<IpAddr>().ok();
    }
    if let Some((host, _port)) = s.rsplit_once(':') {
        if let Ok(v4) = host.parse::<Ipv4Addr>() {
            return Some(IpAddr::V4(v4));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_peer_ignores_spoofed_forwarding_headers() {
        let cfg = TrustedProxyConfig::parse_list("10.0.0.0/8");
        let peer: IpAddr = "203.0.113.5".parse().unwrap();
        let hdrs = vec![
            (
                "forwarded".into(),
                "for=198.51.100.7;proto=https;host=evil.test".into(),
            ),
            ("x-forwarded-for".into(), "198.51.100.7".into()),
            ("x-forwarded-proto".into(), "https".into()),
        ];
        let res = resolve_client(peer, &hdrs, &cfg);
        assert_eq!(res.ip, peer);
        assert_eq!(res.proto, None);
        assert_eq!(res.host, None);
    }

    #[test]
    fn trusted_peer_prefers_rfc7239_forwarded_over_xff() {
        let cfg = TrustedProxyConfig::parse_list("10.0.0.0/8, 127.0.0.1/32");
        let peer: IpAddr = "10.1.2.3".parse().unwrap();
        let hdrs = vec![
            (
                "forwarded".into(),
                "for=\"[2001:db8:cafe::17]:4711\";proto=https;host=git.example.com".into(),
            ),
            ("x-forwarded-for".into(), "192.0.2.9".into()),
            ("x-forwarded-proto".into(), "http".into()),
        ];
        let res = resolve_client(peer, &hdrs, &cfg);
        assert_eq!(res.ip, "2001:db8:cafe::17".parse::<IpAddr>().unwrap());
        assert_eq!(res.proto.as_deref(), Some("https"));
        assert_eq!(res.host.as_deref(), Some("git.example.com"));
    }

    #[test]
    fn trusted_peer_uses_rightmost_untrusted_xff_hop() {
        let cfg = TrustedProxyConfig::parse_list("10.0.0.0/8");
        let peer: IpAddr = "10.0.0.2".parse().unwrap();
        let hdrs = vec![
            (
                "x-forwarded-for".into(),
                "198.51.100.1, 203.0.113.9, 10.0.0.5".into(),
            ),
            ("x-forwarded-proto".into(), "https".into()),
        ];
        let res = resolve_client(peer, &hdrs, &cfg);
        assert_eq!(res.ip, "203.0.113.9".parse::<IpAddr>().unwrap());
        assert_eq!(res.proto.as_deref(), Some("https"));
    }
}
