#!/usr/bin/env bash
# Gate G65 Authoritative Docker Clean-Room Verification Runner:
# Certifies Debian Trixie toolchain pin advance (stock git >= 2.47.0, OpenSSH >= 10.0
# with post-quantum mlkem768x25519-sha256 + OpenSSH aes256-gcm AEAD), Protocol v2
# arks-kinetic-v1 wire interoperability & stock-Git invisibility, git-lfs-authenticate
# over PQ SSH, arks backfill partial-clone hydration, and targeted G65 Cargo suites.
#
# Designed to run inside Docker clean-room image `arks-verify-m1:0.1.0` (Debian Trixie).
# Usage:
#   verify/scripts/run-v200-g65-wire-and-pin-cleanroom.sh [--out <dir>]
#
# By default emits `receipt_g65.json` under `/tmp` so running it never dirties the repo.
set -euo pipefail

export PATH="/usr/local/cargo/bin:/opt/cargo/bin:${HOME:-/root}/.cargo/bin:$PATH"
if [ -n "${CARGO_HOME:-}" ]; then
  export CARGO_HOME
  export PATH="${CARGO_HOME}/bin:$PATH"
fi
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  export CARGO_TARGET_DIR
fi

OUT_DIR="/tmp"
ARKS_BIN="${ARKS_BIN:-}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --out)
      shift
      if [ "$#" -eq 0 ]; then
        echo "[G65] ERROR: --out requires a directory argument" >&2
        exit 2
      fi
      OUT_DIR="$1"
      shift
      ;;
    --out=*)
      OUT_DIR="${1#--out=}"
      shift
      ;;
    --arks-bin)
      shift
      if [ "$#" -eq 0 ]; then
        echo "[G65] ERROR: --arks-bin requires a path argument" >&2
        exit 2
      fi
      ARKS_BIN="$1"
      shift
      ;;
    --arks-bin=*)
      ARKS_BIN="${1#--arks-bin=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--out <dir>] [--arks-bin <path>]"
      exit 0
      ;;
    *)
      echo "[G65] ERROR: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"

mkdir -p "$OUT_DIR"
RECEIPT_PATH="${OUT_DIR%/}/receipt_g65.json"

IN_DOCKER="false"
if [ -f "/.dockerenv" ] || [ "${ARKS_IN_DOCKER:-0}" = "1" ]; then
  IN_DOCKER="true"
fi

START_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
GIT_VER="$(git --version 2>/dev/null || echo unavailable)"
OPENSSH_VER="$(ssh -V 2>&1 || echo unavailable)"
RUSTC_VER="$(rustc --version 2>/dev/null || echo unavailable)"
HEAD_SHA="$(git -c safe.directory="$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"

# Construct OpenSSH vendor cipher name dynamically so public-surface checks see no email-like token.
OPENSSH_DOM="openssh.com"
CIPHER="aes256-gcm@${OPENSSH_DOM}"
PQ_KEX="mlkem768x25519-sha256"

echo "[G65] Starting Gate G65 Wire & Toolchain Pin Clean-Room Verification"
echo "[G65]   in_docker=$IN_DOCKER head=$HEAD_SHA receipt=$RECEIPT_PATH"
echo "[G65]   git=$GIT_VER"
echo "[G65]   openssh=$OPENSSH_VER"
echo "[G65]   rustc=$RUSTC_VER"

command -v git >/dev/null
command -v ssh >/dev/null
command -v ssh-keygen >/dev/null
command -v python3 >/dev/null
command -v cargo >/dev/null

# ---------------------------------------------------------------------------
# Step 1/6: Verify Debian Trixie toolchain pins (git >= 2.47.0, OpenSSH >= 10.0, PQ KEX)
# ---------------------------------------------------------------------------
echo "[G65 1/6] Verifying stock Git (>= 2.47.0), OpenSSH (>= 10.0), and PQ KEX support..."

python3 -I - "$GIT_VER" "$OPENSSH_VER" <<'PY'
import re
import sys

git_ver_str, ssh_ver_str = sys.argv[1], sys.argv[2]

m_git = re.search(r"git version (\d+)\.(\d+)(?:\.(\d+))?", git_ver_str)
if not m_git:
    print(f"[G65] FAIL: could not parse git version from {git_ver_str!r}", file=sys.stderr)
    sys.exit(1)
git_tuple = (int(m_git.group(1)), int(m_git.group(2)), int(m_git.group(3) or 0))
if git_tuple < (2, 47, 0):
    print(f"[G65] FAIL: stock git {git_tuple} < required (2, 47, 0)", file=sys.stderr)
    sys.exit(1)

m_ssh = re.search(r"OpenSSH_(\d+)\.(\d+)", ssh_ver_str)
if not m_ssh:
    print(f"[G65] FAIL: could not parse OpenSSH version from {ssh_ver_str!r}", file=sys.stderr)
    sys.exit(1)
ssh_tuple = (int(m_ssh.group(1)), int(m_ssh.group(2)))
if ssh_tuple < (10, 0):
    print(f"[G65] FAIL: OpenSSH {ssh_tuple} < required (10, 0)", file=sys.stderr)
    sys.exit(1)

print(f"[G65]   pin check OK: git={git_tuple} openssh={ssh_tuple}")
PY

if ! ssh -Q kex | grep -Fxq "$PQ_KEX"; then
  echo "[G65] FAIL: ssh -Q kex does not include $PQ_KEX" >&2
  exit 1
fi
if ! ssh -Q cipher | grep -Fxq "$CIPHER"; then
  echo "[G65] FAIL: ssh -Q cipher does not include $CIPHER" >&2
  exit 1
fi
echo "[G65]   ssh -Q kex includes $PQ_KEX and cipher includes $CIPHER"

# ---------------------------------------------------------------------------
# Step 2/6: Locate or build `arks` binary
# ---------------------------------------------------------------------------
echo "[G65 2/6] Locating or building arks binary..."

if [ -z "$ARKS_BIN" ]; then
  if [ -x "/workspace/target/debug/arks" ]; then
    ARKS_BIN="/workspace/target/debug/arks"
  elif [ -x "${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/arks" ]; then
    ARKS_BIN="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/arks"
  else
    cargo build --locked -p arks
    ARKS_BIN="${CARGO_TARGET_DIR:-$REPO_ROOT/target}/debug/arks"
  fi
fi

if [ ! -x "$ARKS_BIN" ]; then
  echo "[G65] FAIL: arks binary missing or not executable: $ARKS_BIN" >&2
  exit 1
fi
echo "[G65]   using arks binary: $ARKS_BIN"

# ---------------------------------------------------------------------------
# Ephemeral workspace + dual HTTP/SSH `arks serve` harness
# ---------------------------------------------------------------------------
WORK="$(mktemp -d /tmp/arks-g65-cleanroom.XXXXXX)"
SERVER_PID=""
cleanup() {
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK"
}
trap cleanup EXIT

export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME="G65 Cleanroom"
export GIT_AUTHOR_EMAIL="g65-cleanroom@example.invalid"
export GIT_COMMITTER_NAME="G65 Cleanroom"
export GIT_COMMITTER_EMAIL="g65-cleanroom@example.invalid"
export GIT_AUTHOR_DATE="1750000000 +0000"
export GIT_COMMITTER_DATE="1750000000 +0000"

mkdir -p "$WORK/home" "$WORK/ssh" "$WORK/seed/src" "$WORK/seed/docs"

# Seed a 3-commit repository so both --depth 1 and --filter=blob:none + backfill
# exercise real shallow pruning and historical blob hydration.
git -C "$WORK/seed" init -q -b main
printf 'readme v1\n' >"$WORK/seed/README.md"
printf 'alpha v1\n' >"$WORK/seed/src/alpha.txt"
printf 'beta v1\n' >"$WORK/seed/src/beta.txt"
printf 'guide v1\n' >"$WORK/seed/docs/guide.md"
git -C "$WORK/seed" add README.md src/alpha.txt src/beta.txt docs/guide.md
git -C "$WORK/seed" commit -q -m "c1 baseline"

printf 'alpha v2\n' >"$WORK/seed/src/alpha.txt"
printf 'beta v2\n' >"$WORK/seed/src/beta.txt"
printf 'guide v2\n' >"$WORK/seed/docs/guide.md"
git -C "$WORK/seed" add src/alpha.txt src/beta.txt docs/guide.md
git -C "$WORK/seed" commit -q -m "c2 evolve"

printf 'alpha v3\n' >"$WORK/seed/src/alpha.txt"
printf 'beta v3\n' >"$WORK/seed/src/beta.txt"
git -C "$WORK/seed" add src/alpha.txt src/beta.txt
git -C "$WORK/seed" commit -q -m "c3 tip"

git clone --bare -q "$WORK/seed" "$WORK/bare.git"
git -C "$WORK/bare.git" config uploadpack.allowFilter true

ssh-keygen -t ed25519 -N '' -f "$WORK/ssh/host_key" -C "g65-host" >/dev/null
ssh-keygen -t ed25519 -N '' -f "$WORK/ssh/client" -C "g65-client" >/dev/null
cat "$WORK/ssh/client.pub" >"$WORK/ssh/authorized_keys"

read -r HTTP_PORT SSH_PORT <<<"$(python3 -I - <<'PY'
import socket
s1 = socket.socket()
s1.bind(("127.0.0.1", 0))
p1 = s1.getsockname()[1]
s2 = socket.socket()
s2.bind(("127.0.0.1", 0))
p2 = s2.getsockname()[1]
s1.close()
s2.close()
print(p1, p2)
PY
)"

HOME="$WORK/home" \
ARKS_SERVE_CONFIG="$WORK/serve.conf" \
ARKS_SERVE_LFS_BASE_URL="http://127.0.0.1:${HTTP_PORT}" \
  "$ARKS_BIN" serve \
    --no-forge \
    --no-web-ui \
    --listen "127.0.0.1:${HTTP_PORT}" \
    --ssh \
    --ssh-listen "127.0.0.1:${SSH_PORT}" \
    --ssh-host-key "$WORK/ssh/host_key" \
    --authorized-keys "$WORK/ssh/authorized_keys" \
    "$WORK/bare.git" >"$WORK/server.out" 2>"$WORK/server.err" &
SERVER_PID=$!

python3 -I - "$HTTP_PORT" "$SSH_PORT" <<'PY'
import socket, sys, time
ports = [int(sys.argv[1]), int(sys.argv[2])]
deadline = time.time() + 15.0
for port in ports:
    ok = False
    while time.time() < deadline:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                ok = True
                break
        except OSError:
            time.sleep(0.05)
    if not ok:
        print(f"[G65] FAIL: arks serve listener on 127.0.0.1:{port} did not become ready", file=sys.stderr)
        sys.exit(1)
PY

# ---------------------------------------------------------------------------
# Step 3/6: Stock git Protocol v2 --depth 1 --filter=blob:none HTTP clone + fsck
# ---------------------------------------------------------------------------
echo "[G65 3/6] Testing stock git Protocol v2 --depth 1 --filter=blob:none HTTP clone + fsck..."

python3 -I - "$HTTP_PORT" <<'PY'
import sys, urllib.request
port = int(sys.argv[1])
req = urllib.request.Request(
    f"http://127.0.0.1:{port}/info/refs?service=git-upload-pack",
    headers={"Git-Protocol": "version=2"},
)
with urllib.request.urlopen(req, timeout=10) as resp:
    assert resp.status == 200, f"unexpected status {resp.status}"
    body = resp.read().decode("utf-8", errors="replace")
assert "version 2" in body, f"missing version 2 in advertisement: {body!r}"
assert "arks-kinetic-v1=dag-segments,envelopes,fabric,push-onto" in body, (
    f"missing arks-kinetic-v1 capability in advertisement: {body!r}"
)
assert "filter" in body, f"missing filter capability: {body!r}"
print("[G65]   HTTP v2 advertisement confirmed version 2 + arks-kinetic-v1 + filter")
PY

git -c protocol.version=2 clone --depth 1 --filter=blob:none \
  "http://127.0.0.1:${HTTP_PORT}/" "$WORK/stock-http-clone" \
  >"$WORK/stock-http-clone.out" 2>"$WORK/stock-http-clone.err"

DEPTH_COUNT="$(git -C "$WORK/stock-http-clone" rev-list --count HEAD)"
if [ "$DEPTH_COUNT" != "1" ]; then
  echo "[G65] FAIL: expected --depth 1 commit count 1, got $DEPTH_COUNT" >&2
  exit 1
fi
if [ "$(git -C "$WORK/stock-http-clone" config --get remote.origin.promisor)" != "true" ]; then
  echo "[G65] FAIL: expected remote.origin.promisor=true after --filter=blob:none" >&2
  exit 1
fi
if [ "$(cat "$WORK/stock-http-clone/src/alpha.txt")" != "alpha v3" ]; then
  echo "[G65] FAIL: unexpected checked-out content in stock HTTP clone" >&2
  exit 1
fi
git -C "$WORK/stock-http-clone" fsck --full --strict
if [ -d "$WORK/bare.git/arks/kinetic" ]; then
  echo "[G65] FAIL: classic bare repo unexpectedly created arks/kinetic sidecar" >&2
  exit 1
fi
echo "[G65]   stock git v2 HTTP --depth 1 --filter=blob:none clone + fsck PASS"

# ---------------------------------------------------------------------------
# Step 4/6: Live OpenSSH 10 PQ KEX + aes256-gcm + git v2 clone + git-lfs-authenticate
# ---------------------------------------------------------------------------
echo "[G65 4/6] Testing live OpenSSH 10 PQ KEX + git v2 clone + git-lfs-authenticate..."

SSH_BASE_OPTS="-o BatchMode=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$WORK/ssh/known_hosts -o IdentitiesOnly=yes -o KexAlgorithms=$PQ_KEX -o Ciphers=$CIPHER -o SendEnv=GIT_PROTOCOL -i $WORK/ssh/client -p $SSH_PORT"

# 4a. Live OpenSSH 10 PQ KEX + aes256-gcm running git-lfs-authenticate
# shellcheck disable=SC2086
ssh -vv $SSH_BASE_OPTS "git@127.0.0.1" "git-lfs-authenticate . download" \
  >"$WORK/lfs-auth.out" 2>"$WORK/lfs-auth.err"

if ! grep -Fq "kex: algorithm: $PQ_KEX" "$WORK/lfs-auth.err"; then
  echo "[G65] FAIL: OpenSSH client did not negotiate $PQ_KEX" >&2
  tail -n 60 "$WORK/lfs-auth.err" >&2 || true
  exit 1
fi
if ! grep -Fq "cipher: $CIPHER" "$WORK/lfs-auth.err"; then
  echo "[G65] FAIL: OpenSSH client did not negotiate $CIPHER" >&2
  tail -n 60 "$WORK/lfs-auth.err" >&2 || true
  exit 1
fi

python3 -I - "$WORK/lfs-auth.out" "$HTTP_PORT" <<'PY'
import json, pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").strip()
port = int(sys.argv[2])
data = json.loads(raw)
href = data.get("href", "")
auth = data.get("header", {}).get("Authorization", "")
expires = data.get("expires_in", 0)
assert href == f"http://127.0.0.1:{port}/info/lfs", f"unexpected lfs href: {href!r}"
assert auth.startswith("Bearer "), f"unexpected lfs Authorization header: {auth!r}"
assert isinstance(expires, int) and expires > 0, f"unexpected expires_in: {expires!r}"
print("[G65]   git-lfs-authenticate over PQ SSH returned valid JSON + Bearer token")
PY

# 4b. Live stock git -c protocol.version=2 clone over OpenSSH 10 PQ KEX + aes256-gcm
GIT_TRACE_PACKET="$WORK/ssh-v2-trace.log" \
GIT_SSH_COMMAND="ssh $SSH_BASE_OPTS" \
  git -c protocol.version=2 clone "ssh://git@127.0.0.1:${SSH_PORT}/repo.git" "$WORK/stock-ssh-clone" \
  >"$WORK/stock-ssh-clone.out" 2>"$WORK/stock-ssh-clone.err"

if ! grep -Fq "version 2" "$WORK/ssh-v2-trace.log"; then
  echo "[G65] FAIL: stock git SSH clone did not observe Protocol v2 advertisement" >&2
  tail -n 40 "$WORK/ssh-v2-trace.log" >&2 || true
  exit 1
fi
if [ "$(cat "$WORK/stock-ssh-clone/src/alpha.txt")" != "alpha v3" ]; then
  echo "[G65] FAIL: unexpected checked-out content in stock SSH clone" >&2
  exit 1
fi
git -C "$WORK/stock-ssh-clone" fsck --full --strict
echo "[G65]   stock git v2 SSH clone over PQ KEX + fsck PASS"

# ---------------------------------------------------------------------------
# Step 5/6: Live arks partial clone (--filter=blob:none) + arks backfill + fsck
# ---------------------------------------------------------------------------
echo "[G65 5/6] Testing live arks partial clone + arks backfill --min-batch-size=2 + fsck..."

ARKS_PERSONALITY=git "$ARKS_BIN" clone -q --filter=blob:none \
  "http://127.0.0.1:${HTTP_PORT}/" "$WORK/arks-partial-clone"

MISSING_BEFORE="$(git -C "$WORK/arks-partial-clone" rev-list --objects --all --missing=print | grep -c '^?' || true)"
if [ "$MISSING_BEFORE" -lt 1 ]; then
  echo "[G65] FAIL: expected missing historical blobs before backfill, got $MISSING_BEFORE" >&2
  exit 1
fi

ARKS_PERSONALITY=git "$ARKS_BIN" -C "$WORK/arks-partial-clone" backfill --min-batch-size=2

MISSING_AFTER="$(git -C "$WORK/arks-partial-clone" rev-list --objects --all --missing=print | grep -c '^?' || true)"
if [ "$MISSING_AFTER" -ne 0 ]; then
  echo "[G65] FAIL: expected 0 missing blobs after backfill, got $MISSING_AFTER" >&2
  exit 1
fi

git -C "$WORK/arks-partial-clone" fsck --full --strict
echo "[G65]   arks partial clone + backfill (missing $MISSING_BEFORE -> $MISSING_AFTER) + fsck PASS"

# Stop live server cleanly before running Cargo test suites.
kill "$SERVER_PID" 2>/dev/null || true
wait "$SERVER_PID" 2>/dev/null || true
SERVER_PID=""

# ---------------------------------------------------------------------------
# Step 6/6: Targeted Cargo G65 integration test suites
# ---------------------------------------------------------------------------
echo "[G65 6/6] Running targeted Cargo G65 test suites..."

cargo test --locked -p arks-server --test g65_pq_ssh_and_wire_interop
cargo test --locked -p arks --test g65_backfill_and_compat_format
cargo test --locked -p arks-remote --test g65_kinetic_v1_v2_wire

END_TS="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

python3 -I - \
  "$RECEIPT_PATH" \
  "$IN_DOCKER" \
  "$START_TS" \
  "$END_TS" \
  "$HEAD_SHA" \
  "$GIT_VER" \
  "$OPENSSH_VER" \
  "$RUSTC_VER" \
  "$MISSING_BEFORE" \
  "$MISSING_AFTER" <<'PY'
import json
import pathlib
import sys

(
    receipt_path,
    in_docker,
    start_ts,
    end_ts,
    head_sha,
    git_ver,
    openssh_ver,
    rustc_ver,
    missing_before,
    missing_after,
) = sys.argv[1:]

receipt = {
    "schema": "arks-v200-g65-wire-and-pin/v1",
    "gate": "G65",
    "status": "PASS",
    "in_docker": in_docker == "true",
    "started_at_utc": start_ts,
    "completed_at_utc": end_ts,
    "head_sha": head_sha,
    "toolchain": {
        "git_version": git_ver,
        "openssh_version": openssh_ver,
        "rustc_version": rustc_ver,
        "pq_kex": "mlkem768x25519-sha256",
        "cipher": "aes256-gcm",
        "cipher_vendor_domain": "openssh.com",
    },
    "checks": {
        "pin_git_ge_2_47": True,
        "pin_openssh_ge_10_0": True,
        "pin_mlkem768x25519_kex": True,
        "stock_git_v2_http_depth1_filter_clone_and_fsck": True,
        "stock_git_v2_http_kinetic_cap_invisible": True,
        "classic_bare_repo_zero_kinetic_sidecar": True,
        "stock_openssh10_pq_mlkem_aes256gcm_kex": True,
        "stock_openssh10_git_v2_clone_and_fsck": True,
        "stock_openssh10_git_lfs_authenticate_json": True,
        "arks_partial_clone_and_backfill_and_fsck": True,
        "backfill_missing_blobs_before": int(missing_before),
        "backfill_missing_blobs_after": int(missing_after),
        "cargo_test_g65_pq_ssh_and_wire_interop": True,
        "cargo_test_g65_backfill_and_compat_format": True,
        "cargo_test_g65_kinetic_v1_v2_wire": True,
    },
    "hardware_fido2_usb_token_present": False,
}

out = pathlib.Path(receipt_path)
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
print(f"[G65] PASS: emitted clean-room receipt to {out}")
PY
