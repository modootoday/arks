---
id: plan:root/20261128193500
title: v0.7.0 Round 2 hardening, Forge UI wiring, and CI/agent REST APIs delivery plan (H1–H5)
status: archived
created: 2026-11-28T19:35:00Z
updated: 2026-11-28T19:35:00Z
tags: [plan, v0-7-0, round2]
rel:
  implements:
    - sot:root/v0-7-0-round2-hardening-and-parity
---

# v0.7.0 Round 2 delivery plan (H1–H5)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v0-7-0-round2-hardening-and-parity]] and this plan first.
2. **Wave 1 (H1–H4 Implementation & E2E Wiring):**
   - `crates/arks-server/src/web_ui/auth_api.rs`: archived guard in `enforce_write_rbac`, `GET /repos/{o}/{r}/actions/runs`, `GET /api/v1/leases`, `DELETE /api/v1/leases/<name>`.
   - `crates/arks-server/src/ssh_serve.rs`: archived repo guard before `receive_pack_stream_as`.
   - `crates/arks-server/src/serve.rs`: emit `Strict-Transport-Security` when `X-Forwarded-Proto: https` or TLS is active.
   - `crates/arks-server/src/web_ui/diff.rs`: visible `.patch` download link on `/commit/<oid>`.
   - `crates/arks-server/src/web_ui/forge.rs`: custom merge message input, Edit PR form, Edit Comment form.
   - `crates/arks-server/src/web_ui/multi_repo.rs`: root dashboard top navigation & search header.
   - `crates/arks/src/cmd/log_cmd.rs`: `should_use_color(None)` ANSI yellow commit headers.
   - Unit + E2E tests in `serve_web_ui_cli.rs` and `onboarding_cli.rs`.
3. **Wave 2 (H5 Clean-Room Verification):** Run `verify/scripts/run-v070-round2-cleanroom.sh` in `arks-verify-m1:0.1.0`, land receipt in `.spec/evidence/`, promote SoT to `Claimed (Docker)`, update `docs/completion.md`.
