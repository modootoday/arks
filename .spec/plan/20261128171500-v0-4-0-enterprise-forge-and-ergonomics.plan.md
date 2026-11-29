---
id: plan:root/20261128171500
title: v0.4.0 enterprise forge and ergonomics 6-wave delivery plan (B1–B8)
status: archived
created: 2026-11-28T17:15:00Z
updated: 2026-11-28T17:15:00Z
tags: [plan, v0-4-0, enterprise-forge, multi-repo, totp, audit, artifacts, migrate]
rel:
  governed_by:
    - sot:root/v0-4-0-enterprise-forge-and-ergonomics
---

# v0.4.0 6-Wave Delivery Plan (B1–B8)

Governed by [[sot:root/v0-4-0-enterprise-forge-and-ergonomics]].

| Wave | Branch | Epics | Acceptance Gate |
|------|--------|-------|-----------------|
| **Wave 0** | `agy/spec/v040-enterprise-forge-sot` | SoT + Plan | Spec-first PR merged on `main` |
| **Wave 1** | `agy/feat/v040-wave1-p0-forge-fixes` | **B1–B2** | Multi-repo link rewrite, Smart HTTP unified auth, header user/logout + `_csrf`, live webhook dispatcher, PR verdicts + branch protection enforcement E2E + 3-OS CI |
| **Wave 2** | `agy/feat/v040-wave2-concurrency-ops-actions` | **B3** | `ForgeStore` lock, multi-repo global auth + SSH routing, browser file delete/upload & branch/tag create, Actions auto-trigger + PR status badge E2E + 3-OS CI |
| **Wave 3** | `agy/feat/v040-wave3-cli-migrate-deploy` | **B4** | CLI fuzzy typo suggestions, TTY color/pager, PR/Issue templates, self-host OAuth guidance, `arks migrate`, `deploy/` ops templates + 3-OS CI |
| **Wave 4** | `agy/feat/v040-wave4-scale-agents-orgs` | **B5** | Pagination/sorting, PR conflict guide, `/agents` multi-agent dashboard, orgs/private visibility/collaborators, notifications mark-read & watch E2E + 3-OS CI |
| **Wave 5** | `agy/feat/v040-wave5-audit-artifacts-search-2fa` | **B6–B7** | Audit log + `/admin`, Actions artifacts, multi-repo cross-repo `/search`, pure-Rust RFC 6238 TOTP 2FA (with RFC 4226/6238 KAT) E2E + 3-OS CI |
| **Wave 6** | `agy/verify/v040-enterprise-cleanroom` | **B8** | Docker `arks-verify-m1:0.1.0` clean-room gate ALL PASS + `.spec/evidence/` receipt + SoT `Claimed (Docker)` promotion + `docs/completion.md` |
