---
id: plan:root/20261129040000
title: OAuth Device Flow auth/CSRF, zero-unwrap hygiene & Node 24 CI plan (T1–T3)
status: archived
created: 2026-11-29T04:00:00Z
updated: 2026-11-29T04:00:00Z
tags: [plan, verified, oauth, csrf, security, ci-node24]
rel:
  implements:
    - sot:root/v1-4-0-oauth-device-auth-and-ci-node24
---

# OAuth Device Flow auth/CSRF, zero-unwrap hygiene & Node 24 CI plan (T1–T3)

1. **Wave 0 (Spec-First) — DONE (PR #191):** Merged SoT [[sot:root/v1-4-0-oauth-device-auth-and-ci-node24]] and this plan first.
2. **Wave 1 (T1 + T2 Implementation & Regression Tests) — DONE (PR #192):**
   - `crates/arks-server/src/web_ui/auth_api.rs`: hardened `handle_device_approve` with `verify_csrf_if_mutating` + mandatory `resolve_actor` (`401` anonymous) when accounts exist, binding `approved_user` strictly to the authenticated actor.
   - `crates/arks-server/src/web_ui/code.rs`: replaced the final non-test `.unwrap()` with `let Some(ch) = ... else { break; };`.
   - `crates/arks/tests/serve_web_ui_cli.rs`: updated wave3 device approval call to pass authenticated cookie + `_csrf`, and added 25th E2E suite `serve_v140_device_approval_auth_csrf_and_no_impersonation` (25/25 PASS across Ubuntu/macOS/Windows CI).
3. **Wave 2 (T3 Docker Clean-Room Gate, Node 24 Artifact Actions & Promotion) — DONE:**
   - Upgraded `actions/upload-artifact@v5` → `@v7` and `actions/download-artifact@v5` → `@v8` across workflows.
   - Added `verify/scripts/run-v140-oauth-device-auth-and-ci-cleanroom.sh`, ran in Docker `arks-verify-m1:0.1.0`, landed receipt in `.spec/evidence/20261129041500-v1-4-0-oauth-device-auth-ci/`, wired into `nightly-cleanroom.yml`, promoted SoT to **Verified (Docker)**, and updated `docs/completion.md`.
