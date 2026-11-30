---
title: Self-host with arks
description: Run a self-hosted arks forge with only arks — git remotes plus forge API in one serve process
nav_order: 42
sections:
  - what
  - commands
  - journey
  - bind
  - ports
  - auth
  - vs
  - honesty
  - web-ui
  - {c: cta, name: next}
---

# Self-host with arks

You can host an **independent arks forge** with the **same** `arks` CLI — git remotes **and** a forge API for PRs/issues — no separate server product, and no need to run `git` or `gh` underneath.

This is the **arks product self-host** story: localhost, intranet (LAN), and optionally the internet (WAN). Stock `git-daemon` flag parity is related but **not** the same story. Forge **client** ops are **flat** on the same binary (`arks pr`, `arks issue`, … — like `gh` without a second CLI).

## What arks does

- Speaks git-compatible clone / fetch / push on claimed transports
- Runs a **single** `arks serve` process that can listen for **HTTP, SSH, and forge API** together (product default)
- Auth for remotes aligns with stock Git: **HTTP Basic** + **HTTPS/TLS** for HTTP; **SSH keys** for SSH
- Forge API auth is for `arks hub` talking to the forge module — not a substitute for Git remote auth
- Never spawns `git` or `gh` on product paths

## Commands (product surface)

```text
arks serve [--no-http] [--no-ssh] [--no-forge] [listener flags…] <directory>
arks serve config show|set|path|validate|sync …
```

| Command | Role |
|---------|------|
| `arks serve` | Hosting umbrella — **default enables HTTP + SSH + forge API** |
| `arks serve --no-ssh` | Omit in-process SSH |
| `arks serve --no-http` | Omit HTTP git |
| `arks serve --no-forge` | Git transports only |
| `arks serve config …` | Self-host **server** config (not `arks config`, not hub client config) |
| `arks serve-http` | **Transitional** HTTP-git spelling; not a permanent alias |
| `arks daemon` | `git://` TCP daemon (top-level; weak/no auth; **not** the GitHub-like story) |
| `arks pr` / `issue` / `auth` / … | **Flat client** forge ops (peer: `gh`) |
| `arks hub …` | **Transitional** forward to flat leaves — not day-to-day UX |
| `arks hub serve` | **Transitional** thin alias toward `arks serve` forge — not the primary host start |
| `arks upload-pack` / `arks receive-pack` | Stdio pack peers (ops SSHD today) |

There is **no** `arks self-host` command. Nested `arks serve http` / `serve ssh` / `serve forge` verbs are **not** the primary surface (flags won).

## Target journey

```text
# one host process (self-hosted arks forge)
arks serve /path/to/repos

# clients (merged git + gh surface)
arks clone http://host/repo.git          # or stock git
arks pr list --host http://host          # flat forge client
```

## Bind: localhost, LAN, WAN

| Reach | What you do | What arks owns |
|-------|-------------|----------------|
| Localhost | Default loopback-friendly demos | Git wire / forge API on enabled modules |
| LAN | Bind to a LAN address (or all interfaces) + open the host firewall | Same |
| WAN | Bind + firewall + **HTTPS/TLS in front** (HTTP) and/or SSH keys + firewall | Wire after traffic arrives |

**Ops owns:** firewall rules, DNS, TLS certificates, reverse proxies. Prefer HTTPS for HTTP off localhost. **In-process TLS** is clean-room verified ([TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls)); ops reverse-proxy remains a valid deploy pattern. arks does **not** claim “safe on the open internet by default.”

## Ports (normative vs demo)

Prefer **IANA / Git-documented** ports in operator-facing clone URLs when you can bind them or put an ops front in front. Unprivileged loopback demos may use higher ports — those are **alternates**, not “more standard” Git ports.

| Surface | Normative target | Demo / alternate | Why the alternate |
|---------|------------------|------------------|-------------------|
| SSH git | **22** | **2222** | Non-root bind (`<1024` needs privilege) or host `sshd` already owns 22 |
| HTTP git | **80** | **8080** | Same unprivileged-bind reason |
| HTTPS | **443** | Ops TLS front | Prefer reverse-proxy TLS off localhost |
| `git://` (`arks daemon`) | **9418** | — | Already the registered git-daemon default |
| Forge API | **3920** | configurable | arks-local convention (not an IANA Git port) |

Today’s process listen defaults stay loopback-friendly demos (**8080** HTTP, **2222** SSH, **9418** daemon, **3920** forge) so demos do not require privileged bind. Docs and `--help` treat **22 / 80 / 443 / 9418** as the product story. See the [self-host specification](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-self-host-server.sot.md) and [port standards research](https://github.com/modootoday/arks/blob/main/.spec/research/20261111055609-git-transport-standard-ports.research.md).

## Auth (Git remote vs forge client)

- **HTTP git path:** HTTP Basic when configured; prefer **HTTPS/SSL/TLS** via operator-terminated TLS off-localhost.
- **SSH path:** public keys / `authorized_keys`-style expectations. In-process SSH under `arks serve` is clean-room verified for OpenSSH ChaCha wire and stock `git clone ssh://` end-to-end ([SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110235116-claimed-ssh)); bind failures fail closed. Ops SSHD + `upload-pack`/`receive-pack` remains a valid alternate.
- **Forge API & Web UI:** tokens / `arks auth …` against the forge base URL; HTTPS remote client end-to-end ([HTTPS client receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233655-claimed-hub-https)) and local forge-in-serve hosting end-to-end ([self-host forge receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e)) are clean-room verified. Production auth and forge hardening — PBKDF2 password hashing, CSPRNG tokens, mandatory CSRF checks, strict admin RBAC, real HTTP/HTTPS webhook delivery, a unified `/repos` API, and async local Actions runs — is Docker clean-room verified ([production hardening receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom)).
- **Fail-closed:** if an enabled module is unavailable or unready, `arks serve` exits cleanly rather than silently degrading. Use `--no-ssh` / `--no-forge` when you want a narrower transport set.
- **`git://` (`arks daemon`):** typically unauthenticated, no SSL — prefer `arks serve` when auth matters.

## Versus other surfaces

| | Self-host (`arks serve`) | `arks daemon` | Flat forge client |
|--|--------------------------|---------------|------------------|
| Job | Self-hosted forge (git + arks forge API) | Match `git-daemon` flags | `arks pr` / `issue` / … (peer: `gh`) |
| Required for git alias? | No (server bar) | No | No |
| Separate binary? | No | No | No |

## Honesty

Wire transports (smart HTTP, dumb HTTP, SSH stdio, `git://`) and configured HTTP Basic auth are backed by clean-room receipts:

- **In-process SSH:** verified with stock `git clone ssh://` ([SSH receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110235116-claimed-ssh)); `arks serve ssh-smoke [--git-pack]` is a separate local listener diagnostic ([smoke receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261125031425-claimed-smoke)).
- **In-process TLS & HTTPS forge client:** verified end-to-end ([TLS receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233652-claimed-tls), [HTTPS client receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233655-claimed-hub-https); never spawns `gh`).
- **Zero-downtime config reload (`arks serve config`):** verified across HTTP, SSH, and forge listeners via `SIGHUP` on Unix ([HTTP](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261110233659-claimed-rebind), [SSH](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111092000-claimed-rebind-ssh), [forge](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111092000-claimed-rebind-forge)) and file-mtime reload on Windows (covered by `windows-2025` CI).
- **Forge API under `arks serve`:** local hosting end-to-end is verified ([self-host forge receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261111011425-self-host-forge-e2e)); a dedicated multi-host LAN/WAN end-to-end harness remains a scaffold. Full specification: [arks-self-host-server](https://github.com/modootoday/arks/blob/main/.spec/sot/arks-self-host-server.sot.md).

## Embedded Web UI & deploy templates

`arks serve` also includes an embedded forge Web UI and ready-to-adapt operator deployment templates under [`deploy/`](https://github.com/modootoday/arks/tree/main/deploy):

- **Deployment templates:** `deploy/docker-compose.yml`, `deploy/Caddyfile`, `deploy/nginx.conf`, `deploy/systemd/arks-serve.service`, and `deploy/backup-restore.sh` (ops-owned reverse-proxy TLS and backup patterns).
- **Embedded Web UI & API routes (Docker clean-room verified):** first-user `/register` RBAC bootstrap, login rate limiting, global logout session revocation across child repos, multi-repo dashboard (`--root`), private-repo visibility enforcement (`401` across Web/REST/dashboard/search), archived-repo write guard (`403` across HTTP/REST/SSH/LFS `PUT`), repo deletion, `/agents` session view & leases API/unlock, `/admin` audit log (retention cap & export), `/healthz`, `/metrics`, `/robots.txt`, HSTS & security headers, RFC 6238 TOTP 2FA (QR & recovery), secrets, `.tar.gz`/`.patch` & commit `.patch` downloads, web file edit/delete, draft PRs, Atom feeds, cross-repo code search, Actions runs API/live logs/rerun/artifacts, unified `/repos` REST writes, PR reviews/templates, and real webhooks — verified with stock `git 2.39.5` live interop ([enterprise receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128180000-v0-4-0-enterprise-cleanroom), [production hardening receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128190000-v0-5-0-hardening-cleanroom), [UI & enforcement receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128193000-v0-6-0-cleanroom), [round-2 hardening receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128200000-v0-7-0-cleanroom), [private-visibility receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128201500-v0-8-0-cleanroom), [session-revocation receipt](https://github.com/modootoday/arks/tree/main/.spec/evidence/20261128203000-v0-9-0-cleanroom)). See [Quickstart & Migration](../quickstart-migration/) for launch examples.

## Next

[Ports](../ports/) · [Daemon](../daemon/) · [Forge client](../arks-hub/) · [Completeness](../completion/) · [Getting started](../getting-started/) · [Quickstart & migration](../quickstart-migration/) · [Limits](../limits/) · [Git vs arks](../git-vs-arks/)
