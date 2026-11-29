---
id: plan:root/20261128181000
title: v0.5.0 production hardening, security, unified forge API, and CLI ergonomics delivery plan (C1–C8)
status: archived
created: 2026-11-28T18:10:00Z
updated: 2026-11-28T18:10:00Z
tags: [plan, v0-5-0, hardening, security, unified-forge, cli-ergonomics]
rel:
  governed_by:
    - sot:root/v0-5-0-production-hardening-and-unified-forge
---

# v0.5.0 Delivery Plan (Waves 0–6, Epics C1–C8)

Executable wave plan implementing all 32 P0–P3 items defined in
[[sot:root/v0-5-0-production-hardening-and-unified-forge]].

| Wave | Branch | Epics | Items Covered | Verification |
|------|--------|-------|---------------|--------------|
| **Wave 0** | `agy/docs/v050-hardening-sot` | Spec-First | SoT + Plan | `Public surface` + `History` CI |
| **Wave 1** | `agy/server/v050-p0-security-auth` | C1–C2 | #1, #2, #3, #4, #5, #18 | `arks-server` unit tests + `serve_web_ui_cli` E2E + 3-OS CI |
| **Wave 2** | `agy/server/v050-p0-forge-ssh-actions` | C3 | #6, #7, #8, #9 | Webhook HTTP test, unified `/repos/` API test, SSH auto-keys, async Actions E2E + 3-OS CI |
| **Wave 3** | `agy/server/v050-p1-ops-2fa-archives` | C4 | #11, #13, #14, #15, #16, #17 | TOTP QR/recovery, edit/delete, secrets/env, rate-limit/413, `/healthz`/`/metrics`, `.tar.gz`/`.zip`/`.patch` + 3-OS CI |
| **Wave 4** | `agy/cli/v050-p1-p2-cli-ergonomics` | C5 | #10, #12, #23, #26 | Color/pager in `status`/`diff`/`log`, self-host `auth login`, `migrate --from-url`, `doctor --fix`, `completion --install` + 3-OS CI |
| **Wave 5** | `agy/server/v050-p2-p3-enterprise-polish` | C6–C7 | #19–#22, #24–#25, #27–#32 | Repo/profile settings, PR Draft/Squash, `/agents` unlock, SSH RSA/ECDSA, split logs, live poll/rerun, reactions/preview, shortcuts/mobile, Atom/OG, audit export, graceful shutdown + 3-OS CI |
| **Wave 6** | `agy/verify/v050-hardening-cleanroom` | C8 | Docker clean-room gate & receipt | `arks-verify-m1:0.1.0` PASS receipt + SoT promotion + `docs/completion.md` |
