#!/usr/bin/env python3
"""Sign a release `SHA256SUMS` file into an Ed25519 `in-toto` DSSE v1 envelope (G70).

Pure-stdlib Python 3 + `openssl` CLI signer producing `SHA256SUMS.dsse.json`
compatible with `verify_release_dsse_and_sums` in `crates/arks/src/cmd/update_self.rs`.

Supports:
  - PKCS#8 PEM private keys (from `openssl genpkey -algorithm ED25519`) or
    raw 64-hex Ed25519 32-byte seeds via `--key-file` or `--key-env`.
  - Fail-closed OpenSSL signature self-check before writing `--out`.
  - Optional `--expect-pubkey-hex` allowlist check (comma-separated 64-hex keys).
  - Optional end-to-end verification against a compiled `arks` binary via
    `arks update --check --json` over a 1-shot loopback HTTP server
    (including `--use-embedded-key` mode proving key match with the binary's
    compiled `EMBEDDED_RELEASE_VERIFY_KEY_HEX`).

Cite:
  .spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md (§11 G70)
  crates/arks/src/cmd/update_self.rs (`verify_release_dsse_and_sums`)
  crates/arks-kinetic/src/dsse.rs (`dsse_pae`, `ed25519_key_id`)
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import http.server
import importlib.util
import json
import os
import pathlib
import re
import socketserver
import subprocess
import sys
import tempfile
import threading
from typing import Any

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_REPO = "modootoday/arks"

IN_TOTO_PAYLOAD_TYPE = "application/vnd.in-toto+json"
IN_TOTO_STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
SLSA_PROVENANCE_V1_TYPE = "https://slsa.dev/provenance/v1"
RELEASE_BUILD_TYPE = "https://arks.build/release-checksums/v1"

# RFC 8410 fixed ASN.1 DER prefixes for Ed25519 SubjectPublicKeyInfo (44 bytes total)
# and PKCS#8 OneAsymmetricKey (48 bytes total for 32-byte seed).
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")
ED25519_PKCS8_PREFIX = bytes.fromhex("302e020100300506032b657004220420")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")


def _load_render_manifest():
    path = pathlib.Path(__file__).resolve().with_name("render_manifest.py")
    spec = importlib.util.spec_from_file_location("render_manifest", str(path))
    if spec is None or spec.loader is None:
        raise RuntimeError(f"unable to load {path}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def dsse_pae(payload_type: str, payload: bytes) -> bytes:
    """Compute DSSE v1 Pre-Authentication Encoding (PAE)."""
    pt = payload_type.encode("utf-8")
    prefix = f"DSSEv1 {len(pt)} {payload_type} {len(payload)} ".encode("utf-8")
    return prefix + payload


def ed25519_key_id(pubkey_raw_32: bytes) -> str:
    """Deterministic 16-hex key ID matching `arks_kinetic::dsse::ed25519_key_id`."""
    if len(pubkey_raw_32) != 32:
        raise ValueError(f"expected 32-byte raw Ed25519 public key, got {len(pubkey_raw_32)}")
    return hashlib.sha256(pubkey_raw_32).hexdigest()[:16]


def _write_secret_file(path: pathlib.Path, data: bytes) -> None:
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.write(fd, data)
    finally:
        os.close(fd)


def _shred_file(path: pathlib.Path) -> None:
    try:
        if path.is_file():
            size = path.stat().st_size
            with open(path, "r+b") as fh:
                fh.write(b"\x00" * size)
                fh.flush()
            path.unlink()
    except OSError:
        pass


def _prepare_key_material(raw_key: str, work_dir: pathlib.Path) -> tuple[pathlib.Path, str]:
    """Write key material to a 0600 file and return `(path, inform)` (`PEM` or `DER`)."""
    stripped = raw_key.strip()
    if not stripped:
        raise ValueError("Ed25519 signing key material is empty")
    low = stripped.lower()
    if HEX64_RE.match(low):
        der = ED25519_PKCS8_PREFIX + bytes.fromhex(low)
        key_path = work_dir / "signing_key.der"
        _write_secret_file(key_path, der)
        return key_path, "DER"
    if stripped.startswith("-----"):
        key_path = work_dir / "signing_key.pem"
        _write_secret_file(key_path, (stripped + "\n").encode("utf-8"))
        return key_path, "PEM"
    raise ValueError("unsupported Ed25519 signing key format (expected PKCS#8 PEM or 64-hex seed)")


def _run_openssl(args: list[str], *, capture_stdout: bool = True) -> bytes:
    proc = subprocess.run(
        ["openssl", *args],
        check=False,
        stdout=subprocess.PIPE if capture_stdout else None,
        stderr=subprocess.PIPE,
    )
    if proc.returncode != 0:
        err = (proc.stderr or b"").decode("utf-8", errors="replace").strip()
        raise RuntimeError(f"openssl {' '.join(args[:2])} failed (rc={proc.returncode}): {err}")
    return proc.stdout if capture_stdout else b""


def extract_ed25519_pubkey_raw(key_path: pathlib.Path, key_inform: str) -> bytes:
    """Derive the raw 32-byte Ed25519 public key from a PKCS#8 PEM or DER private key."""
    spki_der = _run_openssl(["pkey", "-in", str(key_path), "-inform", key_inform, "-pubout", "-outform", "DER"])
    if len(spki_der) != 44 or not spki_der.startswith(ED25519_SPKI_PREFIX):
        raise ValueError("signing key is not a valid Ed25519 key (unexpected SPKI DER)")
    return spki_der[len(ED25519_SPKI_PREFIX) :]


def build_statement(
    *,
    tag: str,
    sums_bytes: bytes,
    checksums: dict[str, str],
    repo: str = DEFAULT_REPO,
) -> dict[str, Any]:
    """Build an `in-toto` Statement v1 binding `SHA256SUMS` and all target archives."""
    clean_tag = tag.strip()
    if not clean_tag:
        raise ValueError("release tag must be non-empty")
    if not clean_tag.startswith("v"):
        clean_tag = f"v{clean_tag}"

    sums_sha256 = hashlib.sha256(sums_bytes).hexdigest()
    subjects: list[dict[str, Any]] = [
        {"name": "SHA256SUMS", "digest": {"sha256": sums_sha256}},
    ]
    for filename in sorted(checksums.keys()):
        if filename == "SHA256SUMS":
            continue
        subjects.append({"name": filename, "digest": {"sha256": checksums[filename]}})

    return {
        "_type": IN_TOTO_STATEMENT_TYPE,
        "subject": subjects,
        "predicateType": SLSA_PROVENANCE_V1_TYPE,
        "predicate": {
            "buildDefinition": {
                "buildType": RELEASE_BUILD_TYPE,
                "externalParameters": {
                    "repository": repo.strip("/"),
                    "tag": clean_tag,
                },
            },
            "runDetails": {
                "builder": {
                    "id": f"https://github.com/{repo.strip('/')}/.github/workflows/release.yml",
                }
            },
        },
    }


def sign_sha256sums_bytes(
    *,
    sums_bytes: bytes,
    tag: str,
    raw_key: str,
    repo: str = DEFAULT_REPO,
    expect_pubkeys_hex: list[str] | None = None,
) -> tuple[dict[str, Any], str, str]:
    """Sign `sums_bytes` into a DSSE v1 envelope. Returns `(envelope, pubkey_hex, key_id)`."""
    render_mod = _load_render_manifest()
    checksums = render_mod.parse_checksums(sums_bytes.decode("utf-8"))
    if not checksums:
        raise ValueError("SHA256SUMS contains no entries")

    statement = build_statement(tag=tag, sums_bytes=sums_bytes, checksums=checksums, repo=repo)
    payload_bytes = json.dumps(statement, separators=(",", ":"), sort_keys=True).encode("utf-8")
    pae = dsse_pae(IN_TOTO_PAYLOAD_TYPE, payload_bytes)

    with tempfile.TemporaryDirectory(prefix="arks-dsse-sign-") as tmp:
        work = pathlib.Path(tmp)
        key_path, key_inform = _prepare_key_material(raw_key, work)
        try:
            pub_raw = extract_ed25519_pubkey_raw(key_path, key_inform)
            pub_hex = pub_raw.hex()
            key_id = ed25519_key_id(pub_raw)

            if expect_pubkeys_hex:
                allowed = {k.strip().lower() for k in expect_pubkeys_hex if k.strip()}
                if pub_hex not in allowed:
                    raise ValueError(
                        f"signing key public hex {pub_hex[:12]}... (keyid={key_id}) "
                        "does not match any expected verifying key"
                    )

            pae_path = work / "pae.bin"
            sig_path = work / "sig.bin"
            pub_der_path = work / "pub.der"
            pae_path.write_bytes(pae)
            pub_der_path.write_bytes(ED25519_SPKI_PREFIX + pub_raw)

            _run_openssl(
                [
                    "pkeyutl",
                    "-sign",
                    "-rawin",
                    "-in",
                    str(pae_path),
                    "-inkey",
                    str(key_path),
                    "-keyform",
                    key_inform,
                    "-out",
                    str(sig_path),
                ],
                capture_stdout=False,
            )
            sig_bytes = sig_path.read_bytes()
            if len(sig_bytes) != 64:
                raise RuntimeError(f"unexpected Ed25519 signature length: {len(sig_bytes)}")

            # Fail-closed OpenSSL self-verification of produced signature before returning.
            _run_openssl(
                [
                    "pkeyutl",
                    "-verify",
                    "-rawin",
                    "-in",
                    str(pae_path),
                    "-pubin",
                    "-inkey",
                    str(pub_der_path),
                    "-keyform",
                    "DER",
                    "-sigfile",
                    str(sig_path),
                ],
                capture_stdout=False,
            )
        finally:
            _shred_file(key_path)

    envelope = {
        "payloadType": IN_TOTO_PAYLOAD_TYPE,
        "payload": base64.b64encode(payload_bytes).decode("ascii"),
        "signatures": [
            {
                "keyid": key_id,
                "sig": base64.b64encode(sig_bytes).decode("ascii"),
            }
        ],
    }
    return envelope, pub_hex, key_id


def verify_with_arks_binary(
    *,
    arks_bin: pathlib.Path,
    tag: str,
    sums_bytes: bytes,
    envelope_bytes: bytes,
    expected_key_id: str,
    verify_key_hex: str | None,
) -> dict[str, Any]:
    """Verify `SHA256SUMS` + `SHA256SUMS.dsse.json` end-to-end using compiled `arks update --check`."""
    render_mod = _load_render_manifest()
    checksums = render_mod.parse_checksums(sums_bytes.decode("utf-8"))

    routes: dict[str, bytes] = {
        "/SHA256SUMS": sums_bytes,
        "/SHA256SUMS.dsse.json": envelope_bytes,
    }

    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:  # noqa: N802
            body = routes.get(self.path)
            if body is None:
                self.send_response(404)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, fmt: str, *args: Any) -> None:
            return

    class _TCPServer(socketserver.TCPServer):
        allow_reuse_address = True

    with _TCPServer(("127.0.0.1", 0), _Handler) as httpd:
        port = httpd.server_address[1]
        base = f"http://127.0.0.1:{port}"
        manifest = render_mod.render_manifest(tag=tag, checksums=checksums)
        manifest["sha256sums_url"] = f"{base}/SHA256SUMS"
        manifest["attestation_url"] = f"{base}/SHA256SUMS.dsse.json"
        for entry in manifest["artifacts"].values():
            entry["url"] = f"{base}/{entry['filename']}"
        routes["/manifest.json"] = (json.dumps(manifest, indent=2) + "\n").encode("utf-8")

        thread = threading.Thread(target=httpd.serve_forever, daemon=True)
        thread.start()
        try:
            cmd = [
                str(arks_bin),
                "update",
                "--check",
                "--json",
                "--feed-url",
                f"{base}/manifest.json",
            ]
            if verify_key_hex is not None:
                cmd.extend(["--verify-key", verify_key_hex])
            env = dict(os.environ)
            env["ARKS_PERSONALITY"] = "arks"
            env.pop("ARKS_UPDATE_VERIFY_KEY", None)
            env.pop("ARKS_UPDATE_MANIFEST_URL", None)
            proc = subprocess.run(cmd, env=env, capture_output=True, text=True, check=False)
            if proc.returncode != 0:
                raise RuntimeError(
                    f"arks update --check failed (rc={proc.returncode}): "
                    f"stdout={proc.stdout.strip()!r} stderr={proc.stderr.strip()!r}"
                )
            report = json.loads(proc.stdout)
            if not report.get("ok"):
                raise RuntimeError(f"arks update --check returned ok=false: {report}")
            if report.get("verified_key_id") != expected_key_id:
                raise RuntimeError(
                    f"verified_key_id mismatch: expected {expected_key_id}, got {report.get('verified_key_id')}"
                )
            return report
        finally:
            httpd.shutdown()
            thread.join(timeout=5)


def generate_ephemeral_ed25519_key() -> str:
    """Generate a throwaway Ed25519 PKCS#8 PEM key for dry-run smokes and unit tests."""
    return _run_openssl(["genpkey", "-algorithm", "ED25519"]).decode("utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Sign release SHA256SUMS into Ed25519 in-toto DSSE v1 (SHA256SUMS.dsse.json)"
    )
    parser.add_argument(
        "--tag",
        default=None,
        help="Release tag (e.g. v2.0.0; defaults to v<Cargo.toml version>)",
    )
    parser.add_argument(
        "--checksums",
        type=pathlib.Path,
        required=True,
        help="Path to SHA256SUMS file",
    )
    parser.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help=f"GitHub repository slug (default: {DEFAULT_REPO})",
    )
    key_group = parser.add_mutually_exclusive_group(required=True)
    key_group.add_argument(
        "--key-file",
        type=pathlib.Path,
        help="Path to Ed25519 private key file (PKCS#8 PEM or 64-hex seed)",
    )
    key_group.add_argument(
        "--key-env",
        help="Environment variable holding Ed25519 private key (PKCS#8 PEM or 64-hex seed)",
    )
    key_group.add_argument(
        "--ephemeral-key",
        action="store_true",
        help="Generate a throwaway Ed25519 key (for dry-run smoke tests only)",
    )
    parser.add_argument(
        "--expect-pubkey-hex",
        default=None,
        help="Optional comma-separated 64-hex Ed25519 public key allowlist (fail closed on mismatch)",
    )
    parser.add_argument(
        "--verify-with-arks",
        type=pathlib.Path,
        default=None,
        help="Optional compiled arks binary to run end-to-end loopback `arks update --check` verification",
    )
    parser.add_argument(
        "--use-embedded-key",
        action="store_true",
        help="When --verify-with-arks is set, omit --verify-key to prove match with compiled embedded key",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        required=True,
        help="Output SHA256SUMS.dsse.json path",
    )
    args = parser.parse_args(argv)

    if args.use_embedded_key and args.ephemeral_key:
        parser.error("--use-embedded-key cannot be combined with --ephemeral-key")

    render_mod = _load_render_manifest()
    tag = args.tag or f"v{render_mod.read_workspace_version()}"
    sums_bytes = args.checksums.read_bytes()

    if args.ephemeral_key:
        raw_key = generate_ephemeral_ed25519_key()
    elif args.key_file is not None:
        raw_key = args.key_file.read_text(encoding="utf-8")
    else:
        raw_key = os.environ.get(args.key_env, "")
        if not raw_key.strip():
            raise SystemExit(f"ERROR: signing key environment variable `{args.key_env}` is unset or empty")

    expect_list = [k for k in (args.expect_pubkey_hex or "").split(",") if k.strip()] or None
    envelope, pub_hex, key_id = sign_sha256sums_bytes(
        sums_bytes=sums_bytes,
        tag=tag,
        raw_key=raw_key,
        repo=args.repo,
        expect_pubkeys_hex=expect_list,
    )
    envelope_text = json.dumps(envelope, indent=2) + "\n"
    envelope_bytes = envelope_text.encode("utf-8")

    if args.verify_with_arks is not None:
        verify_with_arks_binary(
            arks_bin=args.verify_with_arks,
            tag=tag,
            sums_bytes=sums_bytes,
            envelope_bytes=envelope_bytes,
            expected_key_id=key_id,
            verify_key_hex=None if args.use_embedded_key else pub_hex,
        )

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(envelope_text, encoding="utf-8", newline="\n")
    mode = "embedded-key" if args.use_embedded_key else ("ephemeral" if args.ephemeral_key else "verified")
    print(f"signed {args.out} (tag={tag}, key_id={key_id}, pubkey={pub_hex[:12]}..., mode={mode})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
