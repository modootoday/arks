#!/usr/bin/env bash
# One-liner installer for arks (Linux / macOS).
# Downloads the latest release tarball from GitHub Releases and installs to ~/.local/bin/arks.
set -euo pipefail

REPO="modootoday/arks"
INSTALL_DIR="${ARKS_INSTALL_DIR:-$HOME/.local/bin}"
OS="$(uname -s)"
ARCH="$(uname -m)"

case "$OS" in
  Linux)  TARGET_OS="unknown-linux-gnu" ;;
  Darwin) TARGET_OS="apple-darwin" ;;
  *) echo "Unsupported OS: $OS" >&2; exit 1 ;;
esac

case "$ARCH" in
  x86_64|amd64)  TARGET_ARCH="x86_64" ;;
  arm64|aarch64) TARGET_ARCH="aarch64" ;;
  *) echo "Unsupported architecture: $ARCH" >&2; exit 1 ;;
esac

TRIPLE="${TARGET_ARCH}-${TARGET_OS}"
TAG="${ARKS_VERSION:-latest}"
if [[ "$TAG" == "latest" ]]; then
  URL="https://github.com/${REPO}/releases/latest/download/arks-${TRIPLE}.tar.gz"
else
  URL="https://github.com/${REPO}/releases/download/${TAG}/arks-${TRIPLE}.tar.gz"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "Downloading arks (${TRIPLE}) from ${URL}..."
curl -fsSL "$URL" -o "$TMP/arks.tar.gz"
tar -xzf "$TMP/arks.tar.gz" -C "$TMP"
mkdir -p "$INSTALL_DIR"
install -m 0755 "$TMP/arks" "$INSTALL_DIR/arks"

echo "Installed: $INSTALL_DIR/arks"
echo "Run \`arks doctor\` to verify your environment, or \`arks shim install\` to link git/gh."
