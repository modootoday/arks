---
id: plan:root/20261128201000
title: v0.9.0 Round 4 session revocation & LFS write guard delivery plan (K1–K2)
status: archived
created: 2026-11-28T20:10:00Z
updated: 2026-11-28T20:10:00Z
tags: [plan, v0-9-0, round4]
rel:
  implements:
    - sot:root/v0-9-0-round4-session-revocation-and-lfs-write-guard
---

# v0.9.0 Round 4 delivery plan (K1–K2)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v0-9-0-round4-session-revocation-and-lfs-write-guard]] and this plan first.
2. **Wave 1 (K1 Implementation & E2E Wiring):**
   - `crates/arks-server/src/web_ui/multi_repo.rs`: prune revoked `arks_gsess_*` sessions and sync user credential/role updates in `sync_global_auth_into_repo`; purge logged-out session across child repos on `POST /logout`; treat `PUT /info/lfs/*` as `is_write = true`.
   - `crates/arks-server/src/serve.rs`: treat `PUT /info/lfs/*` as `is_git_write = true`.
   - E2E test `serve_v090_round4_global_logout_revocation_and_lfs_write_guard` in `serve_web_ui_cli.rs`.
3. **Wave 2 (K2 Clean-Room Verification):** Run `verify/scripts/run-v090-round4-cleanroom.sh` in `arks-verify-m1:0.1.0`, land receipt in `.spec/evidence/`, promote SoT to `Claimed (Docker)`, update `docs/completion.md`.
