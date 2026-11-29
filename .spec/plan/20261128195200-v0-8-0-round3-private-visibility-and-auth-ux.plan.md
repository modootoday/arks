---
id: plan:root/20261128195200
title: v0.8.0 Round 3 private repository visibility & auth UX delivery plan (J1–J3)
status: archived
created: 2026-11-28T19:52:00Z
updated: 2026-11-28T19:52:00Z
tags: [plan, v0-8-0, round3]
rel:
  implements:
    - sot:root/v0-8-0-round3-private-visibility-and-auth-ux
---

# v0.8.0 Round 3 delivery plan (J1–J3)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v0-8-0-round3-private-visibility-and-auth-ux]] and this plan first.
2. **Wave 1 (J1–J2 Implementation & E2E Wiring):**
   - `crates/arks-server/src/web_ui/auth_api.rs`: `enforce_read_visibility`, gated `/repos/*` & `/api/v1/*` reads.
   - `crates/arks-server/src/web_ui/mod.rs`: enforce `enforce_read_visibility` on all private repo Web UI GET routes.
   - `crates/arks-server/src/web_ui/multi_repo.rs`: filter private repos on `/` and `/search`, add `totp` input to root `/login`, repo-local RBAC fallback on `/settings/repo/delete`.
   - E2E test `serve_v080_round3_private_visibility_web_rest_search_and_login_2fa` in `serve_web_ui_cli.rs`.
3. **Wave 2 (J3 Clean-Room Verification):** Run `verify/scripts/run-v080-round3-cleanroom.sh` in `arks-verify-m1:0.1.0`, land receipt in `.spec/evidence/`, promote SoT to `Claimed (Docker)`, update `docs/completion.md`.
