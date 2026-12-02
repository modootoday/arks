---
title: Operations & deploy
description: Production deployment templates, Prometheus /metrics, /healthz, zero-downtime config reload, and backup/restore for arks serve
nav_order: 63
interactive_widget: serve-builder
sections:
  - boundary
  - {name: templates, visual: serve-builder}
  - observability
  - reload
  - hardening
  - {c: cta, name: next}
---

# Operations & deploy

Production operational guide for running `arks serve` behind a TLS reverse proxy, monitoring health and metrics, reloading configuration without downtime, and backing up repositories.

## Responsibility boundary

![arks serve Self-Hosted Forge Production Topology](../assets/diagrams/self-host-topology.svg)

| Layer | Owner |
|-------|-------|
| Git Smart HTTP, SSH, LFS, SSR Web UI, REST API, PBKDF2/2FA/RBAC, audit logs, `/healthz`, `/metrics` | **`arks serve`** (single binary) |
| Firewall rules, DNS, external TLS certificates (ACME), reverse-proxy routing, off-host backup retention | **Operator infrastructure** |

Prefer normative ports (**22 / 80 / 443 / 9418**) in production; **2222 / 8080** are demo defaults. See [Ports](../ports/).

## Shipped `deploy/` templates

The repository includes ready-to-adapt operational templates under [`deploy/`](https://github.com/modootoday/arks/tree/main/deploy):

| File | Purpose |
|------|---------|
| `Dockerfile` | Multi-stage source container build for `arks serve` (includes `/livez` `HEALTHCHECK` on `v1.0`/`v2.0`) |
| `deploy/Dockerfile.release` | Prebuilt multi-arch runtime container image (`ubuntu:24.04`, non-root `arks` user) |
| `deploy/docker-compose.yml` | Containerized `arks serve --root` stack with persistent volume |
| `deploy/Caddyfile` | Automatic HTTPS reverse proxy with HSTS and `base_path` support (terminate HTTP/2 here) |
| `deploy/nginx.conf` | nginx reverse proxy with streaming Git/LFS body handling (terminate HTTP/2 here) |
| `deploy/systemd/arks-serve.service` | Hardened Linux systemd unit with graceful shutdown |
| `deploy/backup-restore.sh` | Offline tar backup/restore helper (prefer `arks serve backup` / `restore` for online crash-consistent snapshots) |
| [`deploy/helm/arks/`](https://github.com/modootoday/arks/tree/v1.0/deploy/helm/arks) | Kubernetes Helm chart (`v1.0` / `v2.0` release lines) |

Prebuilt multi-arch server images (`linux/amd64`, `linux/arm64`, non-root `arks` user, build-provenance attested, plus keyless cosign workflow [`.github/workflows/oci-sign.yml`](https://github.com/modootoday/arks/blob/v1.0/.github/workflows/oci-sign.yml) on `v1.0`/`v2.0`) publish directly to GHCR on `v*` releases:

```bash
docker pull ghcr.io/modootoday/arks:latest
```

## Health checks and Prometheus metrics

```bash
# Liveness probe (process alive):
curl -fsS http://127.0.0.1:8080/livez

# Readiness probe (store writable, disk headroom, not draining; /healthz aliases /readyz):
curl -fsS http://127.0.0.1:8080/readyz

# Prometheus scrape endpoint (loopback or Bearer metrics token):
curl -fsS http://127.0.0.1:8080/metrics
```

Configure Prometheus to scrape `/metrics` on your internal interface (or with a configured metrics Bearer token), route `/livez` and `/readyz` to your load balancer or orchestrator, and optionally configure `/.well-known/security.txt` (returns `404` unless explicitly configured). Structured JSON access logs propagate `X-Request-Id` and W3C `traceparent` headers.

## Zero-downtime configuration reload

`arks serve` supports typed TOML configuration (`arks serve config check`, `*_FILE` secret references) and dual-bind overlap across HTTP, SSH, and forge modules when reloading configuration managed by `arks serve config`:

```bash
# Validate or inspect server configuration:
arks serve config check
arks serve config show

# Trigger zero-downtime reload on Unix (SIGHUP):
kill -HUP "$(pidof arks)"

# Online crash-consistent backup and verified restore:
arks serve backup --out /var/backups/arks-snap
arks serve restore --from /var/backups/arks-snap --verify
```

On Windows (where `SIGHUP` is unavailable), `arks serve` monitors the config file modification time and rebinds automatically (verified in Windows CI). Configure CIDR `trusted_proxies` so RFC 7239 `Forwarded` / `X-Forwarded-*` headers are accepted only from trusted reverse proxies.

## Graceful shutdown, soak verification, and SBOM

- **Graceful shutdown drain:** Traps `SIGTERM` / `SIGINT`, stops accepting new connections, flips `/readyz` to `503`, and drains in-flight requests up to `ARKS_SHUTDOWN_GRACE_SECS` before exiting cleanly.
- **Schema migrations, background jobs & integrations:** `ForgeStore` carries an explicit `schema_version` with fail-closed future-version checks; an embedded persistent job runner handles async webhooks, native SMTP notifications, repository mirrors, and maintenance tasks; external container Actions runners remain disabled by default unless explicitly configured. *(Note: `SIGTERM` drain, `/livez` + real `/readyz`, online `backup`/`restore`, `schema_version`, `trusted_proxies`, JSON access logs, job runner, and SMTP/mirrors ship on the `v1.0`/`v2.0` release lines and are covered by cross-OS CI and live host probes; Docker clean-room receipts for these additions are pending.)*
- Protects memory and concurrency with pre-spawn connection capping (`503 Service Unavailable` + `Retry-After: 1`), bounded HTTP/1.1 Keep-Alive (up to 64 requests/connection, 5s idle read timeout), request & gzip decompression body caps (`413 Payload Too Large`), and login/API rate limits (`429`).
- Accelerates concurrent reads with an `(mtime, len)`-validated in-memory `RwLock` cache holding shared `Arc<ForgeStore>` snapshots (zero deep-clone on reads, lock-free `GET` REST/Web UI dispatch, direct JSON streaming, `TCP_NODELAY`, and single-buffer HTTP response writes; verified under 256 concurrent reads + 16 interleaved writes and 5-minute mixed endurance soak with **`0.0 kB` RSS growth** and `p95: 1.52ms → 1.18ms`; [Round 1 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) · [final stress receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)).
- Control self-hosted registration and audit retention via `ARKS_DISABLE_REGISTRATION=1`, `ARKS_DEFAULT_REGISTER_ROLE`, and `ARKS_AUDIT_MAX_ENTRIES`.
- **Crash-safe atomic persistence:** All 68 Web UI write paths (`ForgeStoreTx`, 60-thread stress) plus `arks-lease`, loose objects, LFS uploads, credentials wallet, and `authorized_keys` use unique sibling atomic write-and-rename transactions (verified under 32-thread `arks-lease`/`arks-object` and 16-thread LFS contention; [atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json) · [Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)).
- **All-in-one soak, Keep-Alive soak, CVE-zero & SBOM:** Clean-room Docker verification exercises `arks serve` with TLS, SSH, Web UI, and Git LFS under a 128-request all-in-one soak (`fd_delta: 0`, [soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json)) and a 256-request HTTP/1.1 Keep-Alive soak (`fd_delta: 0`, [Round 2 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129064500-v1-6-0-perf-round2/receipt.json)), backed by nightly clean-room regression, `0/135` (`0/140` on `v1.3.2`+) OSV.dev CVE scanning, and CycloneDX SBOM generation (`.github/workflows/nightly-cleanroom.yml`).
- **Overload, 10k-monorepo, endurance soak & chaos hardening (6/6 PASS · 0 open findings):** Cgroup-capped Docker runs (`--cpus=1.5`, `--memory=512m`) verified 5× concurrency backpressure (`1,090/1,090` `503 Retry-After: 1`, atomic pre-spawn cap, `fd_delta=0`), Slowloris cumulative header-timeout eviction (`ARKS_HTTP_HEADER_TIMEOUT_SECS`, default `10s`, **48/48** HTTP `408`), a 340-client mixed Forge/Push/LFS/SSH storm (`0` lost updates), 10,002-file monorepo cap (`63.1 MiB` peak RSS, `diff --stat` `0.91×` Git), `SIGKILL` ×3 crash persistence (`86/86`, `orphan_tmps=0`), `ENOSPC` safe fail-closed, `RLIMIT_NOFILE=128` transient `EMFILE` backoff survival, 10 live `SIGHUP` reloads (`5,623/5,623` HTTP 200), and a 5-minute sustained mixed soak (**46,898/46,898** HTTP 200, `1,308` Forge writes, `0` lost updates, `0.0 kB` RSS growth, `fd_delta=0`). Full receipts and charts: [Stress & resilience](../resilience/) ([final receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)).

## Next

[Stress & resilience](../resilience/) [Self-host](../self-host/) [Ports](../ports/) [Forge security & auth](../forge-security/) [REST API reference](../rest-api/)
