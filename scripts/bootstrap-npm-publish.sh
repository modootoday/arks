#!/usr/bin/env bash
# One-time manual npm bootstrap publisher for the 9 v2.0 arks npm packages
# (8 platform packages matching packaging/npm/build_packages.mjs + root package).
#
# Why this exists (npm Trusted Publishers):
#   npmjs.com requires each new package to exist before Trusted Publishing can be
#   bound in Package Settings -> Trusted publishing.
#
# Usage:
#   # 1. Dry-run from downloaded GitHub Release archives:
#   bash scripts/bootstrap-npm-publish.sh --artifacts-dir /path/to/release-assets --dry-run
#
#   # 2. One-time owner bootstrap (never commit or store NPM_TOKEN in GitHub Secrets):
#   npm login
#   gh release download v2.0.0-rc.1 -D /tmp/arks-v2.0.0-rc.1 -p 'arks-*'
#   bash scripts/bootstrap-npm-publish.sh --artifacts-dir /tmp/arks-v2.0.0-rc.1 --tag next
#   # Then bind Trusted Publisher on npmjs.com for all 9 packages:
#   #   owner=modootoday, repo=arks, workflow=release.yml, environment=npm (allow npm publish).
#
# Cite: .spec/sot/external-distribution-and-registry-publishing.sot.md

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

ARTIFACTS_DIR=""
VERSION_OVERRIDE=""
DIST_TAG=""
DRY_RUN=0
PROVENANCE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --artifacts-dir) ARTIFACTS_DIR="$2"; shift 2 ;;
    --version) VERSION_OVERRIDE="$2"; shift 2 ;;
    --tag) DIST_TAG="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --provenance) PROVENANCE=1; shift ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [[ -z "$ARTIFACTS_DIR" ]]; then
  echo "FAIL: --artifacts-dir is required" >&2
  exit 2
fi

if [[ -n "$VERSION_OVERRIDE" ]]; then
  VERSION="${VERSION_OVERRIDE#v}"
else
  VERSION="$(awk -F'"' '/^version *= *"/ { print $2; exit }' Cargo.toml)"
fi

# Never allow SemVer prereleases (e.g. 2.0.0-rc.1) to overwrite npm `latest` by default.
if [[ -z "$DIST_TAG" && "$VERSION" == *-* ]]; then
  DIST_TAG="next"
fi

OUT_DIR="$(mktemp -d)"
trap 'rm -rf "$OUT_DIR"' EXIT

node packaging/npm/build_packages.mjs \
  --version "$VERSION" \
  --artifacts-dir "$ARTIFACTS_DIR" \
  --out-dir "$OUT_DIR"

PACKAGES=(
  "arks-linux-x64-gnu:@modootoday/arks-linux-x64-gnu"
  "arks-linux-x64-musl:@modootoday/arks-linux-x64-musl"
  "arks-linux-arm64-gnu:@modootoday/arks-linux-arm64-gnu"
  "arks-linux-arm64-musl:@modootoday/arks-linux-arm64-musl"
  "arks-darwin-x64:@modootoday/arks-darwin-x64"
  "arks-darwin-arm64:@modootoday/arks-darwin-arm64"
  "arks-win32-x64:@modootoday/arks-win32-x64"
  "arks-win32-arm64:@modootoday/arks-win32-arm64"
  "arks:@modootoday/arks"
)

already_published() {
  local pkg="$1"
  local ver="$2"
  local enc="${pkg//\//%2F}"
  local code
  code="$(curl -sS -o /dev/null -w '%{http_code}' \
    "https://registry.npmjs.org/${enc}/${ver}" || echo 000)"
  [[ "$code" == "200" ]]
}

PUBLISH_ARGS=(--access public)
if [[ "$PROVENANCE" -eq 1 ]]; then
  PUBLISH_ARGS+=(--provenance)
fi
if [[ -n "$DIST_TAG" ]]; then
  PUBLISH_ARGS+=(--tag "$DIST_TAG")
fi

for entry in "${PACKAGES[@]}"; do
  dir_name="${entry%%:*}"
  pkg="${entry#*:}"
  pkg_dir="$OUT_DIR/$dir_name"
  if [[ ! -d "$pkg_dir" ]]; then
    echo "FAIL: missing built package dir $pkg_dir" >&2
    exit 1
  fi
  if [[ "$DRY_RUN" -eq 1 ]]; then
    echo "[dry-run] npm pack $pkg@$VERSION (tag=${DIST_TAG:-latest})"
    (cd "$pkg_dir" && npm pack --quiet)
    continue
  fi
  if already_published "$pkg" "$VERSION"; then
    echo "[skip] $pkg@$VERSION is already on npm"
    continue
  fi
  echo "[publish] $pkg@$VERSION (tag=${DIST_TAG:-latest})"
  (cd "$pkg_dir" && npm publish "${PUBLISH_ARGS[@]}")
done

echo "=== npm publish step complete (version=$VERSION, tag=${DIST_TAG:-latest}, dry_run=$DRY_RUN) ==="
