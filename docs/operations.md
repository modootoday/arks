---
title: Operations & deploy
description: Production deployment templates, Prometheus /metrics, /healthz, zero-downtime config reload, and backup/restore for arks serve
nav_order: 63
interactive_widget: serve-builder
sections:
  - boundary
  - templates
  - observability
  - reload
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

<div id="arks-serve-builder" class="arks-widget"></div>

The repository includes ready-to-adapt operational templates under [`deploy/`](https://github.com/modootoday/arks/tree/main/deploy):

| File | Purpose |
|------|---------|
| `deploy/docker-compose.yml` | Containerized `arks serve --root` stack with persistent volume |
| `deploy/Caddyfile` | Automatic HTTPS reverse proxy with HSTS and `base_path` support |
| `deploy/nginx.conf` | nginx reverse proxy with streaming Git/LFS body handling |
| `deploy/systemd/arks-serve.service` | Hardened Linux systemd unit with graceful shutdown |
| `deploy/backup-restore.sh` | Consistent repository and forge metadata backup/restore script |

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

## Graceful shutdown, soak verification, and SBOM

- Sends clean shutdown draining active connections on `SIGTERM` / `SIGINT`.
- Protects memory and concurrency with built-in request body limits (`413`), rate limits (`429`), and overload shedding (`503`).
- Control self-hosted registration and audit retention via `ARKS_DISABLE_REGISTRATION=1`, `ARKS_DEFAULT_REGISTER_ROLE`, and `ARKS_AUDIT_MAX_ENTRIES`.
- **Crash-safe atomic persistence:** All 68 Web UI write paths and `authorized_keys` updates use atomic write-and-rename transactions (`ForgeStoreTx`, verified under 60-thread heterogeneous stress with 0 lost updates; [atomic store receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json)).
- **All-in-one soak, CVE-zero & SBOM:** Clean-room Docker verification exercises `arks serve` with TLS, SSH, Web UI, and Git LFS simultaneously under a 128-request soak (`fd_delta: 0`, steady RSS; [soak receipt](https://github.com/modootoday/arks/blob/main/.spec/evidence/20261129020000-v1-1-0-edge-parity-soak/receipt.json)), backed by nightly clean-room regression, `0/135` OSV.dev CVE scanning, and CycloneDX SBOM generation (`.github/workflows/nightly-cleanroom.yml`).

## Next

[Self-host](../self-host/) [Ports](../ports/) [Forge security & auth](../forge-security/) [REST API reference](../rest-api/)
