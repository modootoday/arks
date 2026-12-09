//! `arks update` — cryptographically verified self-updater (G70).
//!
//! Strictly `arks`-only (`git` personality routes to stock-Git exit `1`).
//! Fails closed before staging on URL policy violations, invalid Ed25519 DSSE
//! provenance, SHA256SUMS mismatch, tar path traversal, or health probe failure,
//! with automatic Linux glibc-to-musl fallback and atomic post-swap rollback.
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §11 (`G70`).

#![forbid(unsafe_code)]

use crate::cmd::update_check::cmp_versions;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_hash::{ObjectFormat, hash_container_bytes};
use arks_kinetic::dsse::{
    DsseEnvelope, IN_TOTO_PAYLOAD_TYPE, IN_TOTO_STATEMENT_TYPE, SIGSTORE_BUNDLE_MEDIA_TYPE,
    SigstoreBundle, dsse_pae, ed25519_key_id, parse_ed25519_verifying_key,
};
use base64::Engine as _;
use base64::engine::general_purpose::{
    STANDARD as B64_STD, STANDARD_NO_PAD as B64_STD_NP, URL_SAFE as B64_URL,
    URL_SAFE_NO_PAD as B64_URL_NP,
};
use ed25519_dalek::{Signature, VerifyingKey};
use flate2::read::{DeflateDecoder, GzDecoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Default release manifest URL for official `arks` releases.
pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://github.com/modootoday/arks/releases/latest/download/manifest.json";

/// Embedded official release Ed25519 verifying keys (active release-signing key + offline
/// standby rotation key, comma-separated; override via `--verify-key`, `ARKS_UPDATE_VERIFY_KEY`,
/// or `arks.updateVerifyKey`).
pub const EMBEDDED_RELEASE_VERIFY_KEY_HEX: &str = concat!(
    "94c9cce6fc1fec6701ebe9807cd9f2a7400f3bfd1cef2aeb8b61db7d0877ff15,",
    "da6d76fbd07d01c5ec5b48e2a4fdc083b0f7134bc4466b6760be274630c0146e"
);

const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_DSSE_PAYLOAD_BYTES: usize = 512 * 1024;
const MAX_DSSE_SIGNATURES: usize = 64;
const MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;
const MAX_EXTRACTED_BINARY_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_TAR_BYTES: usize = MAX_EXTRACTED_BINARY_BYTES + 4 * 1024 * 1024;
const MAX_HTTPS_REDIRECTS: usize = 5;
#[cfg(target_os = "linux")]
const MAX_GLIBC_SCAN_BYTES: usize = 4 * 1024 * 1024;

const UPDATE_USAGE: &str = "usage: arks update [--check] [--version <ver>] [--feed-url <url>] \
[--target <triple>] [--verify-key <key>] [--install-path <path>] \
[--allow-downgrade] [-f|--force] [-y|--yes] [--json] [-h|--help]\n";

fn default_artifact_format() -> String {
    "tar.gz".to_string()
}

/// Platform artifact descriptor inside [`UpdateManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactEntry {
    pub url: String,
    pub filename: String,
    #[serde(default = "default_artifact_format")]
    pub format: String,
}

/// Release manifest JSON schema consumed by `arks update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub sha256sums_url: String,
    pub attestation_url: String,
    #[serde(default)]
    pub min_glibc: Option<String>,
    pub artifacts: BTreeMap<String, ArtifactEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct UpdateArgs {
    show_help: bool,
    check: bool,
    version: Option<String>,
    feed_url: Option<String>,
    target: Option<String>,
    verify_key: Option<String>,
    install_path: Option<PathBuf>,
    allow_downgrade: bool,
    force: bool,
    yes: bool,
    json: bool,
}

#[derive(Debug, Serialize)]
struct UpdateJsonReport {
    ok: bool,
    action: &'static str,
    current_version: &'static str,
    version: String,
    update_available: bool,
    target: String,
    requested_target: String,
    glibc_fallback: bool,
    artifact_filename: String,
    artifact_url: String,
    sha256: String,
    verified_key_id: String,
    installed_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe_version: Option<String>,
}

fn err_msg(msg: impl Into<String>) -> CliError {
    CliError::Msg(msg.into())
}

fn usage_err(msg: impl Into<String>) -> CliError {
    CliError::Usage(msg.into())
}

/// Entry point for `arks update [<options>]`.
pub fn cmd_update(args: &[String]) -> CliResult<()> {
    let opts = parse_update_args(args)?;
    if opts.show_help {
        print!("{UPDATE_USAGE}");
        return Ok(());
    }
    let trusted_keys = resolve_trusted_keys(opts.verify_key.as_deref())?;
    let manifest_url = resolve_manifest_url(opts.feed_url.as_deref(), opts.version.as_deref());
    let install_path = match opts.install_path.as_deref() {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe().map_err(|e| err_msg(format!("current_exe: {e}")))?,
    };

    let manifest_bytes = fetch_bounded_bytes(&manifest_url, MAX_METADATA_BYTES)?;
    let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| err_msg(format!("parse release manifest `{manifest_url}`: {e}")))?;
    if manifest.version.trim().is_empty() {
        return Err(err_msg("release manifest has an empty `version` field"));
    }
    if let Some(ref pinned) = opts.version
        && normalize_version(&manifest.version) != normalize_version(pinned)
    {
        return Err(err_msg(format!(
            "manifest version `{}` does not match `--version {pinned}`",
            manifest.version
        )));
    }

    let requested_target = opts
        .target
        .clone()
        .unwrap_or_else(|| compiled_target_triple().to_string());
    let min_glibc = match manifest.min_glibc.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(
            parse_glibc_version(raw)
                .ok_or_else(|| err_msg(format!("invalid `min_glibc` version `{raw}`")))?,
        ),
        _ => None,
    };
    let (target, glibc_fallback) = resolve_target_with_glibc_fallback(
        &requested_target,
        detect_host_glibc_version(),
        min_glibc,
        &manifest.artifacts,
    )
    .map_err(err_msg)?;
    let artifact = manifest
        .artifacts
        .get(&target)
        .ok_or_else(|| err_msg(format!("selected target `{target}` missing")))?
        .clone();
    validate_artifact_filename(&artifact.filename)?;
    for u in [
        &manifest.sha256sums_url,
        &manifest.attestation_url,
        &artifact.url,
    ] {
        validate_update_url(u)?;
    }

    // Fail-closed cryptographic verification of SHA256SUMS + Ed25519 DSSE BEFORE staging.
    let sums_bytes = fetch_bounded_bytes(&manifest.sha256sums_url, MAX_METADATA_BYTES)?;
    let att_bytes = fetch_bounded_bytes(&manifest.attestation_url, MAX_METADATA_BYTES)?;
    let verified_key_id = verify_release_dsse_and_sums(&att_bytes, &sums_bytes, &trusted_keys)?;
    let expected_sha256 = parse_sha256sums(&sums_bytes)?
        .remove(&artifact.filename)
        .ok_or_else(|| {
            err_msg(format!(
                "SHA256SUMS missing entry for `{}`",
                artifact.filename
            ))
        })?;

    let current = env!("CARGO_PKG_VERSION");
    let cmp = cmp_versions(&manifest.version, current);
    let mut report = UpdateJsonReport {
        ok: true,
        action: "check",
        current_version: current,
        version: manifest.version,
        update_available: cmp == Ordering::Greater,
        target,
        requested_target,
        glibc_fallback,
        artifact_filename: artifact.filename,
        artifact_url: artifact.url,
        sha256: expected_sha256,
        verified_key_id,
        installed_path: install_path.display().to_string(),
        probe_version: None,
    };
    if opts.check {
        return emit_report(opts.json, &report);
    }
    if cmp == Ordering::Less && !opts.allow_downgrade && !opts.force {
        return Err(err_msg(format!(
            "refusing downgrade from arks {current} to {} (hint: pass --allow-downgrade or --force)",
            report.version
        )));
    }
    if cmp == Ordering::Equal && !opts.allow_downgrade && !opts.force {
        report.action = "up_to_date";
        report.update_available = false;
        return emit_report(opts.json, &report);
    }

    // Fetch artifact and verify constant-time SHA-256 BEFORE touching disk.
    let artifact_bytes = fetch_bounded_bytes(&report.artifact_url, MAX_ARTIFACT_BYTES)?;
    let actual_sha256 = sha256_hex(&artifact_bytes);
    if !ct_eq_bytes(actual_sha256.as_bytes(), report.sha256.as_bytes()) {
        return Err(err_msg(format!(
            "SHA-256 mismatch for `{}`: expected {}, got {actual_sha256}",
            report.artifact_filename, report.sha256
        )));
    }

    let binary_bytes = extract_artifact_binary(&artifact.format, &artifact_bytes)?;
    let probe_ver = atomic_install_with_probe_and_rollback(&install_path, &binary_bytes)?;
    let _ = opts.yes;
    report.action = "updated";
    report.sha256 = actual_sha256;
    report.probe_version = Some(probe_ver);
    emit_report(opts.json, &report)
}

fn emit_report(json: bool, r: &UpdateJsonReport) -> CliResult<()> {
    if json {
        let s = serde_json::to_string(r).map_err(|e| err_msg(format!("serialize JSON: {e}")))?;
        println!("{s}");
        return Ok(());
    }
    let fb = if r.glibc_fallback {
        ", glibc-to-musl fallback"
    } else {
        ""
    };
    match r.action {
        "check" if r.update_available => println!(
            "Update available: arks {} -> {} (target: {}{fb}, key: {}, sha256: {})",
            r.current_version, r.version, r.target, r.verified_key_id, r.sha256
        ),
        "check" => println!(
            "arks {} is up to date (manifest: {}, target: {}, key: {})",
            r.current_version, r.version, r.target, r.verified_key_id
        ),
        "up_to_date" => println!(
            "arks {} is already up to date (pass --force to reinstall).",
            r.current_version
        ),
        _ => println!(
            "Updated arks {} -> {} at {} (target: {}{fb}, sha256: {}, key: {})",
            r.current_version, r.version, r.installed_path, r.target, r.sha256, r.verified_key_id
        ),
    }
    Ok(())
}

fn parse_update_args(args: &[String]) -> CliResult<UpdateArgs> {
    let mut p = UpdateArgs::default();
    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--" {
            return match args.get(i + 1) {
                Some(pos) => Err(usage_err(format!("unexpected positional `{pos}`"))),
                None => Ok(p),
            };
        }
        if tok.starts_with("--") {
            let (flag, inline) = tok
                .split_once('=')
                .map_or((tok, None), |(k, v)| (k, Some(v)));
            let set_bool = |dst: &mut bool| -> CliResult<()> {
                if inline.is_some() {
                    return Err(usage_err(format!("option `{flag}` takes no value")));
                }
                *dst = true;
                Ok(())
            };
            let take_val = |i: &mut usize| -> CliResult<String> {
                match inline {
                    Some("") => Err(usage_err(format!("option `{flag}` needs a value"))),
                    Some(v) => Ok(v.to_string()),
                    None => match args.get(*i + 1).map(String::as_str) {
                        Some(v) if !v.is_empty() && v != "--" => {
                            *i += 1;
                            Ok(v.to_string())
                        }
                        _ => Err(usage_err(format!("option `{flag}` needs a value"))),
                    },
                }
            };
            match flag {
                "--help" => {
                    set_bool(&mut p.show_help)?;
                    return Ok(p);
                }
                "--check" => set_bool(&mut p.check)?,
                "--allow-downgrade" => set_bool(&mut p.allow_downgrade)?,
                "--force" => set_bool(&mut p.force)?,
                "--yes" => set_bool(&mut p.yes)?,
                "--json" => set_bool(&mut p.json)?,
                "--version" => p.version = Some(take_val(&mut i)?),
                "--feed-url" => p.feed_url = Some(take_val(&mut i)?),
                "--target" => p.target = Some(take_val(&mut i)?),
                "--verify-key" => p.verify_key = Some(take_val(&mut i)?),
                "--install-path" => p.install_path = Some(PathBuf::from(take_val(&mut i)?)),
                _ => return Err(usage_err(format!("unknown option `{flag}` for `update`"))),
            }
        } else if tok.starts_with('-') && tok.len() > 1 {
            for ch in tok[1..].chars() {
                match ch {
                    'h' => {
                        p.show_help = true;
                        return Ok(p);
                    }
                    'f' => p.force = true,
                    'y' => p.yes = true,
                    _ => return Err(usage_err(format!("unknown option `-{ch}` for `update`"))),
                }
            }
        } else {
            return Err(usage_err(format!("unexpected positional `{tok}`")));
        }
        i += 1;
    }
    Ok(p)
}

fn normalize_version(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).to_string()
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn non_empty_cfg(key: &str) -> Option<String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    ConfigSet::load_discovered(&cwd)
        .get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_manifest_url(cli_override: Option<&str>, pinned_version: Option<&str>) -> String {
    if let Some(u) = cli_override.map(str::trim).filter(|s| !s.is_empty()) {
        return u.to_string();
    }
    if let Some(u) = non_empty_env("ARKS_UPDATE_MANIFEST_URL")
        .or_else(|| non_empty_cfg("arks.updateManifestUrl"))
    {
        return u;
    }
    if let Some(ver) = pinned_version.map(str::trim).filter(|s| !s.is_empty()) {
        let tag = if ver.starts_with(['v', 'V']) {
            ver.to_string()
        } else {
            format!("v{ver}")
        };
        return format!("https://github.com/modootoday/arks/releases/download/{tag}/manifest.json");
    }
    DEFAULT_UPDATE_MANIFEST_URL.to_string()
}

fn resolve_trusted_keys(cli_override: Option<&str>) -> CliResult<Vec<VerifyingKey>> {
    let spec = cli_override
        .map(str::to_string)
        .or_else(|| non_empty_env("ARKS_UPDATE_VERIFY_KEY"))
        .or_else(|| non_empty_cfg("arks.updateVerifyKey"))
        .or_else(|| {
            (!EMBEDDED_RELEASE_VERIFY_KEY_HEX.trim().is_empty())
                .then(|| EMBEDDED_RELEASE_VERIFY_KEY_HEX.to_string())
        })
        .ok_or_else(|| {
            err_msg(
                "no trusted Ed25519 verifying key configured; pass --verify-key or set ARKS_UPDATE_VERIFY_KEY",
            )
        })?;
    let mut keys = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        keys.push(
            parse_ed25519_verifying_key(part)
                .map_err(|e| err_msg(format!("invalid Ed25519 verifying key: {e}")))?,
        );
    }
    if keys.is_empty() {
        return Err(err_msg("no valid Ed25519 verifying key configured"));
    }
    Ok(keys)
}

/// Return the default compiled target triple for this `arks` binary.
pub fn compiled_target_triple() -> &'static str {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") if cfg!(target_env = "musl") => "x86_64-unknown-linux-musl",
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") if cfg!(target_env = "musl") => "aarch64-unknown-linux-musl",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        ("x86_64", "macos") => "x86_64-apple-darwin",
        ("aarch64", "macos") => "aarch64-apple-darwin",
        ("x86_64", "windows") if cfg!(target_env = "gnu") => "x86_64-pc-windows-gnu",
        ("x86_64", "windows") => "x86_64-pc-windows-msvc",
        ("aarch64", "windows") if cfg!(target_env = "gnu") => "aarch64-pc-windows-gnu",
        ("aarch64", "windows") => "aarch64-pc-windows-msvc",
        _ => "unknown",
    }
}

/// Parse a dotted `(major, minor)` glibc version string such as `"2.28"` or `"2.17"`.
pub fn parse_glibc_version(raw: &str) -> Option<(u32, u32)> {
    let mut parts = raw.trim().split('.');
    let major = parts.next()?;
    let minor: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if major.is_empty() || minor.is_empty() || !major.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Detect the host glibc version safely without `unsafe` FFI.
pub fn detect_host_glibc_version() -> Option<(u32, u32)> {
    if let Some(v) = non_empty_env("ARKS_HOST_GLIBC_VERSION") {
        return parse_glibc_version(&v);
    }
    #[cfg(target_os = "linux")]
    if let Ok(maps) = fs::read_to_string("/proc/self/maps") {
        if let Some(ver) = parse_glibc_from_maps_text(&maps) {
            return Some(ver);
        }
        if let Some(path) = find_mapped_libc_so_path(&maps)
            && let Ok(file) = fs::File::open(path)
        {
            let mut buf = Vec::new();
            if file
                .take(MAX_GLIBC_SCAN_BYTES as u64)
                .read_to_end(&mut buf)
                .is_ok()
            {
                return parse_glibc_from_libc_banner(&buf);
            }
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_glibc_from_maps_text(maps: &str) -> Option<(u32, u32)> {
    maps.lines().find_map(|line| {
        let fname = line.split_whitespace().last()?.rsplit('/').next()?;
        parse_glibc_version(fname.strip_prefix("libc-")?.strip_suffix(".so")?)
    })
}

#[cfg(any(target_os = "linux", test))]
fn find_mapped_libc_so_path(maps: &str) -> Option<&str> {
    maps.lines().find_map(|line| {
        let path = line.split_whitespace().last()?;
        (path.starts_with('/') && path.rsplit('/').next() == Some("libc.so.6")).then_some(path)
    })
}

#[cfg(any(target_os = "linux", test))]
fn parse_glibc_from_libc_banner(bytes: &[u8]) -> Option<(u32, u32)> {
    const MARKER: &[u8] = b"GNU C Library";
    const RELEASE: &[u8] = b"release version ";
    let mut off = 0usize;
    while let Some(rel) = bytes[off..].windows(MARKER.len()).position(|w| w == MARKER) {
        let start = off + rel;
        let win = &bytes[start..start.saturating_add(256).min(bytes.len())];
        if let Some(rp) = win.windows(RELEASE.len()).position(|w| w == RELEASE) {
            let tail = &win[rp + RELEASE.len()..];
            let end = tail
                .iter()
                .position(|&b| !(b.is_ascii_digit() || b == b'.'))
                .unwrap_or(tail.len());
            if let Ok(raw) = std::str::from_utf8(&tail[..end])
                && let Some(ver) = parse_glibc_version(raw.trim_end_matches('.'))
            {
                return Some(ver);
            }
        }
        off = start.saturating_add(MARKER.len());
    }
    None
}

/// Select the release artifact target triple, falling back from `*-unknown-linux-gnu`
/// to `*-unknown-linux-musl` when `host_glibc < min_glibc`.
pub fn resolve_target_with_glibc_fallback(
    requested_target: &str,
    host_glibc: Option<(u32, u32)>,
    min_glibc: Option<(u32, u32)>,
    available: &BTreeMap<String, ArtifactEntry>,
) -> Result<(String, bool), String> {
    if let Some(prefix) = requested_target.strip_suffix("-unknown-linux-gnu") {
        let musl = format!("{prefix}-unknown-linux-musl");
        if let (Some(host), Some(min)) = (host_glibc, min_glibc)
            && host < min
        {
            return if available.contains_key(&musl) {
                Ok((musl, true))
            } else {
                Err(format!(
                    "host glibc {}.{} < required {}.{} for `{requested_target}` and no `{musl}` fallback exists",
                    host.0, host.1, min.0, min.1
                ))
            };
        }
        if available.contains_key(requested_target) {
            return Ok((requested_target.to_string(), false));
        }
        if available.contains_key(&musl) {
            return Ok((musl, true));
        }
    }
    if available.contains_key(requested_target) {
        return Ok((requested_target.to_string(), false));
    }
    Err(format!(
        "release manifest missing artifact for target `{requested_target}`"
    ))
}

/// Enforce `https://` or loopback-only `http://` (`127.0.0.1`, `[::1]`, `localhost`) URLs.
pub fn validate_update_url(url: &str) -> CliResult<()> {
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(err_msg(format!("invalid update URL `{url}`")));
    }
    fn url_authority(rest: &str) -> &str {
        &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())]
    }
    if let Some(rest) = url.strip_prefix("https://") {
        let (host, _) = arks_net::ipv6::parse_authority_host_port(url_authority(rest))
            .map_err(|e| err_msg(format!("invalid https:// URL `{url}`: {e}")))?;
        return if host.is_empty() {
            Err(err_msg(format!("missing host in `{url}`")))
        } else {
            Ok(())
        };
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let (host, _) = arks_net::ipv6::parse_authority_host_port(url_authority(rest))
            .map_err(|e| err_msg(format!("invalid http:// URL `{url}`: {e}")))?;
        if host.eq_ignore_ascii_case("localhost")
            || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        {
            return Ok(());
        }
        return Err(err_msg(format!(
            "refusing insecure non-loopback http:// URL `{url}`; use https://"
        )));
    }
    Err(err_msg(format!(
        "unsupported update URL scheme `{url}` (only https:// and loopback http:// allowed)"
    )))
}

fn fetch_bounded_bytes(url: &str, max_bytes: usize) -> CliResult<Vec<u8>> {
    validate_update_url(url)?;
    if url.starts_with("http://") {
        let resp =
            arks_remote::http_get(url).map_err(|e| err_msg(format!("fetch `{url}`: {e}")))?;
        return (resp.body.len() <= max_bytes)
            .then_some(resp.body)
            .ok_or_else(|| {
                err_msg(format!(
                    "response from `{url}` exceeds {max_bytes} byte cap"
                ))
            });
    }
    let policy = arks_net::HttpsPolicy::from_environment();
    let mut cur = url.to_string();
    for _ in 0..=MAX_HTTPS_REDIRECTS {
        validate_update_url(&cur)?;
        if !cur.starts_with("https://") {
            return Err(err_msg(format!("refusing HTTPS downgrade to `{cur}`")));
        }
        let host = arks_net::url_host(&cur).to_ascii_lowercase();
        let agent = policy
            .agent_config_builder(&host)
            .map_err(err_msg)?
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .user_agent(concat!("arks-update/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .build()
            .new_agent();
        let resp = agent
            .get(&cur)
            .call()
            .map_err(|e| err_msg(format!("fetch `{cur}`: {e}")))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .ok_or_else(|| err_msg(format!("HTTP {status} redirect missing Location")))?;
            cur = if loc.starts_with("https://") {
                loc.to_string()
            } else if loc.starts_with('/')
                && let Some(rest) = cur.strip_prefix("https://")
            {
                format!(
                    "https://{}{loc}",
                    &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())]
                )
            } else {
                return Err(err_msg(format!("refusing unsafe redirect `{loc}`")));
            };
            continue;
        }
        let mut body = Vec::new();
        let cap = if (200..300).contains(&status) {
            (max_bytes as u64).saturating_add(1)
        } else {
            512
        };
        resp.into_body()
            .into_reader()
            .take(cap)
            .read_to_end(&mut body)
            .map_err(|e| err_msg(format!("read `{cur}`: {e}")))?;
        if !(200..300).contains(&status) {
            return Err(err_msg(format!(
                "fetch `{cur}` failed HTTP {status}: {}",
                String::from_utf8_lossy(&body).trim()
            )));
        }
        return (body.len() <= max_bytes).then_some(body).ok_or_else(|| {
            err_msg(format!(
                "response from `{cur}` exceeds {max_bytes} byte cap"
            ))
        });
    }
    Err(err_msg(format!(
        "too many redirects (> {MAX_HTTPS_REDIRECTS}) fetching `{url}`"
    )))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in hash_container_bytes(ObjectFormat::Sha256, bytes).as_bytes() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .fold(0u8, |acc, (&x, &y)| acc | (x ^ y))
            == 0
}

fn decode_b64(input: &str) -> Result<Vec<u8>, String> {
    if input.is_empty() {
        return Err("empty base64".into());
    }
    B64_STD
        .decode(input)
        .or_else(|_| B64_STD_NP.decode(input))
        .or_else(|_| B64_URL.decode(input))
        .or_else(|_| B64_URL_NP.decode(input))
        .map_err(|e| format!("invalid base64: {e}"))
}

fn parse_release_attestation_envelope(bytes: &[u8]) -> CliResult<(DsseEnvelope, Option<String>)> {
    let raw: Value =
        serde_json::from_slice(bytes).map_err(|e| err_msg(format!("parse DSSE JSON: {e}")))?;
    if raw.get("mediaType").is_some() || raw.get("dsseEnvelope").is_some() {
        let b: SigstoreBundle = serde_json::from_value(raw)
            .map_err(|e| err_msg(format!("parse Sigstore bundle: {e}")))?;
        if b.media_type != SIGSTORE_BUNDLE_MEDIA_TYPE || !b.verification_material.is_object() {
            return Err(err_msg("invalid Sigstore bundle metadata"));
        }
        let hint = b
            .verification_material
            .get("publicKey")
            .and_then(|pk| pk.get("hint"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        return Ok((b.dsse_envelope, hint));
    }
    let env: DsseEnvelope =
        serde_json::from_value(raw).map_err(|e| err_msg(format!("parse DSSE envelope: {e}")))?;
    Ok((env, None))
}

/// Strictly verify a release DSSE attestation (Ed25519 PAE + `in-toto` Statement v1)
/// binding `SHA256SUMS` to `sha256sums_bytes`.
pub fn verify_release_dsse_and_sums(
    attestation_bytes: &[u8],
    sha256sums_bytes: &[u8],
    trusted_keys: &[VerifyingKey],
) -> CliResult<String> {
    if trusted_keys.is_empty() {
        return Err(err_msg("cannot verify DSSE without trusted keys"));
    }
    let (env, req_key_id) = parse_release_attestation_envelope(attestation_bytes)?;
    if env.payload_type != IN_TOTO_PAYLOAD_TYPE {
        return Err(err_msg(format!(
            "unexpected DSSE payloadType `{}`",
            env.payload_type
        )));
    }
    if env.signatures.is_empty() || env.signatures.len() > MAX_DSSE_SIGNATURES {
        return Err(err_msg("invalid DSSE signature count"));
    }
    if env.payload.len() > MAX_DSSE_PAYLOAD_BYTES.div_ceil(3) * 4 {
        return Err(err_msg("DSSE payload exceeds size cap"));
    }
    let payload_bytes =
        decode_b64(&env.payload).map_err(|e| err_msg(format!("decode DSSE payload: {e}")))?;
    if payload_bytes.len() > MAX_DSSE_PAYLOAD_BYTES {
        return Err(err_msg("decoded DSSE payload exceeds size cap"));
    }

    let pae = dsse_pae(&env.payload_type, &payload_bytes);
    let key_id = env
        .signatures
        .iter()
        .find_map(|entry| {
            let sig_arr = <[u8; 64]>::try_from(decode_b64(&entry.sig).ok()?.as_slice()).ok()?;
            let sig = Signature::from_bytes(&sig_arr);
            trusted_keys.iter().find_map(|vk| {
                let kid = ed25519_key_id(vk);
                let ok_hint = req_key_id.as_deref().is_none_or(|r| r == kid);
                let ok_kid = entry.keyid.is_empty() || entry.keyid == kid;
                (ok_hint && ok_kid && vk.verify_strict(&pae, &sig).is_ok()).then_some(kid)
            })
        })
        .ok_or_else(|| {
            err_msg("DSSE Ed25519 signature verification failed: no valid trusted signature")
        })?;

    let stmt: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|e| err_msg(format!("parse DSSE in-toto statement: {e}")))?;
    if stmt.get("_type").and_then(Value::as_str) != Some(IN_TOTO_STATEMENT_TYPE) {
        return Err(err_msg("unsupported or missing in-toto statement `_type`"));
    }
    let subjects = stmt
        .get("subject")
        .and_then(Value::as_array)
        .ok_or_else(|| err_msg("DSSE statement missing `subject` array"))?;

    let mut expected_digest: Option<String> = None;
    let mut count = 0usize;
    for subj in subjects
        .iter()
        .filter(|s| s.get("name").and_then(Value::as_str) == Some("SHA256SUMS"))
    {
        count += 1;
        let raw_hex = subj
            .get("digest")
            .and_then(|d| d.get("sha256"))
            .and_then(Value::as_str)
            .ok_or_else(|| err_msg("DSSE `SHA256SUMS` subject missing `digest.sha256`"))?;
        let norm = raw_hex.trim().to_ascii_lowercase();
        if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err_msg(format!("invalid sha256 digest `{raw_hex}`")));
        }
        expected_digest = Some(norm);
    }
    let expected = match (count, expected_digest) {
        (1, Some(d)) => d,
        _ => {
            return Err(err_msg(format!(
                "expected 1 `SHA256SUMS` DSSE subject, found {count}"
            )));
        }
    };
    let actual = sha256_hex(sha256sums_bytes);
    if !ct_eq_bytes(actual.as_bytes(), expected.as_bytes()) {
        return Err(err_msg(format!(
            "DSSE `SHA256SUMS` digest mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(key_id)
}

/// Parse a `SHA256SUMS` document (`<64-hex>  <filename>` or `<64-hex> *<filename>`).
pub fn parse_sha256sums(bytes: &[u8]) -> CliResult<BTreeMap<String, String>> {
    let text =
        std::str::from_utf8(bytes).map_err(|e| err_msg(format!("SHA256SUMS non-UTF-8: {e}")))?;
    let mut map = BTreeMap::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.len() < 66
            || !line[..64].bytes().all(|b| b.is_ascii_hexdigit())
            || !line[64..].starts_with([' ', '\t'])
        {
            return Err(err_msg(format!("malformed SHA256SUMS line {}", idx + 1)));
        }
        let after_ws = line[64..].trim_start_matches([' ', '\t']);
        let name = after_ws.strip_prefix('*').unwrap_or(after_ws).trim();
        if name.is_empty() || name.contains('\0') {
            return Err(err_msg(format!(
                "invalid filename on SHA256SUMS line {}",
                idx + 1
            )));
        }
        let digest = line[..64].to_ascii_lowercase();
        if let Some(prev) = map.insert(name.to_string(), digest.clone())
            && prev != digest
        {
            return Err(err_msg(format!("conflicting SHA256SUMS for `{name}`")));
        }
    }
    if map.is_empty() {
        return Err(err_msg("SHA256SUMS contains no entries"));
    }
    Ok(map)
}

fn validate_artifact_filename(filename: &str) -> CliResult<()> {
    if filename.is_empty() || filename.contains(['/', '\\', '\0']) || matches!(filename, "." | "..")
    {
        return Err(err_msg(format!("unsafe artifact filename `{filename}`")));
    }
    Ok(())
}

fn extract_artifact_binary(format: &str, bytes: &[u8]) -> CliResult<Vec<u8>> {
    match format {
        "tar.gz" | "tgz" => extract_binary_from_tar_gz(bytes),
        "zip" => extract_binary_from_zip(bytes),
        "raw" if !bytes.is_empty() && bytes.len() <= MAX_EXTRACTED_BINARY_BYTES => {
            Ok(bytes.to_vec())
        }
        "raw" => Err(err_msg(format!("invalid raw size: {} bytes", bytes.len()))),
        other => Err(err_msg(format!(
            "unsupported artifact format `{other}` (expected `tar.gz`, `zip`, or `raw`)"
        ))),
    }
}

const ZIP_LFH_SIG: u32 = 0x0403_4b50;
const ZIP_CD_SIG: u32 = 0x0201_4b50;
const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_EOCD_MIN_LEN: usize = 22;
const ZIP_MAX_COMMENT: usize = 65_535;
const ZIP_FLAG_ENCRYPTED: u16 = 0x0001;

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

fn read_le_u16(bytes: &[u8], off: usize) -> CliResult<u16> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| err_msg("zip offset overflow"))?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| err_msg("truncated zip u16 field"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_le_u32(bytes: &[u8], off: usize) -> CliResult<u32> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| err_msg("zip offset overflow"))?;
    let slice = bytes
        .get(off..end)
        .ok_or_else(|| err_msg("truncated zip u32 field"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Extract `arks` or `arks.exe` from a `.zip` archive in pure Rust with strict
/// path-traversal rejection, CRC-32 verification, and a 64 MiB binary size cap.
pub fn extract_binary_from_zip(archive_bytes: &[u8]) -> CliResult<Vec<u8>> {
    if archive_bytes.len() < ZIP_EOCD_MIN_LEN {
        return Err(err_msg(
            "invalid zip archive: missing end of central directory",
        ));
    }
    let min_eocd = archive_bytes
        .len()
        .saturating_sub(ZIP_EOCD_MIN_LEN + ZIP_MAX_COMMENT);
    let max_eocd = archive_bytes.len() - ZIP_EOCD_MIN_LEN;
    let mut eocd_pos = None;
    for pos in (min_eocd..=max_eocd).rev() {
        if read_le_u32(archive_bytes, pos)? == ZIP_EOCD_SIG {
            let comment_len = usize::from(read_le_u16(archive_bytes, pos + 20)?);
            if pos + ZIP_EOCD_MIN_LEN + comment_len == archive_bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos =
        eocd_pos.ok_or_else(|| err_msg("invalid zip archive: missing end of central directory"))?;

    let disk_num = read_le_u16(archive_bytes, eocd_pos + 4)?;
    let cd_disk = read_le_u16(archive_bytes, eocd_pos + 6)?;
    let entries_disk = read_le_u16(archive_bytes, eocd_pos + 8)?;
    let total_entries = read_le_u16(archive_bytes, eocd_pos + 10)?;
    let cd_size_u32 = read_le_u32(archive_bytes, eocd_pos + 12)?;
    let cd_offset_u32 = read_le_u32(archive_bytes, eocd_pos + 16)?;

    if disk_num == 0xFFFF
        || cd_disk == 0xFFFF
        || entries_disk == 0xFFFF
        || total_entries == 0xFFFF
        || cd_size_u32 == 0xFFFF_FFFF
        || cd_offset_u32 == 0xFFFF_FFFF
    {
        return Err(err_msg("unsupported zip64 or multi-disk zip archive"));
    }
    if disk_num != 0 || cd_disk != 0 || entries_disk != total_entries {
        return Err(err_msg("unsupported multi-disk zip archive"));
    }
    if total_entries == 0 {
        return Err(err_msg("zip archive missing `arks` or `arks.exe` binary"));
    }

    let cd_offset = usize::try_from(cd_offset_u32)
        .map_err(|_| err_msg("zip central directory offset overflow"))?;
    let cd_size =
        usize::try_from(cd_size_u32).map_err(|_| err_msg("zip central directory size overflow"))?;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| err_msg("zip central directory bounds overflow"))?;
    if cd_end > eocd_pos {
        return Err(err_msg("invalid zip central directory bounds"));
    }

    let mut cd_pos = cd_offset;
    let mut extracted: Option<Vec<u8>> = None;

    for _ in 0..total_entries {
        let hdr_end = cd_pos
            .checked_add(46)
            .ok_or_else(|| err_msg("zip central directory header overflow"))?;
        if hdr_end > cd_end {
            return Err(err_msg("truncated zip central directory header"));
        }
        if read_le_u32(archive_bytes, cd_pos)? != ZIP_CD_SIG {
            return Err(err_msg("invalid zip central directory header signature"));
        }
        let ver_made_by = read_le_u16(archive_bytes, cd_pos + 4)?;
        let flags = read_le_u16(archive_bytes, cd_pos + 8)?;
        let method = read_le_u16(archive_bytes, cd_pos + 10)?;
        let expected_crc = read_le_u32(archive_bytes, cd_pos + 16)?;
        let comp_size_u32 = read_le_u32(archive_bytes, cd_pos + 20)?;
        let uncomp_size_u32 = read_le_u32(archive_bytes, cd_pos + 24)?;
        let name_len = usize::from(read_le_u16(archive_bytes, cd_pos + 28)?);
        let extra_len = usize::from(read_le_u16(archive_bytes, cd_pos + 30)?);
        let comment_len = usize::from(read_le_u16(archive_bytes, cd_pos + 32)?);
        let ext_attrs = read_le_u32(archive_bytes, cd_pos + 38)?;
        let lh_offset_u32 = read_le_u32(archive_bytes, cd_pos + 42)?;

        let name_start = hdr_end;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| err_msg("zip entry name overflow"))?;
        let next_cd = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| err_msg("zip central directory entry overflow"))?;
        if next_cd > cd_end {
            return Err(err_msg("truncated zip central directory entry"));
        }

        let name = std::str::from_utf8(&archive_bytes[name_start..name_end])
            .map_err(|_| err_msg("non-UTF-8 zip entry name"))?;
        let is_dir = name.ends_with(['/', '\\']);
        let trimmed = name.trim_end_matches(['/', '\\']);
        validate_zip_path(trimmed)?;

        let is_symlink =
            matches!(ver_made_by >> 8, 3 | 19) && ((ext_attrs >> 16) & 0o17_0000) == 0o12_0000;
        if !is_dir && !is_symlink && is_arks_binary_path(trimmed) {
            if extracted.is_some() {
                return Err(err_msg("archive contains multiple `arks` binaries"));
            }
            if (flags & ZIP_FLAG_ENCRYPTED) != 0 {
                return Err(err_msg("encrypted zip entries are unsupported"));
            }
            if comp_size_u32 == 0xFFFF_FFFF
                || uncomp_size_u32 == 0xFFFF_FFFF
                || lh_offset_u32 == 0xFFFF_FFFF
            {
                return Err(err_msg("unsupported zip64 entry"));
            }
            let comp_size = usize::try_from(comp_size_u32)
                .map_err(|_| err_msg("zip compressed size overflow"))?;
            let uncomp_size = usize::try_from(uncomp_size_u32)
                .map_err(|_| err_msg("zip uncompressed size overflow"))?;
            let lh_offset = usize::try_from(lh_offset_u32)
                .map_err(|_| err_msg("zip local header offset overflow"))?;

            if uncomp_size == 0 || uncomp_size > MAX_EXTRACTED_BINARY_BYTES {
                return Err(err_msg(format!("invalid binary size: {uncomp_size} bytes")));
            }

            let lfh_end = lh_offset
                .checked_add(30)
                .ok_or_else(|| err_msg("zip local header overflow"))?;
            if lfh_end > cd_offset {
                return Err(err_msg("truncated zip local file header"));
            }
            if read_le_u32(archive_bytes, lh_offset)? != ZIP_LFH_SIG {
                return Err(err_msg("invalid zip local file header signature"));
            }
            let lfh_flags = read_le_u16(archive_bytes, lh_offset + 6)?;
            let lfh_method = read_le_u16(archive_bytes, lh_offset + 8)?;
            let lfh_crc = read_le_u32(archive_bytes, lh_offset + 14)?;
            let lfh_comp_size = read_le_u32(archive_bytes, lh_offset + 18)?;
            let lfh_uncomp_size = read_le_u32(archive_bytes, lh_offset + 22)?;
            let lfh_name_len = usize::from(read_le_u16(archive_bytes, lh_offset + 26)?);
            let lfh_extra_len = usize::from(read_le_u16(archive_bytes, lh_offset + 28)?);
            let lfh_name_end = lfh_end
                .checked_add(lfh_name_len)
                .ok_or_else(|| err_msg("zip local header name overflow"))?;
            let data_start = lfh_name_end
                .checked_add(lfh_extra_len)
                .ok_or_else(|| err_msg("zip data offset overflow"))?;
            let data_end = data_start
                .checked_add(comp_size)
                .ok_or_else(|| err_msg("zip compressed data overflow"))?;
            if data_end > cd_offset {
                return Err(err_msg(format!("truncated zip entry `{trimmed}`")));
            }
            if (lfh_flags & ZIP_FLAG_ENCRYPTED) != 0 {
                return Err(err_msg("encrypted zip entries are unsupported"));
            }
            if (lfh_flags & 0x0008) != (flags & 0x0008) || lfh_method != method {
                return Err(err_msg(format!(
                    "zip local header mismatch for `{trimmed}`"
                )));
            }
            if archive_bytes[lfh_end..lfh_name_end] != archive_bytes[name_start..name_end] {
                return Err(err_msg(format!(
                    "zip local header name mismatch for `{trimmed}`"
                )));
            }
            if (flags & 0x0008) == 0
                && (lfh_crc != expected_crc
                    || lfh_comp_size != comp_size_u32
                    || lfh_uncomp_size != uncomp_size_u32)
            {
                return Err(err_msg(format!(
                    "zip local header metadata mismatch for `{trimmed}`"
                )));
            }
            let raw = &archive_bytes[data_start..data_end];
            let buf = match method {
                0 => {
                    if comp_size != uncomp_size {
                        return Err(err_msg("stored zip entry size mismatch"));
                    }
                    raw.to_vec()
                }
                8 => {
                    let mut out = Vec::with_capacity(uncomp_size.min(1024 * 1024));
                    DeflateDecoder::new(raw)
                        .take((MAX_EXTRACTED_BINARY_BYTES as u64) + 1)
                        .read_to_end(&mut out)
                        .map_err(|e| err_msg(format!("decompress zip entry: {e}")))?;
                    if out.len() > MAX_EXTRACTED_BINARY_BYTES {
                        return Err(err_msg("decompressed zip entry exceeds safety cap"));
                    }
                    if out.len() != uncomp_size {
                        return Err(err_msg(format!(
                            "zip entry size mismatch: expected {uncomp_size}, got {}",
                            out.len()
                        )));
                    }
                    out
                }
                other => {
                    return Err(err_msg(format!(
                        "unsupported zip compression method {other}"
                    )));
                }
            };
            let actual_crc = crc32_ieee(&buf);
            if actual_crc != expected_crc {
                return Err(err_msg(format!(
                    "zip CRC-32 mismatch for `{trimmed}`: expected {expected_crc:#010x}, got {actual_crc:#010x}"
                )));
            }
            extracted = Some(buf);
        }

        cd_pos = next_cd;
    }

    if cd_pos != cd_end {
        return Err(err_msg("invalid zip central directory size"));
    }

    extracted.ok_or_else(|| err_msg("zip archive missing `arks` or `arks.exe` binary"))
}

/// Extract `arks` or `arks.exe` from a `.tar.gz` archive in pure Rust with strict
/// path-traversal rejection and a 64 MiB binary size cap.
pub fn extract_binary_from_tar_gz(archive_bytes: &[u8]) -> CliResult<Vec<u8>> {
    let mut tar_bytes = Vec::new();
    GzDecoder::new(archive_bytes)
        .take((MAX_DECOMPRESSED_TAR_BYTES as u64) + 1)
        .read_to_end(&mut tar_bytes)
        .map_err(|e| err_msg(format!("decompress tar.gz: {e}")))?;
    if tar_bytes.len() > MAX_DECOMPRESSED_TAR_BYTES {
        return Err(err_msg("decompressed tar.gz exceeds safety cap"));
    }

    let mut pos = 0usize;
    let mut pending_name: Option<String> = None;
    let mut extracted: Option<Vec<u8>> = None;

    while pos < tar_bytes.len() {
        let hdr = tar_bytes
            .get(pos..pos + 512)
            .ok_or_else(|| err_msg("truncated tar header"))?;
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let expected_sum = parse_tar_octal(&hdr[148..156])
            .ok_or_else(|| err_msg("invalid tar header checksum"))?;
        let sum: u64 = hdr
            .iter()
            .enumerate()
            .map(|(i, &b)| u64::from(if (148..156).contains(&i) { b' ' } else { b }))
            .sum();
        if sum != expected_sum {
            return Err(err_msg("tar header checksum mismatch"));
        }

        let size = parse_tar_size(&hdr[124..136])?;
        let typeflag = hdr[156];
        let name = std::str::from_utf8(trim_nul(&hdr[0..100]))
            .map_err(|_| err_msg("non-UTF-8 tar name"))?;
        let prefix = std::str::from_utf8(trim_nul(&hdr[345..500]))
            .map_err(|_| err_msg("non-UTF-8 tar prefix"))?;
        let hdr_path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let full_path = pending_name.take().unwrap_or(hdr_path);

        let data_start = pos
            .checked_add(512)
            .ok_or_else(|| err_msg("tar overflow"))?;
        let data_end = data_start
            .checked_add(size)
            .ok_or_else(|| err_msg("tar size overflow"))?;
        let next_pos = size
            .div_ceil(512)
            .checked_mul(512)
            .and_then(|p| data_start.checked_add(p))
            .ok_or_else(|| err_msg("tar block overflow"))?;
        if next_pos > tar_bytes.len() {
            return Err(err_msg(format!("truncated tar entry `{full_path}`")));
        }
        let data = &tar_bytes[data_start..data_end];

        match typeflag {
            b'L' => {
                if size > 4096 {
                    return Err(err_msg("GNU LongName exceeds 4096 byte cap"));
                }
                let ln = std::str::from_utf8(trim_nul(data))
                    .map_err(|_| err_msg("non-UTF-8 GNU LongName"))?;
                pending_name = Some(ln.to_string());
            }
            b'x' => {
                if size > 65_536 {
                    return Err(err_msg("PAX extended header exceeds 64 KiB cap"));
                }
                if let Some(p) = parse_pax_path(data) {
                    pending_name = Some(p);
                }
            }
            b'g' => {}
            _ => {
                validate_tar_path(&full_path)?;
                if matches!(typeflag, b'1' | b'2') {
                    let link = std::str::from_utf8(trim_nul(&hdr[157..257]))
                        .map_err(|_| err_msg("non-UTF-8 tar link target"))?;
                    if !link.is_empty() {
                        validate_tar_path(link)?;
                    }
                }
                if matches!(typeflag, b'0' | b'\0') && is_arks_binary_path(&full_path) {
                    if extracted.is_some() {
                        return Err(err_msg("archive contains multiple `arks` binaries"));
                    }
                    if size == 0 || size > MAX_EXTRACTED_BINARY_BYTES {
                        return Err(err_msg(format!("invalid binary size: {size} bytes")));
                    }
                    extracted = Some(data.to_vec());
                }
            }
        }
        pos = next_pos;
    }
    extracted.ok_or_else(|| err_msg("tar.gz archive missing `arks` or `arks.exe` binary"))
}

fn trim_nul(field: &[u8]) -> &[u8] {
    &field[..field.iter().position(|&b| b == 0).unwrap_or(field.len())]
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(trim_nul(field)).ok()?.trim();
    if text.is_empty() {
        Some(0)
    } else {
        u64::from_str_radix(text, 8).ok()
    }
}

fn parse_tar_size(field: &[u8]) -> CliResult<usize> {
    let val: u128 = if field.first().is_some_and(|&b| (b & 0x80) != 0) {
        field[1..]
            .iter()
            .fold(u128::from(field[0] & 0x7f), |acc, &b| {
                (acc << 8) | u128::from(b)
            })
    } else {
        u128::from(parse_tar_octal(field).ok_or_else(|| err_msg("invalid tar entry size"))?)
    };
    usize::try_from(val).map_err(|_| err_msg("tar entry size overflow"))
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let mut cur = std::str::from_utf8(data).ok()?;
    while !cur.is_empty() {
        let sp = cur.find(' ')?;
        let len: usize = cur[..sp].parse().ok()?;
        if len == 0 || len > cur.len() {
            break;
        }
        if let Some(val) = cur[sp + 1..len].strip_prefix("path=") {
            return Some(val.trim_end_matches('\n').to_string());
        }
        cur = &cur[len..];
    }
    None
}

fn is_unsafe_archive_path(path: &str) -> bool {
    let b = path.as_bytes();
    path.is_empty()
        || path.contains('\0')
        || path.starts_with(['/', '\\'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || path.split(['/', '\\']).any(|s| s == "..")
}

fn validate_tar_path(path: &str) -> CliResult<()> {
    if is_unsafe_archive_path(path) {
        return Err(err_msg(format!("rejected unsafe tar entry path `{path}`")));
    }
    Ok(())
}

fn validate_zip_path(path: &str) -> CliResult<()> {
    if is_unsafe_archive_path(path) {
        return Err(err_msg(format!("rejected unsafe zip entry path `{path}`")));
    }
    Ok(())
}

fn is_arks_binary_path(path: &str) -> bool {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    !parts.is_empty()
        && parts.len() <= 3
        && matches!(parts.last().copied(), Some("arks" | "arks.exe"))
}

fn is_stale_update_backup_name(name: &str, current_pid: u32) -> bool {
    let Some(rest) = name.strip_prefix(".arks-update.") else {
        return false;
    };
    let Some((pid_str, suffix)) = rest.split_once(".bak") else {
        return false;
    };
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(pid) = pid_str.parse::<u32>() else {
        return false;
    };
    if pid == current_pid {
        return false;
    }
    suffix.is_empty()
        || (suffix.starts_with('.') && suffix.len() > 1 && !suffix[1..].contains(['.', '/', '\\']))
}

fn cleanup_stale_update_backups(install_path: &Path) {
    let dir = install_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let current_pid = std::process::id();
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !is_stale_update_backup_name(name_str, current_pid) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn sibling_temp_paths(install_path: &Path) -> CliResult<(PathBuf, PathBuf)> {
    let dir = install_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !dir.is_dir() {
        return Err(err_msg(format!(
            "install directory does not exist: `{}`",
            dir.display()
        )));
    }
    let pid = std::process::id();
    #[cfg(windows)]
    let (staged, backup) = {
        let ext = install_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("exe");
        (
            format!(".arks-update.{pid}.staged.{ext}"),
            format!(".arks-update.{pid}.bak.{ext}"),
        )
    };
    #[cfg(not(windows))]
    let (staged, backup) = (
        format!(".arks-update.{pid}.staged"),
        format!(".arks-update.{pid}.bak"),
    );
    Ok((dir.join(staged), dir.join(backup)))
}

fn probe_arks_binary(path: &Path) -> Result<String, String> {
    let out = Command::new(path)
        .arg("--version")
        .env("ARKS_PERSONALITY", "arks")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("execute health probe `{}`: {e}", path.display()))?;
    if !out.status.success() {
        return Err(format!(
            "health probe exited {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stdout.to_ascii_lowercase().contains("arks") {
        return Err(format!("health probe did not identify arks: `{stdout}`"));
    }
    Ok(stdout)
}

fn rollback_backup(backup_path: &Path, install_path: &Path) -> std::io::Result<()> {
    match fs::rename(backup_path, install_path) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            #[cfg(windows)]
            {
                let _ = fs::remove_file(install_path);
                fs::rename(backup_path, install_path).map_err(|_| first_err)
            }
            #[cfg(not(windows))]
            {
                Err(first_err)
            }
        }
    }
}

fn atomic_install_with_probe_and_rollback(
    install_path: &Path,
    binary_bytes: &[u8],
) -> CliResult<String> {
    let (staged, backup) = sibling_temp_paths(install_path)?;
    cleanup_stale_update_backups(install_path);
    let _ = fs::remove_file(&staged);
    let _ = fs::remove_file(&backup);

    let write_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staged)
        .and_then(|mut f| {
            f.write_all(binary_bytes)?;
            f.sync_all()
        });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&staged);
        return Err(err_msg(format!("write staged binary: {err}")));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if let Err(err) = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)) {
            let _ = fs::remove_file(&staged);
            return Err(err_msg(format!("chmod 0755 staged binary: {err}")));
        }
    }
    if let Err(err) = probe_arks_binary(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(err_msg(format!(
            "pre-swap health probe failed (original untouched): {err}"
        )));
    }

    let had_existing = install_path.exists();
    if had_existing && let Err(err) = fs::rename(install_path, &backup) {
        let _ = fs::remove_file(&staged);
        return Err(err_msg(format!("backup existing binary: {err}")));
    }
    if let Err(err) = fs::rename(&staged, install_path) {
        if had_existing {
            let _ = rollback_backup(&backup, install_path);
        }
        let _ = fs::remove_file(&staged);
        return Err(err_msg(format!("replace binary: {err}")));
    }
    let _ = arks_kinetic::sync_parent_dir(install_path);

    let forced_fail = non_empty_env("ARKS_UPDATE_FORCE_POST_PROBE_FAIL")
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));
    let post_probe = if forced_fail {
        Err("forced post-swap probe failure via ARKS_UPDATE_FORCE_POST_PROBE_FAIL".into())
    } else {
        probe_arks_binary(install_path)
    };
    match post_probe {
        Ok(banner) => {
            if had_existing {
                let _ = fs::remove_file(&backup);
            }
            Ok(banner)
        }
        Err(err) => {
            let _ = fs::remove_file(&staged);
            if had_existing {
                match rollback_backup(&backup, install_path) {
                    Ok(()) => {
                        let _ = arks_kinetic::sync_parent_dir(install_path);
                        Err(err_msg(format!(
                            "post-swap health probe failed ({err}); automatic rollback restored `{}`",
                            install_path.display()
                        )))
                    }
                    Err(rb) => Err(err_msg(format!(
                        "post-swap probe failed ({err}) and rollback failed ({rb}); backup at `{}`",
                        backup.display()
                    ))),
                }
            } else {
                let _ = fs::remove_file(install_path);
                Err(err_msg(format!(
                    "post-swap health probe failed ({err}); removed staged binary"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_glibc_url_tar_and_args_checks() {
        let mut arts = BTreeMap::new();
        for (k, f) in [
            ("x86_64-unknown-linux-gnu", "arks-gnu.tar.gz"),
            ("x86_64-unknown-linux-musl", "arks-musl.tar.gz"),
        ] {
            arts.insert(
                k.into(),
                ArtifactEntry {
                    url: format!("https://example.invalid/{f}"),
                    filename: f.into(),
                    format: "tar.gz".into(),
                },
            );
        }
        assert_eq!(
            resolve_target_with_glibc_fallback(
                "x86_64-unknown-linux-gnu",
                Some((2, 17)),
                Some((2, 28)),
                &arts
            )
            .expect("musl fallback"),
            ("x86_64-unknown-linux-musl".into(), true)
        );
        assert_eq!(
            parse_glibc_from_maps_text("7f-80 r-xp 0 0:0 1 /lib/x86_64-linux-gnu/libc-2.31.so\n"),
            Some((2, 31))
        );
        assert_eq!(
            find_mapped_libc_so_path("7f-80 r-xp 0 0:0 1 /lib/x86_64-linux-gnu/libc.so.6\n"),
            Some("/lib/x86_64-linux-gnu/libc.so.6")
        );
        assert_eq!(
            parse_glibc_from_libc_banner(
                b"\x00GNU C Library (GLIBC) stable release version 2.39.\n"
            ),
            Some((2, 39))
        );
        assert!(validate_update_url("https://github.com/modootoday/arks/releases/latest").is_ok());
        assert!(validate_update_url("http://127.0.0.1:8080/m").is_ok());
        assert!(validate_update_url("http://[::1]:8080/m").is_ok());
        assert!(validate_update_url("http://localhost:8080/m").is_ok());
        assert!(validate_update_url("http://example.invalid/m").is_err());
        assert!(validate_update_url("file:///etc/passwd").is_err());
        assert!(validate_tar_path("../arks").is_err());
        assert!(validate_tar_path("/usr/bin/arks").is_err());
        assert!(validate_tar_path("arks-1.4.0/arks").is_ok());
        let p = parse_update_args(&["--check".into(), "--version=1.4.0".into(), "-yf".into()])
            .expect("args");
        assert!(p.check && p.yes && p.force);
        assert!(parse_update_args(&["--bogus".into()]).is_err());
        assert!(parse_update_args(&["extra".into()]).is_err());
    }

    struct TestZipSpec<'a> {
        name: &'a str,
        data: &'a [u8],
        method: u16,
        flags: u16,
        crc_override: Option<u32>,
        uncomp_size_override: Option<u32>,
        data_descriptor: bool,
        external_attrs: u32,
        ver_made_by: u16,
    }

    impl<'a> TestZipSpec<'a> {
        fn stored(name: &'a str, data: &'a [u8]) -> Self {
            Self {
                name,
                data,
                method: 0,
                flags: 0,
                crc_override: None,
                uncomp_size_override: None,
                data_descriptor: false,
                external_attrs: 0,
                ver_made_by: 0x0314,
            }
        }
    }

    fn build_test_zip(entries: &[TestZipSpec<'_>]) -> Vec<u8> {
        use flate2::{Compression, write::DeflateEncoder};
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for e in entries {
            let compressed = match e.method {
                0 => e.data.to_vec(),
                8 => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(e.data).unwrap();
                    enc.finish().unwrap()
                }
                _ => e.data.to_vec(),
            };
            let crc = e.crc_override.unwrap_or_else(|| crc32_ieee(e.data));
            let comp_len = u32::try_from(compressed.len()).unwrap();
            let uncomp_len = e
                .uncomp_size_override
                .unwrap_or_else(|| u32::try_from(e.data.len()).unwrap());
            let name_bytes = e.name.as_bytes();
            let name_len = u16::try_from(name_bytes.len()).unwrap();
            let flags = if e.data_descriptor {
                e.flags | 0x0008
            } else {
                e.flags
            };
            let lfh_offset = u32::try_from(out.len()).unwrap();

            out.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&e.method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(if e.data_descriptor { 0 } else { crc }).to_le_bytes());
            out.extend_from_slice(&(if e.data_descriptor { 0 } else { comp_len }).to_le_bytes());
            out.extend_from_slice(&(if e.data_descriptor { 0 } else { uncomp_len }).to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&compressed);
            if e.data_descriptor {
                out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
                out.extend_from_slice(&comp_len.to_le_bytes());
                out.extend_from_slice(&uncomp_len.to_le_bytes());
            }

            cd.extend_from_slice(&ZIP_CD_SIG.to_le_bytes());
            cd.extend_from_slice(&e.ver_made_by.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&e.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&e.external_attrs.to_le_bytes());
            cd.extend_from_slice(&lfh_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = u32::try_from(out.len()).unwrap();
        let cd_size = u32::try_from(cd.len()).unwrap();
        let count = u16::try_from(entries.len()).unwrap();
        out.extend_from_slice(&cd);

        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn unit_zip_extraction_stored_deflate_and_guards() {
        let exe_payload = b"MZ-fake-arks-exe-payload-0123456789";

        // 1. Stored (`method=0`) with companion docs.
        let z_stored = build_test_zip(&[
            TestZipSpec::stored("arks-x86_64-pc-windows-msvc/", b""),
            TestZipSpec::stored("arks-x86_64-pc-windows-msvc/README.md", b"readme"),
            TestZipSpec::stored("arks-x86_64-pc-windows-msvc/arks.exe", exe_payload),
        ]);
        assert_eq!(
            extract_artifact_binary("zip", &z_stored).unwrap(),
            exe_payload
        );

        // 2. Deflate (`method=8`) + bit-3 Data Descriptor.
        let mut def_spec =
            TestZipSpec::stored("arks-aarch64-pc-windows-msvc/arks.exe", exe_payload);
        def_spec.method = 8;
        def_spec.data_descriptor = true;
        let z_deflate = build_test_zip(&[def_spec]);
        assert_eq!(
            extract_artifact_binary("zip", &z_deflate).unwrap(),
            exe_payload
        );

        // 3. Backslash entry name.
        let z_backslash = build_test_zip(&[TestZipSpec::stored(
            r"arks-x86_64-pc-windows-msvc\arks.exe",
            exe_payload,
        )]);
        assert_eq!(
            extract_artifact_binary("zip", &z_backslash).unwrap(),
            exe_payload
        );

        // 4. Zip-slip traversal rejected even on non-binary side entries.
        for bad_name in [
            "../evil.txt",
            r"a\..\..\evil.exe",
            "/etc/passwd",
            "C:evil.exe",
        ] {
            let z_bad = build_test_zip(&[
                TestZipSpec::stored(bad_name, b"x"),
                TestZipSpec::stored("arks.exe", exe_payload),
            ]);
            let err = extract_artifact_binary("zip", &z_bad).unwrap_err();
            assert!(
                err.to_string().contains("unsafe zip entry path"),
                "expected unsafe zip entry path for {bad_name}, got: {err}"
            );
        }

        // 5. CRC-32 mismatch rejected.
        let mut bad_crc = TestZipSpec::stored("arks.exe", exe_payload);
        bad_crc.crc_override = Some(0xDEAD_BEEF);
        let z_crc = build_test_zip(&[bad_crc]);
        assert!(
            extract_artifact_binary("zip", &z_crc)
                .unwrap_err()
                .to_string()
                .contains("CRC-32 mismatch")
        );

        // 6. Encrypted entry rejected.
        let mut enc_spec = TestZipSpec::stored("arks.exe", exe_payload);
        enc_spec.flags = ZIP_FLAG_ENCRYPTED;
        let z_enc = build_test_zip(&[enc_spec]);
        assert!(
            extract_artifact_binary("zip", &z_enc)
                .unwrap_err()
                .to_string()
                .contains("encrypted")
        );

        // 7. Unsupported compression method rejected.
        let mut bad_method = TestZipSpec::stored("arks.exe", exe_payload);
        bad_method.method = 99;
        let z_method = build_test_zip(&[bad_method]);
        assert!(
            extract_artifact_binary("zip", &z_method)
                .unwrap_err()
                .to_string()
                .contains("unsupported zip compression method")
        );

        // 8. Zip64 sentinel in EOCD rejected.
        let mut z_zip64 = z_stored;
        let eocd_off = z_zip64.len() - ZIP_EOCD_MIN_LEN;
        z_zip64[eocd_off + 10..eocd_off + 12].copy_from_slice(&0xFFFFu16.to_le_bytes());
        assert!(
            extract_artifact_binary("zip", &z_zip64)
                .unwrap_err()
                .to_string()
                .contains("zip64")
        );

        // 9. Multiple binaries rejected.
        let z_multi = build_test_zip(&[
            TestZipSpec::stored("a/arks.exe", exe_payload),
            TestZipSpec::stored("b/arks.exe", exe_payload),
        ]);
        assert!(
            extract_artifact_binary("zip", &z_multi)
                .unwrap_err()
                .to_string()
                .contains("multiple")
        );

        // 10. Missing binary rejected (including UNIX=3 & macOS=19 symlinks named arks).
        let mut sym_spec = TestZipSpec::stored("arks", b"other");
        sym_spec.external_attrs = 0o12_0000 << 16;
        let mut mac_sym = TestZipSpec::stored("arks.exe", b"../real_arks");
        mac_sym.ver_made_by = (19 << 8) | 20;
        mac_sym.external_attrs = 0o12_0000 << 16;
        let z_missing =
            build_test_zip(&[TestZipSpec::stored("README.md", b"hi"), sym_spec, mac_sym]);
        assert!(
            extract_artifact_binary("zip", &z_missing)
                .unwrap_err()
                .to_string()
                .contains("missing")
        );

        // 11. LFH vs CD consistency checks (metadata mismatch without bit 3, name mismatch, LFH flags/method).
        let mut z_lfh_size = build_test_zip(&[TestZipSpec::stored("arks.exe", exe_payload)]);
        z_lfh_size[18..22].copy_from_slice(&1u32.to_le_bytes());
        z_lfh_size[22..26].copy_from_slice(&1u32.to_le_bytes());
        assert!(
            extract_artifact_binary("zip", &z_lfh_size)
                .unwrap_err()
                .to_string()
                .contains("local header metadata mismatch")
        );
        let mut z_lfh_name = build_test_zip(&[TestZipSpec::stored("arks.exe", exe_payload)]);
        z_lfh_name[30..38].copy_from_slice(b"decoy.tx");
        assert!(
            extract_artifact_binary("zip", &z_lfh_name)
                .unwrap_err()
                .to_string()
                .contains("local header name mismatch")
        );
        let mut z_lfh_enc = build_test_zip(&[TestZipSpec::stored("arks.exe", exe_payload)]);
        z_lfh_enc[6..8].copy_from_slice(&ZIP_FLAG_ENCRYPTED.to_le_bytes());
        assert!(
            extract_artifact_binary("zip", &z_lfh_enc)
                .unwrap_err()
                .to_string()
                .contains("encrypted")
        );

        // 12. Zip-bomb exceeding MAX_EXTRACTED_BINARY_BYTES rejected via bounded DeflateDecoder.
        let bomb_raw = vec![0u8; MAX_EXTRACTED_BINARY_BYTES + 1024];
        let mut bomb_spec = TestZipSpec::stored("arks.exe", &bomb_raw);
        bomb_spec.method = 8;
        // Claim valid-looking uncompressed size within cap to verify actual stream cap!
        bomb_spec.uncomp_size_override = Some(1024);
        let z_bomb = build_test_zip(&[bomb_spec]);
        assert!(
            extract_artifact_binary("zip", &z_bomb)
                .unwrap_err()
                .to_string()
                .contains("exceeds safety cap")
        );
    }

    #[test]
    fn unit_stale_bak_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let cur_pid = std::process::id();
        let other_pid = cur_pid.wrapping_add(1).max(1);

        let stale_plain = dir.path().join(format!(".arks-update.{other_pid}.bak"));
        let stale_exe = dir.path().join(format!(".arks-update.{other_pid}.bak.exe"));
        let cur_bak = dir.path().join(format!(".arks-update.{cur_pid}.bak.exe"));
        let cur_staged = dir
            .path()
            .join(format!(".arks-update.{cur_pid}.staged.exe"));
        let keep_bak = dir.path().join("keep.bak");
        let target_exe = dir.path().join("arks.exe");

        for p in [
            &stale_plain,
            &stale_exe,
            &cur_bak,
            &cur_staged,
            &keep_bak,
            &target_exe,
        ] {
            fs::write(p, b"test").unwrap();
        }

        cleanup_stale_update_backups(&target_exe);

        assert!(!stale_plain.exists());
        assert!(!stale_exe.exists());
        assert!(cur_bak.exists());
        assert!(cur_staged.exists());
        assert!(keep_bak.exists());
        assert!(target_exe.exists());

        assert!(is_stale_update_backup_name(
            ".arks-update.42.bak",
            cur_pid + 42
        ));
        assert!(is_stale_update_backup_name(
            ".arks-update.42.bak.exe",
            cur_pid + 42
        ));
        assert!(!is_stale_update_backup_name(".arks-update.abc.bak", 1));
        assert!(!is_stale_update_backup_name(".arks-update..bak", 1));
        assert!(!is_stale_update_backup_name(
            ".arks-update.42.bak.exe.tmp",
            1
        ));
        assert!(!is_stale_update_backup_name(
            &format!(".arks-update.{cur_pid}.bak.exe"),
            cur_pid
        ));
    }

    #[test]
    fn embedded_release_verify_keys_parse_two_key_rotation_pair() {
        let keys = resolve_trusted_keys(Some(EMBEDDED_RELEASE_VERIFY_KEY_HEX))
            .expect("embedded release Ed25519 verifying keys must parse");
        assert_eq!(keys.len(), 2);
        let ids: Vec<String> = keys.iter().map(ed25519_key_id).collect();
        assert_eq!(ids, vec!["15dd4ecaa5c8f2b7", "7d2ab1d8ec83ce97"]);
    }
}
