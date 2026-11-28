#!/usr/bin/env bash
# Atomic backup & restore helper for `arks serve --root <repos_dir>`.
set -euo pipefail

usage() {
  echo "Usage:"
  echo "  $0 backup  <repos_dir> <archive.tar.gz>"
  echo "  $0 restore <archive.tar.gz> <repos_dir>"
  exit 1
}

[[ $# -eq 3 ]] || usage
CMD="$1"
case "$CMD" in
  backup)
    SRC="$2"
    OUT="$3"
    tar -czf "$OUT" -C "$SRC" .
    echo "Backup written to $OUT"
    ;;
  restore)
    ARCHIVE="$2"
    DST="$3"
    mkdir -p "$DST"
    tar -xzf "$ARCHIVE" -C "$DST"
    echo "Restored archive into $DST"
    ;;
  *)
    usage
    ;;
esac
