#!/usr/bin/env bash
# One-liner installer for arks (Linux / macOS).
# Downloads a prebuilt release tarball from GitHub Releases, verifies its
# SHA-256 checksum against SHA256SUMS, and installs to ~/.local/bin/arks.
#
# Environment overrides:
#   ARKS_VERSION        Release tag to install (default: latest)
#   ARKS_INSTALL_DIR    Destination directory (default: $HOME/.local/bin)
#   ARKS_LIBC           On Linux (x86_64/aarch64): gnu or musl (default: auto-detect;
#                       automatically selects musl when host glibc < release min_glibc)
#   ARKS_MIN_GLIBC      Minimum host glibc required for Linux -gnu builds (default:
#                       from release manifest.json `min_glibc`, or 2.39)
#   ARKS_SKIP_CHECKSUM  Set to 1 to skip SHA256SUMS verification (not recommended)
#   ARKS_PRINT_TRIPLE   Set to 1 to print the resolved target triple and exit
set -euo pipefail

REPO="modootoday/arks"
INSTALL_DIR="${ARKS_INSTALL_DIR:-$HOME/.local/bin}"
OS="${ARKS_OS:-$(uname -s)}"
ARCH="${ARKS_ARCH:-$(uname -m)}"

TAG="${ARKS_VERSION:-latest}"
if [[ "$TAG" == "latest" ]]; then
  BASE_URL="https://github.com/${REPO}/releases/latest/download"
else
  BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
fi

version_lt() {
  awk -v a="$1" -v b="$2" 'BEGIN {
    na = split(a, pa, ".");
    nb = split(b, pb, ".");
    n = (na > nb ? na : nb);
    for (i = 1; i <= n; i++) {
      va = pa[i] + 0;
      vb = pb[i] + 0;
      if (va < vb) exit 0;
      if (va > vb) exit 1;
    }
    exit 1;
  }'
}

detect_host_glibc() {
  if [[ -n "${ARKS_HOST_GLIBC+x}" ]]; then
    printf '%s\n' "$ARKS_HOST_GLIBC"
    return 0
  fi
  local raw ver=""
  if command -v getconf >/dev/null 2>&1; then
    raw="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
    ver="$(printf '%s\n' "$raw" | sed -n 's/.*glibc[[:space:]]\{1,\}\([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -n 1)"
  fi
  if [[ -z "$ver" ]] && command -v ldd >/dev/null 2>&1; then
    raw="$(ldd --version 2>&1 | head -n 1 || true)"
    if ! printf '%s\n' "$raw" | grep -qi musl; then
      ver="$(printf '%s\n' "$raw" | sed -n 's/.*[[:space:]]\([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -n 1)"
    fi
  fi
  printf '%s\n' "$ver"
}

resolve_min_glibc() {
  if [[ -n "${ARKS_MIN_GLIBC:-}" ]]; then
    printf '%s\n' "$ARKS_MIN_GLIBC"
    return 0
  fi
  local manifest_url manifest_json ver=""
  manifest_url="${ARKS_MANIFEST_URL:-${BASE_URL}/manifest.json}"
  if command -v curl >/dev/null 2>&1; then
    manifest_json="$(curl -fsSL --max-time 5 "$manifest_url" 2>/dev/null || true)"
    if [[ -n "$manifest_json" ]]; then
      ver="$(printf '%s' "$manifest_json" | tr '\n' ' ' | sed -n 's/.*"min_glibc"[[:space:]]*:[[:space:]]*"\([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p' | head -n 1)"
    fi
  fi
  printf '%s\n' "${ver:-2.39}"
}

is_musl_linux() {
  if [[ "${ARKS_LIBC:-}" == "musl" ]]; then
    return 0
  fi
  if [[ "${ARKS_LIBC:-}" == "gnu" ]]; then
    return 1
  fi
  if [[ -z "${ARKS_HOST_GLIBC+x}" ]]; then
    if command -v ldd >/dev/null 2>&1 && ldd --version 2>&1 | grep -qi musl; then
      return 0
    fi
    if compgen -G "/lib/ld-musl-*.so*" >/dev/null 2>&1 && ! compgen -G "/lib*/ld-linux*.so*" >/dev/null 2>&1; then
      return 0
    fi
  fi
  local host_glibc min_glibc
  host_glibc="$(detect_host_glibc)"
  min_glibc="$(resolve_min_glibc)"
  if [[ -z "$host_glibc" ]]; then
    echo "Note: could not determine host glibc version; selecting static musl build (set ARKS_LIBC=gnu to override)." >&2
    return 0
  fi
  if version_lt "$host_glibc" "$min_glibc"; then
    echo "Note: detected glibc ${host_glibc} < ${min_glibc} required by Linux gnu binary; selecting static musl build (set ARKS_LIBC=gnu to override)." >&2
    return 0
  fi
  return 1
}

case "$OS:$ARCH" in
  Linux:x86_64|Linux:amd64)
    if is_musl_linux; then
      TRIPLE="x86_64-unknown-linux-musl"
    else
      TRIPLE="x86_64-unknown-linux-gnu"
    fi
    ;;
  Linux:aarch64|Linux:arm64)
    if is_musl_linux; then
      TRIPLE="aarch64-unknown-linux-musl"
    else
      TRIPLE="aarch64-unknown-linux-gnu"
    fi
    ;;
  Darwin:arm64|Darwin:aarch64)
    TRIPLE="aarch64-apple-darwin"
    ;;
  Darwin:x86_64|Darwin:amd64)
    TRIPLE="x86_64-apple-darwin"
    ;;
  *)
    echo "Unsupported prebuilt platform: ${OS}/${ARCH}." >&2
    echo "Prebuilt Unix archives support Linux (x86_64/aarch64 gnu/musl) and macOS (arm64/x86_64)." >&2
    echo "Install from source with: cargo install arks" >&2
    exit 1
    ;;
esac

if [[ "${ARKS_PRINT_TRIPLE:-0}" == "1" ]]; then
  printf '%s\n' "$TRIPLE"
  exit 0
fi

ARCHIVE="arks-${TRIPLE}.tar.gz"
URL="${BASE_URL}/${ARCHIVE}"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading arks (${TRIPLE}) from ${URL}..."
curl -fsSL "$URL" -o "$TMP/${ARCHIVE}"

if [[ "${ARKS_SKIP_CHECKSUM:-0}" != "1" ]]; then
  echo "Verifying SHA-256 checksum..."
  curl -fsSL "${BASE_URL}/SHA256SUMS" -o "$TMP/SHA256SUMS"
  EXPECTED="$(awk -v f="$ARCHIVE" '$2 == f || $2 == ("*" f) { print tolower($1); exit }' "$TMP/SHA256SUMS")"
  if [[ -z "$EXPECTED" ]]; then
    echo "ERROR: ${ARCHIVE} entry not found in SHA256SUMS" >&2
    exit 1
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL="$(sha256sum "$TMP/${ARCHIVE}" | awk '{ print tolower($1) }')"
  elif command -v shasum >/dev/null 2>&1; then
    ACTUAL="$(shasum -a 256 "$TMP/${ARCHIVE}" | awk '{ print tolower($1) }')"
  else
    echo "ERROR: neither sha256sum nor shasum is installed (set ARKS_SKIP_CHECKSUM=1 to bypass)" >&2
    exit 1
  fi
  if [[ "$ACTUAL" != "$EXPECTED" ]]; then
    echo "ERROR: SHA-256 mismatch for ${ARCHIVE}" >&2
    echo "  expected: ${EXPECTED}" >&2
    echo "  actual:   ${ACTUAL}" >&2
    exit 1
  fi
fi

tar -xzf "$TMP/${ARCHIVE}" -C "$TMP"

if [[ -f "$TMP/arks-${TRIPLE}/arks" ]]; then
  BIN_SRC="$TMP/arks-${TRIPLE}/arks"
elif [[ -f "$TMP/arks" ]]; then
  BIN_SRC="$TMP/arks"
else
  echo "ERROR: arks binary not found inside ${ARCHIVE}" >&2
  exit 1
fi

mkdir -p "$INSTALL_DIR"
install -m 0755 "$BIN_SRC" "$INSTALL_DIR/arks"

echo "Installed: $INSTALL_DIR/arks ($("$INSTALL_DIR/arks" --version))"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) echo "Note: add ${INSTALL_DIR} to your PATH (e.g. export PATH=\"${INSTALL_DIR}:\$PATH\")." ;;
esac
echo "Run \`arks doctor\` to verify your environment, or \`arks shim install\` to link git/gh."
