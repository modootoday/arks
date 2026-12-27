//! The proxy between a git remote and this host, for `http://` and `https://` addresses.
//!
//! Primary: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpproxy>,
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-remoteltnamegtproxy>,
//! <https://curl.se/docs/manpage.html#ENVIRONMENT>.
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §T.

use crate::url_host;
use arks_config::{ConfigScope, ConfigSet};
use std::io::{Read, Write};
use std::net::IpAddr;

/// The port of a proxy whose address names none.
const DEFAULT_PORT: u16 = 1080;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Http,
    /// `remote_names`: the proxy looks up the name of the host (`socks5h`).
    Socks5 {
        remote_names: bool,
    },
    /// Not supported for `http://` addresses.
    Other,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Proxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    /// The scheme as it was given, for the message of a kind that is not supported.
    pub scheme: String,
    user: Option<String>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Proxy({}://{}:{})", self.scheme, self.host, self.port)
    }
}

/// The proxy for `url`, an address of the remote `name`; `None` where the host itself is asked.
/// The first setting that is there decides, also an empty one. `of_clone` are the settings of a
/// repository that does not exist yet; it takes no others from the place where it is made.
pub fn proxy_of_remote(
    name: Option<&str>,
    of_clone: Option<&[(String, Option<String>)]>,
    url: &str,
) -> Result<Option<Proxy>, String> {
    let cfg = match of_clone {
        None => {
            let here = std::env::current_dir().unwrap_or_else(|_| ".".into());
            ConfigSet::load_discovered(&here)
        }
        Some(settings) => {
            let mut cfg = ConfigSet::load(None);
            for (key, value) in settings {
                cfg.push(key.clone(), value.clone(), ConfigScope::Local);
            }
            cfg
        }
    };
    choose(&cfg, name, url, &|key| std::env::var(key).ok())
}

fn choose(
    cfg: &ConfigSet,
    name: Option<&str>,
    url: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<Proxy>, String> {
    let own: &[&str] = match url.starts_with("https://") {
        true => &["https_proxy", "HTTPS_PROXY"],
        // A server hands the header `Proxy:` of a request to its programs as `HTTP_PROXY`.
        false => &["http_proxy"],
    };
    let value = name
        .and_then(|name| cfg.get(&format!("remote.{name}.proxy")))
        .or_else(|| cfg.get_for_url("http", "proxy", url))
        .or_else(|| own.iter().find_map(|key| env(key)))
        .or_else(|| env("all_proxy"))
        .or_else(|| env("ALL_PROXY"));
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let direct = env("no_proxy").or_else(|| env("NO_PROXY"));
    if direct.is_some_and(|list| is_named_in(&list, url_host(url))) {
        return Ok(None);
    }
    Proxy::parse(value.trim()).map(Some)
}

/// Whether the list of `no_proxy` names `host`: itself, a domain above it, or a range of addresses.
fn is_named_in(list: &str, host: &str) -> bool {
    if list.trim() == "*" {
        return true;
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let address: Option<IpAddr> = host.parse().ok();
    list.split([',', ' ', '\t'])
        .filter(|entry| !entry.is_empty())
        .any(|entry| match address {
            Some(address) => is_in_range(address, entry),
            None => {
                let entry = entry.strip_prefix('.').unwrap_or(entry);
                let entry = entry.trim_end_matches('.').to_ascii_lowercase();
                let above = host.strip_suffix(&entry);
                !entry.is_empty() && above.is_some_and(|h| h.is_empty() || h.ends_with('.'))
            }
        })
}

/// `entry` is an address or `<address>/<bits>`.
fn is_in_range(address: IpAddr, entry: &str) -> bool {
    let (net, bits) = match entry.split_once('/') {
        Some((net, bits)) => match bits.parse::<u32>() {
            Ok(bits) => (net, Some(bits)),
            Err(_) => return false,
        },
        None => (entry, None),
    };
    let net = net.trim_start_matches('[').trim_end_matches(']');
    match (address, net.parse()) {
        (IpAddr::V4(a), Ok(IpAddr::V4(n))) => {
            let bits = bits.unwrap_or(32);
            bits <= 32 && (a.to_bits() ^ n.to_bits()).leading_zeros() >= bits
        }
        (IpAddr::V6(a), Ok(IpAddr::V6(n))) => {
            let bits = bits.unwrap_or(128);
            bits <= 128 && (a.to_bits() ^ n.to_bits()).leading_zeros() >= bits
        }
        _ => false,
    }
}

impl Proxy {
    fn parse(value: &str) -> Result<Self, String> {
        let (scheme, rest) = value.split_once("://").unwrap_or(("http", value));
        let scheme = scheme.to_ascii_lowercase();
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let (user, place) = match authority.rsplit_once('@') {
            Some((user, place)) => (Some(user.to_string()), place),
            None => (None, authority),
        };
        let refused = |why: &str| Err(format!("Unsupported proxy syntax in '{place}': {why}"));
        let (host, port) = match place.strip_prefix('[').and_then(|p| p.split_once(']')) {
            Some((host, port)) => (host, port.strip_prefix(':')),
            None => match place.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (place, None),
            },
        };
        if host.is_empty() {
            return refused("No host part in the URL");
        }
        let port = match port.map(str::parse::<u16>) {
            None => DEFAULT_PORT,
            Some(Ok(port)) => port,
            Some(Err(_)) => {
                return refused("Port number was not a decimal number between 0 and 65535");
            }
        };
        let kind = match scheme.as_str() {
            "socks5" | "socks5h" => ProxyKind::Socks5 {
                remote_names: scheme == "socks5h",
            },
            "https" | "socks4" | "socks4a" | "socks" => ProxyKind::Other,
            _ => ProxyKind::Http,
        };
        Ok(Self {
            kind,
            host: host.to_string(),
            port,
            scheme,
            user,
        })
    }

    /// The address with everything named, for the client of `https://`.
    pub fn address(&self) -> String {
        let user = self.user.as_ref().map(|u| format!("{u}@"));
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            _ => self.scheme.as_str(),
        };
        let host = match self.host.contains(':') {
            true => format!("[{}]", self.host),
            false => self.host.clone(),
        };
        format!(
            "{scheme}://{}{host}:{}",
            user.unwrap_or_default(),
            self.port
        )
    }

    /// The user and the password, when the address of the proxy has them.
    pub fn user(&self) -> Option<(String, String)> {
        let user = self.user.as_deref()?;
        let (name, word) = user.split_once(':').unwrap_or((user, ""));
        Some((unescaped(name), unescaped(word)))
    }

    /// Asks a SOCKS5 proxy at the other end of `stream` to connect to `host`
    /// ([RFC 1928](https://www.rfc-editor.org/rfc/rfc1928), [RFC 1929](https://www.rfc-editor.org/rfc/rfc1929)).
    pub fn connect_socks5<S: Read + Write>(
        &self,
        stream: &mut S,
        host: &str,
        port: u16,
    ) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("SOCKS5 proxy {}: {e}", self.host);
        let refused = |why: String| format!("SOCKS5 proxy {}: {why}", self.host);
        let user = self.user();
        let methods: &[u8] = if user.is_some() {
            &[5, 2, 0, 2]
        } else {
            &[5, 1, 0]
        };
        stream.write_all(methods).map_err(failed)?;
        let mut answer = [0u8; 2];
        stream.read_exact(&mut answer).map_err(failed)?;
        match (answer, &user) {
            ([5, 0], _) => {}
            ([5, 2], Some((name, word))) => {
                let mut login = vec![1];
                push_short(&mut login, name.as_bytes()).map_err(refused)?;
                push_short(&mut login, word.as_bytes()).map_err(refused)?;
                stream.write_all(&login).map_err(failed)?;
                stream.read_exact(&mut answer).map_err(failed)?;
                if answer[1] != 0 {
                    return Err(refused("the user was refused".into()));
                }
            }
            _ => return Err(refused("no way to log in that both sides know".into())),
        }
        let mut request = vec![5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(address) => push_address(&mut request, address),
            Err(_) => {
                request.push(3);
                push_short(&mut request, host.as_bytes()).map_err(refused)?;
            }
        }
        request.extend(port.to_be_bytes());
        stream.write_all(&request).map_err(failed)?;
        let mut head = [0u8; 4];
        stream.read_exact(&mut head).map_err(failed)?;
        if head[1] != 0 {
            return Err(refused(format!(
                "cannot connect to {host}:{port} (code {})",
                head[1]
            )));
        }
        let length = match head[3] {
            1 => 4,
            4 => 16,
            3 => {
                let mut length = [0u8; 1];
                stream.read_exact(&mut length).map_err(failed)?;
                usize::from(length[0])
            }
            kind => return Err(refused(format!("an address of the kind {kind}"))),
        };
        let mut bound = vec![0u8; length + 2];
        stream.read_exact(&mut bound).map_err(failed)
    }
}

fn push_address(to: &mut Vec<u8>, address: IpAddr) {
    match address {
        IpAddr::V4(a) => {
            to.push(1);
            to.extend(a.octets());
        }
        IpAddr::V6(a) => {
            to.push(4);
            to.extend(a.octets());
        }
    }
}

/// One byte with the length, then `bytes`.
fn push_short(to: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    let length = u8::try_from(bytes.len()).map_err(|_| "a name is too long".to_string())?;
    to.push(length);
    to.extend(bytes);
    Ok(())
}

/// `text` with its `%xx` replaced.
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        let hex = hex.and_then(|h| std::str::from_utf8(h).ok());
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
