---
id: plan:root/20261128153500
title: v0.3.0 adoption ergonomics and complete self-hosted forge delivery plan (Waves 1–6)
status: archived
created: 2026-11-28T15:35:00Z
updated: 2026-11-28T15:35:00Z
tags: [plan, v0-3-0, adoption, self-host-forge]
rel:
  depends_on:
    - sot:root/v0-3-0-adoption-and-self-hosted-forge
---

# v0.3.0 Delivery Plan (Waves 1–6)

Governing SoT: [[sot:root/v0-3-0-adoption-and-self-hosted-forge]].

| Wave | PR Lane | Scope | Exit Gate |
|------|---------|-------|-----------|
| **Wave 1** | `L-cli` | A1 + A2: IDE `git --version`, clean `--help`, `arks completion`, `arks shim`, `arks doctor`, Reftable compat warning, `--jq` filter, stderr cleanup | Unit + CLI integration tests + 3-OS CI |
| **Wave 2** | `L-serve` | A3: Human UTC/relative timestamps, code content `grep` search, rich GFM (tables/tasklists/`#id`/SHA), browser Web File Editor, responsive nav + `@mention` notifications | `serve_web_ui_cli` E2E + 3-OS CI |
| **Wave 3** | `L-serve` | A4 + A2-server: Multi-user accounts, session cookies, RBAC, CSRF checks, SSH keys & PAT self-service UI, self-hosted OAuth Device Flow endpoints, unified `/api/v1/` REST routes | `serve_web_ui_cli` E2E + 3-OS CI |
| **Wave 4** | `L-serve` | A5 + A6: PR creation & inline line-by-line diff comments, Releases & asset upload/download, Webhooks (HMAC-SHA256 + delivery logs), Branch Protection UI, Async Actions Runner + stream + cancel | `serve_web_ui_cli` E2E + 3-OS CI |
| **Wave 5** | `L-serve` | A7: Multi-repo `arks serve --root <dir>` + Dashboard + Web `POST /new-repo`, `~/.ssh/config` parser, `arks lfs install`, `scripts/install.{sh,ps1}`, persona quickstart docs | Integration tests + 3-OS CI |
| **Wave 6** | `L-verify` | A8: Docker clean-room verification (`arks-verify-m1:0.1.0`), `.spec/evidence/` receipt, SoT status promotion to `Claimed (Docker)` | Docker clean-room PASS + 3-OS CI |
