//! Unified IPv6 `[::1]` authority parsing, Host header formatting, listen-address
//! parsing shared across the crates.
//!
//! Primary references:
//! - RFC 3986 §3.2.2 (IP-literal bracket syntax for IPv6 addresses in URIs)
//! - RFC 9110 §7.2 (`Host` header formatting)
//! - RFC 4291 (IPv6 addressing)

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
        // Reject zone identifiers (`%...`) and validate strict IPv6 syntax so socket
        // dialers never see ambiguous scoped literals.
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
