---
id: sot:root/v0-3-0-adoption-and-self-hosted-forge
title: v0.3.0 adoption ergonomics and complete self-hosted forge (A1–A8)
status: active
created: 2026-11-28T15:35:00Z
updated: 2026-11-28T15:35:00Z
tags: [sot, v0-3-0, adoption, ux, self-host-forge, multi-repo, rbac, webhooks, releases, inline-review, jq, completion, doctor]
rel:
  depends_on:
    - sot:root/v0-2-0-scope-expansion
    - sot:root/arks-self-host-server
    - sot:root/arks-cli-personality-factory
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261128153500-v0-3-0-adoption-and-self-hosted-forge.plan.md
---

# v0.3.0 adoption ergonomics and complete self-hosted forge (A1–A8)

Version **0.2.0** (**Verified (Docker)** — verified in `arks-verify-m1:0.1.0` clean-room image; receipt: `.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/receipt.json`).

Normative specification for eliminating real-world adoption friction across all 5 user personas
(Everyday Git/IDE developers, `gh` power users, Self-Hosted Team operators, AI Agent sandboxes,
and First-time installers) by natively implementing GitHub-class forge capabilities inside the
single `arks` binary with zero stock `git`/`gh` subprocesses and zero external CDNs.

Executable delivery plan: [[plan:root/20261128153500]].

---

## 1. Epics (A1–A8)

| Epic | Wave | Surface | Target crate(s) | Status |
|------|------|---------|-----------------|--------|
| **A1** | Wave 1 | IDE-compatible `git --version` (`git version 2.39.5.arks.<ver>`), product-grade `--help`, `arks completion`, `arks shim`, `arks doctor`, Reftable compat warning | `arks` | **Verified (Docker)** |
| **A2** | Wave 1 | `arks-hub` clean stderr, pure-Rust `--jq` query filter, guided OAuth Device Flow + self-hosted Device Authorization endpoints | `arks-hub`, `arks-server` | **Verified (Docker)** |
| **A3** | Wave 2 | Human-readable UTC + relative timestamps, full-text code content `grep` search, rich GFM (tables, tasklists, `#id`/SHA autolinks), browser Web File Editor, responsive nav + `@mention` notifications | `arks-server` | **Verified (Docker)** |
| **A4** | Wave 3 | Self-hosted multi-user accounts, session cookies (`HttpOnly; SameSite=Lax`), RBAC (`admin`/`maintainer`/`reader`), CSRF checks, self-service SSH keys & PAT tokens, unified Web UI + REST `/api/v1/` ForgeStore | `arks-server` | **Verified (Docker)** |
| **A5** | Wave 4 | Full PR lifecycle (`POST /pulls/new`, draft/title/body/base picker) + inline line-by-line diff review comments + resolve | `arks-server` | **Verified (Docker)** |
| **A6** | Wave 4 | Self-hosted Releases + binary asset upload/download (SHA-256), Webhooks (HMAC-SHA256 + delivery logs), Branch Protection Rules UI, Async Actions Runner (background thread + live log stream + cancel) | `arks-server` | **Verified (Docker)** |
| **A7** | Wave 5 | Multi-repository hosting (`arks serve --root <repos_dir>`) with Dashboard, Web "New Repository" creation, and `/<repo>/...` Web UI + Git Smart HTTP + LFS routing; `~/.ssh/config` Host alias/IdentityFile resolver; `arks lfs install`; onboarding installers & persona guides | `arks-server`, `arks-remote`, `arks`, `docs/`, `scripts/` | **Verified (Docker)** |
| **A8** | Wave 6 | Authoritative Docker clean-room verification gate (`verify/scripts/run-v030-adoption-cleanroom.sh`) and `.spec/evidence/20261128170000-v0-3-0-adoption-cleanroom/` receipt | `verify/`, `.spec/evidence/` | **Verified (Docker)** |

---

## 2. Normative Requirements

### 2.1 Global invariants
1. **Single binary:** All CLI, forge, and server features dispatch from the single `arks` binary.
2. **Zero stock `git`/`gh` spawning:** Product paths MUST NEVER spawn stock `git` or `gh`.
3. **Zero external CDN:** All Web UI CSS/JS/SVG stays embedded with strict `CSP: default-src 'self'; script-src 'self'`.
4. **Fail-closed security:** Local Actions execution stays disabled by default (`403`); when user accounts exist, state-mutating Web UI routes require an authenticated session or valid PAT/Basic auth with appropriate role.
5. **No release cut without owner authorization.**

### 2.2 IDE & Onboarding Compatibility (A1–A2)
- Under `git` personality (`ARKS_PERSONALITY=git` or `argv0 == git`), `--version` MUST output `git version 2.39.5.arks.<crate_version>` so IDEs (VS Code, JetBrains, Lazygit) checking `git >= 2.20` succeed. Under `arks` personality, `--version` outputs `arks version <crate_version>`.
- `arks --help` and `arks serve --help` MUST present clean user-facing documentation without internal Specfold IDs or outdated stub claims.
- `arks completion <bash|zsh|fish|powershell>` MUST emit valid shell completion scripts to stdout.
- `arks shim <install|uninstall|status> [--dir <path>]` MUST manage `git`/`gh` symlinks safely without overwriting non-arks binaries unless `--force` is passed.
- `arks doctor [--json]` MUST inspect PATH, active personality, global Git config, SSH agent/config, TLS CA, and current repository format (files/reftable/LFS).
- Pure-Rust `--jq` MUST evaluate common selectors (`.`, `.key`, `.a.b`, `.[]`, `.[N]`, `.[].key`, `length`, `keys`).

### 2.3 Self-Hosted Forge Completeness (A3–A7)
- **Unified ForgeStore:** Web UI (`:8080`) and `/api/v1/*` JSON endpoints MUST read/write the same atomic `<git_dir>/arks-forge/store.json`.
- **Self-Hosted OAuth Device Flow:** `arks serve` MUST expose `/login/device/code`, `/login/device`, and `/login/oauth/access_token` (RFC 8628) so `arks auth login --web` works against self-hosted instances without GitHub.com.
- **Multi-Repo Hosting (`--root <dir>`):** `arks serve --root <dir>` MUST discover repositories under `<dir>`, render a root dashboard at `/`, allow creating bare repositories via `POST /new-repo`, and route `/<repo>/...` cleanly for Web UI, Git Smart HTTP, and Git LFS without path traversal.
- **Browser Web File Editor:** Editing/creating a file via `/edit/<rev>/<path>` or `/new/<rev>` MUST write valid Git blob/tree/commit objects into `arks-repo` and advance `refs/heads/<rev>` via atomic CAS.
- **Webhooks:** MUST sign payloads with `HMAC-SHA256` (`X-Arks-Signature-256: sha256=<hex>`) and record delivery status/timestamp in `ForgeStore`.
- **Async Actions:** `POST /actions/run` (when opted in) MUST execute on a background thread with cancellation (`POST /actions/runs/<id>/cancel`) and incremental log viewing (`GET /actions/runs/<id>/stream`).
