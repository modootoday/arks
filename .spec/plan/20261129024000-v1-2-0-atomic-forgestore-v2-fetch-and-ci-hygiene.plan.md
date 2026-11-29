---
id: plan:root/20261129024000
title: Full atomic ForgeStore, Protocol v2 fetch pack parsing & CI hygiene plan (Q1–Q3)
status: active
created: 2026-11-29T02:40:00Z
updated: 2026-11-29T02:40:00Z
tags: [plan, verified, atomic-store, protocol-v2, ci-hygiene]
rel:
  implements:
    - sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene
---

# Full atomic ForgeStore, Protocol v2 fetch pack parsing & CI hygiene plan (Q1–Q3)

1. **Wave 0 (Spec-First):** Merge SoT [[sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene]] and this plan first.
2. **Wave 1 (Q1 + Q2 Implementation & Tests):**
   - `crates/arks-server/src/web_ui/store.rs`: add `ForgeStore::try_update` (returns `Result<T, E>`, persists only on `Ok`).
   - Migrate all 68 remaining `store.save(` call sites across `auth_api.rs`, `forge_extras.rs`, `forge.rs`, `actions.rs`, `polish.rs`, `admin_2fa.rs`, `multi_repo.rs`, `projects_wiki.rs`, and `enterprise.rs` to atomic `ForgeStore::update` / `ForgeStore::try_update`.
   - Add 60-thread heterogeneous concurrent write E2E test in `crates/arks/tests/serve_web_ui_cli.rs`.
   - Implement Protocol v2 `fetch` packfile response parsing in `crates/arks-remote/src/fetch.rs` with unit tests.
3. **Wave 2 (Q3 Authoritative Docker Clean-Room Gate, Nightly CI Hygiene & Promotion):**
   - Add `verify/scripts/run-v120-atomic-store-v2-cleanroom.sh` enforcing 0 direct `store.save(` calls outside `store.rs`/tests, running `arks-remote` v2 fetch tests, `arks-server` tests, and 60-thread heterogeneous stress E2E in Docker `arks-verify-m1:0.1.0`.
   - Land receipt in `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/`.
   - Upgrade `.github/workflows/nightly-cleanroom.yml` actions (`checkout@v5`) and add Q1–Q3 clean-room gate; promote SoT to **Verified (Docker)** and update `docs/completion.md`.
