//! Unified IPv6 `[::1]` authority parsing, Host header formatting, listen-address
//! parsing, and SSRF IP canonicalization helpers shared across `arks-net`,
//! `arks-remote`, `arks-server`, and `arks-hub`.
//!
//! Primary references:
//! - RFC 3986 §3.2.2 (IP-literal bracket syntax for IPv6 addresses in URIs)
//! - RFC 9110 §7.2 (`Host` header formatting)
//! - RFC 4291 / RFC 6890 (IPv6 special-purpose address ranges and IPv4-mapped IPv6)

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// Parse a URI authority (`[userinfo@]host[:port]`) into `(bare_host, Option<port>)`.
///
/// Supports:
/// - Bracketed IPv6 literals (`[::1]`, `[::1]:8080`, `[2001:db8::1]:443`, `[::ffff:127.0.0.1]:80`)
/// - IPv4 literals (`127.0.0.1`, `127.0.0.1:8080`)
/// - DNS hostnames (`example.com`, `example.com:443`)
///
/// Rejects empty hosts, unclosed or stray brackets, unbracketed IPv6 literals,
/// whitespace/control characters, and malformed or out-of-range ports.
pub fn parse_authority_host_port(authority: &str) -> Result<(String, Option<u16>), String> {
    if authority.is_empty()
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid authority `{authority}`"));
    }

    let hostport = match authority.rsplit_once('@') {
        Some((_, rest)) if !rest.is_empty() => rest,
        Some(_) => return Err(format!("missing host after userinfo in `{authority}`")),
        None => authority,
    };

    if let Some(rest) = hostport.strip_prefix('[') {
        let Some((inner, tail)) = rest.split_once(']') else {
            return Err(format!("unclosed IPv6 bracket in `{authority}`"));
        };
        if inner.is_empty() || inner.contains('[') || inner.contains(']') {
            return Err(format!("malformed IPv6 literal in `{authority}`"));
        }
        // Reject zone identifiers (`%...`) and validate strict IPv6 syntax so SSRF
        // guards and socket dialers never see ambiguous scoped literals.
        if inner.contains('%') || inner.parse::<Ipv6Addr>().is_err() {
            return Err(format!("invalid IPv6 address `{inner}` in `{authority}`"));
        }
        if tail.is_empty() {
            return Ok((inner.to_string(), None));
        }
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err(format!(
                "unexpected trailing characters after IPv6 literal in `{authority}`"
            ));
        };
        let port = parse_strict_port(port_str, authority)?;
        return Ok((inner.to_string(), Some(port)));
    }

    if hostport.contains('[') || hostport.contains(']') {
        return Err(format!("unexpected bracket in authority `{authority}`"));
    }

    match hostport.split_once(':') {
        None => Ok((hostport.to_string(), None)),
        Some((host, port_str)) => {
            if host.is_empty() {
                return Err(format!("missing host before port in `{authority}`"));
            }
            if port_str.contains(':') {
                return Err(format!(
                    "unbracketed IPv6 literal in authority `{authority}` (use `[...]`)"
                ));
            }
            let port = parse_strict_port(port_str, authority)?;
            Ok((host.to_string(), Some(port)))
        }
    }
}

fn parse_strict_port(port_str: &str, context: &str) -> Result<u16, String> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid port `{port_str}` in `{context}`"));
    }
    port_str
        .parse::<u16>()
        .map_err(|_| format!("port out of range `{port_str}` in `{context}`"))
}

/// Format `host` and `port` as a dialable `host:port` string, automatically bracketing
/// IPv6 literals (e.g. `::1`, `8080` -> `[::1]:8080`).
pub fn format_host_port(host: &str, port: u16) -> String {
    let bare = strip_ipv6_brackets(host);
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

/// Format an HTTP `Host` / HTTP/2 `:authority` header value per RFC 9110 §7.2,
/// bracketing IPv6 literals and omitting the port when it matches `default_port`.
pub fn format_http_host_header(host: &str, port: Option<u16>, default_port: u16) -> String {
    let bare = strip_ipv6_brackets(host);
    let formatted_host = if bare.contains(':') {
        format!("[{bare}]")
    } else {
        bare.to_string()
    };
    match port {
        Some(p) if p != default_port => format!("{formatted_host}:{p}"),
        _ => formatted_host,
    }
}

fn strip_ipv6_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

/// Returns `true` when `ip` targets a forbidden internal, link-local, metadata,
/// multicast, unspecified, CGNAT, benchmarking, tunneling, or loopback address
/// under the SSRF policy.
///
/// Properly canonicalizes IPv4-mapped IPv6 (`::ffff:127.0.0.1`,
/// `::ffff:169.254.169.254`, `::ffff:10.0.0.1`), deprecated IPv4-compatible IPv6
/// (`::127.0.0.1`, `::169.254.169.254`), NAT64 well-known (`64:ff9b::/96`),
/// RFC 8215 local NAT64 (`64:ff9b:1::/48`), 6to4 (`2002::/16`),
/// IPv4-translated (`::ffff:0:0:0/96`), and Teredo (`2001::/32`) addresses.
pub fn is_forbidden_ssrf_ip(ip: IpAddr, allow_private: bool, allow_loopback: bool) -> bool {
    if allow_private {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4, allow_loopback),
        IpAddr::V6(v6) => is_forbidden_v6(v6, allow_loopback),
    }
}

fn is_forbidden_v4(v4: Ipv4Addr, allow_loopback: bool) -> bool {
    if v4.is_loopback() {
        return !allow_loopback;
    }
    let [a, b, _, _] = v4.octets();
    // 0.0.0.0/8 ("this network", includes unspecified 0.0.0.0), RFC 1918 private,
    // 169.254.0.0/16 link-local / cloud metadata, broadcast, multicast,
    // RFC 6598 CGNAT (100.64.0.0/10), RFC 2544 benchmarking (198.18.0.0/15),
    // and reserved 240.0.0.0/4.
    a == 0
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || (a == 100 && (b & 0b1100_0000) == 64)
        || (a == 198 && (b & 0xfe) == 18)
        || a >= 240
}

fn is_forbidden_v6(v6: Ipv6Addr, allow_loopback: bool) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_forbidden_v4(v4, allow_loopback);
    }
    if v6.is_loopback() {
        return !allow_loopback;
    }
    if v6.is_unspecified() {
        return true;
    }
    // Deprecated IPv4-compatible IPv6 (`::a.b.c.d`, checked after `::` and `::1`).
    if let Some(v4) = v6.to_ipv4() {
        return is_forbidden_v4(v4, allow_loopback);
    }
    let segs = v6.segments();
    // RFC 6052 NAT64 well-known prefix `64:ff9b::/96`.
    if segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0
    {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_forbidden_v4(v4, allow_loopback);
    }
    // RFC 8215 local-use NAT64 prefix `64:ff9b:1::/48`.
    if segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001 {
        return true;
    }
    // RFC 2765 / RFC 6890 IPv4-translated prefix `::ffff:0:0:0/96`.
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0
    {
        return true;
    }
    // RFC 3056 6to4 prefix `2002::/16`: extract embedded IPv4 and recurse.
    if segs[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            (segs[1] & 0xff) as u8,
            (segs[2] >> 8) as u8,
            (segs[2] & 0xff) as u8,
        );
        return is_forbidden_v4(v4, allow_loopback);
    }
    // RFC 4380 Teredo tunneling prefix `2001::/32`.
    if segs[0] == 0x2001 && segs[1] == 0 {
        return true;
    }
    let seg0 = segs[0];
    // Multicast (`ff00::/8`), ULA (`fc00::/7`), link-local (`fe80::/10`),
    // and deprecated site-local (`fec0::/10`).
    v6.is_multicast()
        || (seg0 & 0xfe00) == 0xfc00
        || (seg0 & 0xffc0) == 0xfe80
        || (seg0 & 0xffc0) == 0xfec0
}

/// Parse a listen socket address (`127.0.0.1:8080`, `[::1]:0`, `[::]:8080`,
/// `localhost:8080`, etc.) into a [`SocketAddr`].
pub fn parse_listen_addr(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty listen address".into());
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Ok(addr);
    }
    if let Ok((host, Some(port))) = parse_authority_host_port(trimmed) {
        if host.eq_ignore_ascii_case("localhost") {
            return Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, port));
        }
    }
    Err(format!(
        "invalid listen address `{raw}` (expected IPv4:port or [IPv6]:port)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_authority_handles_ipv6_ipv4_hostnames_and_rejects_malformed() {
        assert_eq!(
            parse_authority_host_port("[::1]").unwrap(),
            ("::1".into(), None)
        );
        assert_eq!(
            parse_authority_host_port("[::1]:8080").unwrap(),
            ("::1".into(), Some(8080))
        );
        assert_eq!(
            parse_authority_host_port("[2001:db8::1]:443").unwrap(),
            ("2001:db8::1".into(), Some(443))
        );
        assert_eq!(
            parse_authority_host_port("user:pass@[::1]:2222").unwrap(),
            ("::1".into(), Some(2222))
        );
        assert_eq!(
            parse_authority_host_port("127.0.0.1:9418").unwrap(),
            ("127.0.0.1".into(), Some(9418))
        );
        assert_eq!(
            parse_authority_host_port("example.com").unwrap(),
            ("example.com".into(), None)
        );
        assert_eq!(
            parse_authority_host_port("example.com:8443").unwrap(),
            ("example.com".into(), Some(8443))
        );

        // Malformed inputs fail closed.
        for bad in [
            "",
            "[::1",
            "::1]",
            "[]",
            "[::1]:",
            "[::1]:abc",
            "[::1]:99999",
            "[::1]extra",
            "[not-ipv6]:80",
            "2001:db8::1",
            "example.com:",
            "example.com:+80",
            ":8080",
            "user@",
            "bad host:80",
            "[fe80::1%eth0]",
            "[::1%lo]:8080",
            "[::ffff:169.254.169.254%25eth0]",
        ] {
            assert!(
                parse_authority_host_port(bad).is_err(),
                "expected error for malformed authority `{bad}`"
            );
        }
    }

    #[test]
    fn format_helpers_bracket_ipv6_and_omit_default_port() {
        assert_eq!(format_host_port("::1", 8080), "[::1]:8080");
        assert_eq!(format_host_port("[::1]", 8080), "[::1]:8080");
        assert_eq!(format_host_port("127.0.0.1", 8080), "127.0.0.1:8080");
        assert_eq!(format_host_port("example.com", 443), "example.com:443");

        assert_eq!(format_http_host_header("::1", None, 80), "[::1]");
        assert_eq!(format_http_host_header("::1", Some(80), 80), "[::1]");
        assert_eq!(format_http_host_header("::1", Some(8080), 80), "[::1]:8080");
        assert_eq!(
            format_http_host_header("2001:db8::1", Some(443), 443),
            "[2001:db8::1]"
        );
        assert_eq!(
            format_http_host_header("example.com", Some(443), 443),
            "example.com"
        );
        assert_eq!(
            format_http_host_header("example.com", Some(8443), 443),
            "example.com:8443"
        );
    }

    #[test]
    fn ssrf_ip_check_canonicalizes_ipv4_mapped_and_special_ranges() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();

        // Loopback respects allow_loopback.
        assert!(is_forbidden_ssrf_ip(ip("127.0.0.1"), false, false));
        assert!(!is_forbidden_ssrf_ip(ip("127.0.0.1"), false, true));
        assert!(is_forbidden_ssrf_ip(ip("::1"), false, false));
        assert!(!is_forbidden_ssrf_ip(ip("::1"), false, true));
        assert!(is_forbidden_ssrf_ip(ip("::ffff:127.0.0.1"), false, false));
        assert!(!is_forbidden_ssrf_ip(ip("::ffff:127.0.0.1"), false, true));
        assert!(is_forbidden_ssrf_ip(ip("::127.0.0.1"), false, false));
        // 6to4 encoding 127.0.0.1 (0x7f00:0001) respects allow_loopback.
        assert!(is_forbidden_ssrf_ip(ip("2002:7f00:0001::1"), false, false));
        assert!(!is_forbidden_ssrf_ip(ip("2002:7f00:0001::1"), false, true));

        // Private, metadata, CGNAT, benchmarking, ULA, link-local, unspecified, multicast,
        // NAT64 (well-known & RFC 8215 local), 6to4 internal, IPv4-translated, and Teredo
        // blocked even when allow_loopback=true.
        for forbidden in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "198.18.0.1",
            "198.19.255.254",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "::169.254.169.254",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "64:ff9b:1::169.254.169.254",
            "::ffff:0:169.254.169.254",
            "::ffff:0:127.0.0.1",
            "2002:a9fe:a9fe::1",
            "2002:0a00:0001::1",
            "2002:c0a8:0101::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(
                is_forbidden_ssrf_ip(ip(forbidden), false, true),
                "expected `{forbidden}` to be forbidden"
            );
            assert!(
                !is_forbidden_ssrf_ip(ip(forbidden), true, false),
                "expected `{forbidden}` to be allowed when allow_private=true"
            );
        }

        // Public IPv4, IPv6, and public-embedded 6to4 (`93.184.216.34` = 0x5db8:d822) are allowed.
        assert!(!is_forbidden_ssrf_ip(ip("93.184.216.34"), false, false));
        assert!(!is_forbidden_ssrf_ip(
            ip("2606:2800:220:1:248:1893:25c8:1946"),
            false,
            false
        ));
        assert!(!is_forbidden_ssrf_ip(ip("2002:5db8:d822::1"), false, false));
    }

    #[test]
    fn parse_listen_addr_accepts_ipv6_ipv4_and_localhost() {
        let v6 = parse_listen_addr("[::1]:0").unwrap();
        assert!(v6.is_ipv6());
        assert_eq!(v6.port(), 0);

        let v6_any = parse_listen_addr("[::]:8080").unwrap();
        assert!(v6_any.is_ipv6());
        assert_eq!(v6_any.port(), 8080);

        let v4 = parse_listen_addr("127.0.0.1:9418").unwrap();
        assert!(v4.is_ipv4());
        assert_eq!(v4.port(), 9418);

        let local = parse_listen_addr("localhost:3000").unwrap();
        assert_eq!(local.port(), 3000);

        assert!(parse_listen_addr("").is_err());
        assert!(parse_listen_addr("[::1]").is_err());
        assert!(parse_listen_addr("not-an-addr").is_err());
    }
}
