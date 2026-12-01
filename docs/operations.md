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
| `Dockerfile` | Multi-stage source container build for `arks serve` |
| `deploy/Dockerfile.release` | Prebuilt multi-arch runtime container image (`ubuntu:24.04`, non-root `arks` user) |
| `deploy/docker-compose.yml` | Containerized `arks serve --root` stack with persistent volume |
| `deploy/Caddyfile` | Automatic HTTPS reverse proxy with HSTS and `base_path` support |
| `deploy/nginx.conf` | nginx reverse proxy with streaming Git/LFS body handling |
| `deploy/systemd/arks-serve.service` | Hardened Linux systemd unit |
| `deploy/backup-restore.sh` | Offline repository and forge metadata backup/restore script (stop `arks serve` first for a consistent snapshot) |

Prebuilt multi-arch server images (`linux/amd64`, `linux/arm64`, non-root `arks` user, build-provenance attested) publish directly to GHCR on `v*` releases:

```bash
docker pull ghcr.io/modootoday/arks:latest
```

## Health checks and Prometheus metrics

```bash
# Liveness probe:
curl -fsS http://127.0.0.1:8080/healthz

# Prometheus scrape endpoint:
curl -fsS http://127.0.0.1:8080/metrics
```

Configure Prometheus to scrape `/metrics` on your internal interface only, and route `/healthz` to your load balancer or systemd watchdog.

## Zero-downtime configuration reload

`arks serve` supports dual-bind overlap across HTTP, SSH, and forge modules when reloading configuration managed by `arks serve config`:

```bash
# Inspect or update server configuration:
arks serve config show

# Trigger zero-downtime reload on Unix (SIGHUP):
kill -HUP "$(pidof arks)"
```

On Windows (where `SIGHUP` is unavailable), `arks serve` monitors the config file modification time and rebinds automatically (verified in Windows CI).

## Shutdown, soak verification, and SBOM

- **Shutdown:** On `SIGTERM` or `SIGINT` the process exits without draining in-flight connections; connection draining is not implemented yet. Stop traffic at the reverse proxy before restarting.
- **Traffic and memory caps:** The server enforces pre-spawn connection limits (`503` with `Retry-After: 1`), bounded HTTP/1.1 Keep-Alive (64 requests per connection, 5s idle timeout), body and gzip caps (`413`), and login rate limits (`429`).
- **Lock-free read cache:** An `(mtime, len)`-validated `RwLock` cache serves shared `Arc<ForgeStore>` snapshots without deep copies. It uses `TCP_NODELAY` and single-buffer HTTP writes. Under a 5-minute mixed soak, it held **`0.0 kB` RSS growth** and `1.18ms` p95 latency ([Round 1 receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129060000-v1-5-0-perf-round1/receipt.json) · [stress receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129164822-v1-2-0-final-s1-s6-zero-findings/receipt.json)).
- **Access controls:** Set `ARKS_DISABLE_REGISTRATION=1`, `ARKS_DEFAULT_REGISTER_ROLE`, and `ARKS_AUDIT_MAX_ENTRIES` to control signups and audit retention.
- **Crash-safe writes:** All 68 Web UI write paths use `ForgeStoreTx` mutex transactions. Leases, loose objects, LFS uploads, credentials, and `authorized_keys` use unique sibling atomic writes ([atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json)).
- **Soak checks and SBOM:** Docker runs verify TLS, SSH, Web UI, and LFS in a 128-request soak (`fd_delta=0`) plus a 256-request Keep-Alive soak (`fd_delta=0`). Nightly CI also runs OSV CVE scans and CycloneDX SBOM builds ([soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json)).
- **Overload and chaos hardening:** Cgroup-capped Docker runs (`1.5` CPUs, `512 MiB` RAM) passed **6/6** suites with **0** findings. Tests covered 5× backpressure (`503`), Slowloris eviction (`408`), a 340-client storm (`0` lost updates), a 10,002-file monorepo (`63.1 MiB` RSS), `SIGKILL` ×3, `ENOSPC`, `EMFILE` backoff, and 10 live `SIGHUP` reloads. Full details: [Stress & resilience](../resilience/).

## Next

[Stress & resilience](../resilience/) [Self-host](../self-host/) [Forge security & auth](../forge-security/) [REST API reference](../rest-api/)
