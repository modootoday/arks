//! G70 Cryptographically Verified Self-Updater (`arks update`) CLI E2E Suite.
//!
//! Verifies all G70 acceptance requirements against a real loopback HTTP mock
//! release server with Ed25519 DSSE / Sigstore v0.3 provenance:
//! 1. `git` personality rejects `update` with exit `1` (stock-Git parity).
//! 2. Happy-path `--check --json` and full `--yes --json` install from `.tar.gz`
//!    with Sigstore bundle v0.3 + `SHA256SUMS` verification and zero temp debris.
//! 3. Fail-closed tamper rejection: corrupted artifact SHA-256, tampered
//!    `SHA256SUMS`, untrusted Ed25519 key, tar path-traversal (`../`), and
//!    non-loopback `http://` URL refusal.
//! 4. Automatic Linux glibc-to-musl fallback (`ARKS_HOST_GLIBC_VERSION=2.17`
//!    against `min_glibc: "2.28"`).
//! 5. Pre-swap health probe failure AND forced post-swap probe failure with
//!    verified automatic atomic rollback restoring the original binary.
//! 6. Downgrade refusal (overridable with `--allow-downgrade`) and up-to-date
//!    idempotency (overridable with `--force`).

#![forbid(unsafe_code)]

use arks_hash::{ObjectFormat, hash_container_bytes};
use arks_kinetic::dsse::{
    DsseEnvelope, DsseSignature, IN_TOTO_PAYLOAD_TYPE, IN_TOTO_STATEMENT_TYPE,
    SIGSTORE_BUNDLE_MEDIA_TYPE, SigstoreBundle, dsse_pae, ed25519_key_id,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64_STD;
use ed25519_dalek::{Signer as _, SigningKey};
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

fn arks_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_arks"))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(64);
    for b in hash_container_bytes(ObjectFormat::Sha256, bytes).as_bytes() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn signing_key_from_seed(byte: u8) -> SigningKey {
    SigningKey::from_bytes(&[byte; 32])
}

/// Build a tiny cross-OS executable probe script outputting `arks <label>`.
fn probe_script_bytes(label: &str) -> Vec<u8> {
    #[cfg(windows)]
    {
        format!("@echo off\r\necho arks {label}\r\n").into_bytes()
    }
    #[cfg(not(windows))]
    {
        format!("#!/bin/sh\necho \"arks {label}\"\n").into_bytes()
    }
}

/// Build a broken executable script that always exits non-zero.
fn broken_script_bytes() -> Vec<u8> {
    #[cfg(windows)]
    {
        b"@echo off\r\nexit /b 42\r\n".to_vec()
    }
    #[cfg(not(windows))]
    {
        b"#!/bin/sh\nexit 42\n".to_vec()
    }
}

fn installed_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "arks.cmd"
    }
    #[cfg(not(windows))]
    {
        "arks"
    }
}

fn tar_binary_entry_path() -> &'static str {
    #[cfg(windows)]
    {
        "arks-release/arks.exe"
    }
    #[cfg(not(windows))]
    {
        "arks-release/arks"
    }
}

fn write_executable(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("write executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod 755");
    }
}

fn run_installed_version(path: &Path) -> String {
    let out = Command::new(path)
        .arg("--version")
        .output()
        .expect("run installed binary");
    assert!(
        out.status.success(),
        "installed binary failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Construct a deterministic USTAR `.tar.gz` archive in pure Rust.
fn make_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Vec::new();
    for (name, data) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        assert!(nb.len() <= 100, "test tar name too long");
        hdr[..nb.len()].copy_from_slice(nb);
        hdr[100..108].copy_from_slice(b"0000755\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(size_oct.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u64 = hdr.iter().map(|&b| u64::from(b)).sum();
        let sum_oct = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(sum_oct.as_bytes());
        tar.extend_from_slice(&hdr);
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat_n(0u8, pad));
    }
    tar.extend(std::iter::repeat_n(0u8, 1024));
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&tar).expect("gzip write");
    gz.finish().expect("gzip finish")
}

/// Sign `SHA256SUMS` bytes with Ed25519 as either a Sigstore v0.3 bundle or raw DSSE envelope.
fn sign_sha256sums_attestation(
    key: &SigningKey,
    sha256sums_bytes: &[u8],
    as_sigstore_bundle: bool,
) -> Vec<u8> {
    let stmt = json!({
        "_type": IN_TOTO_STATEMENT_TYPE,
        "subject": [
            {
                "name": "SHA256SUMS",
                "digest": { "sha256": sha256_hex(sha256sums_bytes) }
            }
        ],
        "predicateType": "https://slsa.dev/provenance/v1",
        "predicate": { "buildType": "arks-release-test/v1" }
    });
    let payload_bytes = serde_json::to_vec(&stmt).expect("serialize stmt");
    let pae = dsse_pae(IN_TOTO_PAYLOAD_TYPE, &payload_bytes);
    let sig = key.sign(&pae);
    let kid = ed25519_key_id(&key.verifying_key());
    let envelope = DsseEnvelope {
        payload_type: IN_TOTO_PAYLOAD_TYPE.to_string(),
        payload: B64_STD.encode(&payload_bytes),
        signatures: vec![DsseSignature {
            keyid: kid.clone(),
            sig: B64_STD.encode(sig.to_bytes()),
        }],
    };
    if as_sigstore_bundle {
        let bundle = SigstoreBundle {
            media_type: SIGSTORE_BUNDLE_MEDIA_TYPE.to_string(),
            verification_material: json!({
                "publicKey": { "hint": kid }
            }),
            dsse_envelope: envelope,
        };
        serde_json::to_vec(&bundle).expect("serialize bundle")
    } else {
        serde_json::to_vec(&envelope).expect("serialize envelope")
    }
}

struct MockReleaseServer {
    base_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockReleaseServer {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

impl Drop for MockReleaseServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run_arks_update(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.env("ARKS_PERSONALITY", "arks")
        .env_remove("ARKS_UPDATE_VERIFY_KEY")
        .env_remove("ARKS_UPDATE_MANIFEST_URL")
        .env_remove("ARKS_HOST_GLIBC_VERSION")
        .env_remove("ARKS_UPDATE_FORCE_POST_PROBE_FAIL");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.arg("update").args(args).output().expect("spawn arks")
}

fn assert_no_temp_artifacts(dir: &Path) {
    let leftovers: Vec<String> = fs::read_dir(dir)
        .expect("read install dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with(".arks-update."))
        .collect();
    assert!(
        leftovers.is_empty(),
        "leftover updater temp/backup files found: {leftovers:?}"
    );
}

fn build_standard_release(
    key: &SigningKey,
    base_url: &str,
    version: &str,
    target: &str,
    archive_bytes: Vec<u8>,
    as_sigstore_bundle: bool,
) -> BTreeMap<String, Vec<u8>> {
    let filename = format!("arks-{version}-{target}.tar.gz");
    let sums = format!("{}  {filename}\n", sha256_hex(&archive_bytes)).into_bytes();
    let att = sign_sha256sums_attestation(key, &sums, as_sigstore_bundle);
    let manifest = json!({
        "version": version,
        "sha256sums_url": format!("{base_url}/SHA256SUMS"),
        "attestation_url": format!("{base_url}/attestation.json"),
        "artifacts": {
            target: {
                "url": format!("{base_url}/{filename}"),
                "filename": filename,
                "format": "tar.gz"
            }
        }
    });
    let mut routes = BTreeMap::new();
    routes.insert(
        "/manifest.json".into(),
        serde_json::to_vec(&manifest).expect("manifest json"),
    );
    routes.insert("/SHA256SUMS".into(), sums);
    routes.insert("/attestation.json".into(), att);
    routes.insert(format!("/{filename}"), archive_bytes);
    routes
}

#[test]
fn git_personality_rejects_update_with_exit_1() {
    for sub in [&["update", "--check"][..], &["update", "--help"][..]] {
        let out = Command::new(arks_bin())
            .env("ARKS_PERSONALITY", "git")
            .args(sub)
            .output()
            .expect("spawn git-personality arks");
        assert_eq!(
            out.status.code(),
            Some(1),
            "git personality must reject `update` with exit 1; stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn arks_update_check_and_install_happy_path_tar_gz() {
    let tmp = TempDir::new().expect("tempdir");
    let install_path = tmp.path().join(installed_binary_name());
    write_executable(&install_path, &probe_script_bytes("1.3.0-old"));

    let key = signing_key_from_seed(0x42);
    let key_hex = hex_encode(&key.verifying_key().to_bytes());
    let target = "x86_64-unknown-linux-gnu";

    let srv = start_release_server(|base_url| {
        build_standard_release(
            &key,
            base_url,
            "9.9.9",
            target,
            make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-new"))]),
            true,
        )
    });

    // 1. `--check --json` verifies signature + SHA256SUMS without mutating install_path.
    let check_out = run_arks_update(
        &[
            "--check",
            "--json",
            "--feed-url",
            &srv.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(
        check_out.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_json: Value = serde_json::from_slice(&check_out.stdout).expect("parse check JSON");
    assert_eq!(check_json["ok"], true);
    assert_eq!(check_json["action"], "check");
    assert_eq!(check_json["update_available"], true);
    assert_eq!(check_json["version"], "9.9.9");
    assert_eq!(check_json["glibc_fallback"], false);
    assert!(
        !check_json["verified_key_id"]
            .as_str()
            .unwrap_or("")
            .is_empty()
    );
    assert_eq!(run_installed_version(&install_path), "arks 1.3.0-old");

    // 2. Full install with `--yes --json` atomically swaps binary and passes health probe.
    let upd_out = run_arks_update(
        &[
            "--yes",
            "--json",
            "--feed-url",
            &srv.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(
        upd_out.status.success(),
        "update failed: {}",
        String::from_utf8_lossy(&upd_out.stderr)
    );
    let upd_json: Value = serde_json::from_slice(&upd_out.stdout).expect("parse update JSON");
    assert_eq!(upd_json["ok"], true);
    assert_eq!(upd_json["action"], "updated");
    assert_eq!(upd_json["probe_version"], "arks 9.9.9-new");
    assert_eq!(run_installed_version(&install_path), "arks 9.9.9-new");
    assert_no_temp_artifacts(tmp.path());
}

fn start_release_server(
    build: impl FnOnce(&str) -> BTreeMap<String, Vec<u8>>,
) -> MockReleaseServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let routes = Arc::new(build(&base_url));
    listener
        .set_nonblocking(true)
        .expect("set nonblocking listener");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (status, body) = match routes.get(path) {
                        Some(b) => ("200 OK", b.as_slice()),
                        None => ("404 Not Found", b"not found".as_slice()),
                    };
                    let hdr = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(body);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    MockReleaseServer {
        base_url,
        stop,
        handle: Some(handle),
    }
}

#[test]
fn arks_update_rejects_tampered_checksum_signature_traversal_and_http_url() {
    let tmp = TempDir::new().expect("tempdir");
    let install_path = tmp.path().join(installed_binary_name());
    let original_bytes = probe_script_bytes("1.3.0-orig");
    write_executable(&install_path, &original_bytes);

    let key = signing_key_from_seed(0x55);
    let wrong_key = signing_key_from_seed(0x99);
    let key_hex = hex_encode(&key.verifying_key().to_bytes());
    let wrong_key_hex = hex_encode(&wrong_key.verifying_key().to_bytes());
    let target = "x86_64-unknown-linux-gnu";

    // Case 1: Tampered artifact bytes after valid DSSE + SHA256SUMS.
    let srv_tampered_bin = start_release_server(|base_url| {
        let good = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-good"))]);
        let mut r = build_standard_release(&key, base_url, "9.9.9", target, good, false);
        let filename = format!("/arks-9.9.9-{target}.tar.gz");
        r.insert(filename, b"tampered-bytes".to_vec());
        r
    });
    let out1 = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_tampered_bin.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(!out1.status.success(), "tampered artifact must fail");
    assert!(
        String::from_utf8_lossy(&out1.stderr).contains("SHA-256 mismatch"),
        "expected SHA-256 mismatch, got: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert_eq!(fs::read(&install_path).expect("read"), original_bytes);

    // Case 2: Untrusted verifying key (DSSE signature rejection).
    let srv_valid = start_release_server(|base_url| {
        let good = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-good"))]);
        build_standard_release(&key, base_url, "9.9.9", target, good, false)
    });
    let out2 = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_valid.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &wrong_key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(!out2.status.success(), "wrong Ed25519 key must fail");
    assert!(
        String::from_utf8_lossy(&out2.stderr)
            .contains("DSSE Ed25519 signature verification failed"),
        "expected DSSE verification failure, got: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // Case 3: Tampered SHA256SUMS bytes relative to DSSE subject digest.
    let srv_tampered_sums = start_release_server(|base_url| {
        let good = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-good"))]);
        let mut r = build_standard_release(&key, base_url, "9.9.9", target, good, true);
        let mut altered = r["/SHA256SUMS"].clone();
        altered.extend_from_slice(b"# tampered\n");
        r.insert("/SHA256SUMS".into(), altered);
        r
    });
    let out3 = run_arks_update(
        &[
            "--check",
            "--feed-url",
            &srv_tampered_sums.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
        ],
        &[],
    );
    assert!(!out3.status.success(), "tampered SHA256SUMS must fail");
    assert!(
        String::from_utf8_lossy(&out3.stderr).contains("digest mismatch"),
        "expected DSSE digest mismatch, got: {}",
        String::from_utf8_lossy(&out3.stderr)
    );

    // Case 4: Tar path-traversal (`../escape`) rejected even when cryptographically signed.
    let srv_traversal = start_release_server(|base_url| {
        let evil = make_tar_gz(&[
            ("../escape", b"evil"),
            (tar_binary_entry_path(), &probe_script_bytes("9.9.9-evil")),
        ]);
        build_standard_release(&key, base_url, "9.9.9", target, evil, false)
    });
    let out4 = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_traversal.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(!out4.status.success(), "tar traversal must fail");
    assert!(
        String::from_utf8_lossy(&out4.stderr).contains("unsafe tar entry path"),
        "expected unsafe tar entry path, got: {}",
        String::from_utf8_lossy(&out4.stderr)
    );

    // Case 5: Insecure non-loopback `http://` URL refused fail-closed.
    let out5 = run_arks_update(
        &[
            "--check",
            "--feed-url",
            "http://example.invalid/manifest.json",
            "--verify-key",
            &key_hex,
        ],
        &[],
    );
    assert!(!out5.status.success(), "non-loopback http must fail");
    assert!(
        String::from_utf8_lossy(&out5.stderr).contains("refusing insecure non-loopback"),
        "expected insecure URL refusal, got: {}",
        String::from_utf8_lossy(&out5.stderr)
    );
    assert_eq!(fs::read(&install_path).expect("read"), original_bytes);
    assert_no_temp_artifacts(tmp.path());
}

#[test]
fn arks_update_glibc_to_musl_automatic_fallback() {
    let tmp = TempDir::new().expect("tempdir");
    let install_path = tmp.path().join(installed_binary_name());
    write_executable(&install_path, &probe_script_bytes("1.3.0-old"));

    let key = signing_key_from_seed(0x71);
    let key_hex = hex_encode(&key.verifying_key().to_bytes());

    let srv = start_release_server(|base_url| {
        let gnu_arc = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-gnu"))]);
        let musl_arc = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-musl"))]);
        let gnu_file = "arks-9.9.9-x86_64-unknown-linux-gnu.tar.gz";
        let musl_file = "arks-9.9.9-x86_64-unknown-linux-musl.tar.gz";
        let sums = format!(
            "{}  {gnu_file}\n{}  {musl_file}\n",
            sha256_hex(&gnu_arc),
            sha256_hex(&musl_arc)
        )
        .into_bytes();
        let att = sign_sha256sums_attestation(&key, &sums, true);
        let manifest = json!({
            "version": "9.9.9",
            "min_glibc": "2.28",
            "sha256sums_url": format!("{base_url}/SHA256SUMS"),
            "attestation_url": format!("{base_url}/attestation.json"),
            "artifacts": {
                "x86_64-unknown-linux-gnu": {
                    "url": format!("{base_url}/{gnu_file}"),
                    "filename": gnu_file,
                    "format": "tar.gz"
                },
                "x86_64-unknown-linux-musl": {
                    "url": format!("{base_url}/{musl_file}"),
                    "filename": musl_file,
                    "format": "tar.gz"
                }
            }
        });
        let mut r = BTreeMap::new();
        r.insert(
            "/manifest.json".into(),
            serde_json::to_vec(&manifest).expect("manifest"),
        );
        r.insert("/SHA256SUMS".into(), sums);
        r.insert("/attestation.json".into(), att);
        r.insert(format!("/{gnu_file}"), gnu_arc);
        r.insert(format!("/{musl_file}"), musl_arc);
        r
    });

    let out = run_arks_update(
        &[
            "--yes",
            "--json",
            "--feed-url",
            &srv.url("/manifest.json"),
            "--target",
            "x86_64-unknown-linux-gnu",
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[("ARKS_HOST_GLIBC_VERSION", "2.17")],
    );
    assert!(
        out.status.success(),
        "glibc fallback failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).expect("parse JSON");
    assert_eq!(report["glibc_fallback"], true);
    assert_eq!(report["target"], "x86_64-unknown-linux-musl");
    assert_eq!(report["requested_target"], "x86_64-unknown-linux-gnu");
    assert_eq!(report["probe_version"], "arks 9.9.9-musl");
    assert_eq!(run_installed_version(&install_path), "arks 9.9.9-musl");
    assert_no_temp_artifacts(tmp.path());
}

#[test]
fn arks_update_pre_swap_probe_failure_and_post_swap_atomic_rollback() {
    let tmp = TempDir::new().expect("tempdir");
    let install_path = tmp.path().join(installed_binary_name());
    let orig_bytes = probe_script_bytes("1.3.0-stable");
    write_executable(&install_path, &orig_bytes);

    let key = signing_key_from_seed(0x88);
    let key_hex = hex_encode(&key.verifying_key().to_bytes());
    let target = "x86_64-unknown-linux-gnu";

    // Case A: Broken binary fails pre-swap health probe; original untouched.
    let srv_broken = start_release_server(|base_url| {
        let broken = make_tar_gz(&[(tar_binary_entry_path(), &broken_script_bytes())]);
        build_standard_release(&key, base_url, "9.9.9", target, broken, false)
    });
    let out_pre = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_broken.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(!out_pre.status.success(), "broken staged binary must fail");
    assert!(
        String::from_utf8_lossy(&out_pre.stderr).contains("pre-swap health probe failed"),
        "expected pre-swap failure message, got: {}",
        String::from_utf8_lossy(&out_pre.stderr)
    );
    assert_eq!(fs::read(&install_path).expect("read"), orig_bytes);
    assert_eq!(run_installed_version(&install_path), "arks 1.3.0-stable");
    assert_no_temp_artifacts(tmp.path());

    // Case B: Valid staged binary forced to fail post-swap probe -> automatic atomic rollback.
    let srv_valid = start_release_server(|base_url| {
        let valid = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("9.9.9-rb"))]);
        build_standard_release(&key, base_url, "9.9.9", target, valid, true)
    });
    let out_post = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_valid.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[("ARKS_UPDATE_FORCE_POST_PROBE_FAIL", "1")],
    );
    assert!(
        !out_post.status.success(),
        "forced post-swap probe failure must exit non-zero"
    );
    assert!(
        String::from_utf8_lossy(&out_post.stderr).contains("automatic rollback restored"),
        "expected automatic rollback message, got: {}",
        String::from_utf8_lossy(&out_post.stderr)
    );
    assert_eq!(fs::read(&install_path).expect("read"), orig_bytes);
    assert_eq!(run_installed_version(&install_path), "arks 1.3.0-stable");
    assert_no_temp_artifacts(tmp.path());
}

#[test]
fn arks_update_downgrade_refusal_and_up_to_date_idempotency() {
    let tmp = TempDir::new().expect("tempdir");
    let install_path = tmp.path().join(installed_binary_name());
    write_executable(&install_path, &probe_script_bytes("1.3.0-curr"));

    let key = signing_key_from_seed(0x33);
    let key_hex = hex_encode(&key.verifying_key().to_bytes());
    let target = "x86_64-unknown-linux-gnu";

    // 1. Older version refused without --allow-downgrade, installed with --allow-downgrade.
    let srv_old = start_release_server(|base_url| {
        let arc = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("1.0.0-down"))]);
        build_standard_release(&key, base_url, "1.0.0", target, arc, false)
    });
    let out_refuse = run_arks_update(
        &[
            "--yes",
            "--feed-url",
            &srv_old.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(!out_refuse.status.success(), "downgrade should be refused");
    assert!(
        String::from_utf8_lossy(&out_refuse.stderr).contains("refusing downgrade"),
        "expected downgrade refusal, got: {}",
        String::from_utf8_lossy(&out_refuse.stderr)
    );

    let out_allow = run_arks_update(
        &[
            "--yes",
            "--allow-downgrade",
            "--json",
            "--feed-url",
            &srv_old.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(
        out_allow.status.success(),
        "allow-downgrade failed: {}",
        String::from_utf8_lossy(&out_allow.stderr)
    );
    assert_eq!(run_installed_version(&install_path), "arks 1.0.0-down");

    // 2. Same version (`CARGO_PKG_VERSION`) returns `up_to_date` without overwriting,
    //    unless `--force` is passed.
    let current_ver = env!("CARGO_PKG_VERSION");
    let srv_same = start_release_server(|base_url| {
        let arc = make_tar_gz(&[(tar_binary_entry_path(), &probe_script_bytes("1.3.0-reinst"))]);
        build_standard_release(&key, base_url, current_ver, target, arc, true)
    });
    let out_same = run_arks_update(
        &[
            "--yes",
            "--json",
            "--feed-url",
            &srv_same.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(out_same.status.success());
    let same_json: Value = serde_json::from_slice(&out_same.stdout).expect("parse same JSON");
    assert_eq!(same_json["action"], "up_to_date");
    assert_eq!(run_installed_version(&install_path), "arks 1.0.0-down");

    let out_force = run_arks_update(
        &[
            "--yes",
            "--force",
            "--json",
            "--feed-url",
            &srv_same.url("/manifest.json"),
            "--target",
            target,
            "--verify-key",
            &key_hex,
            "--install-path",
            install_path.to_str().expect("utf8 path"),
        ],
        &[],
    );
    assert!(out_force.status.success());
    assert_eq!(run_installed_version(&install_path), "arks 1.3.0-reinst");
    assert_no_temp_artifacts(tmp.path());
}
