---
id: plan:root/20261129024000
title: Full atomic ForgeStore, Protocol v2 fetch pack parsing & CI hygiene plan (Q1–Q3)
status: archived
created: 2026-11-29T02:40:00Z
updated: 2026-11-29T03:02:00Z
tags: [plan, verified, atomic-store, protocol-v2, ci-hygiene]
rel:
  implements:
    - sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene
---

# Full atomic ForgeStore, Protocol v2 fetch pack parsing & CI hygiene plan (Q1–Q3)

1. **Wave 0 (Spec-First) — DONE (PR #184):** Merged SoT [[sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene]] and this plan first.
2. **Wave 1 (Q1 + Q2 Implementation & Tests) — DONE (PR #185):**
   - `crates/arks-server/src/web_ui/store.rs`: added `ForgeStoreTx` RAII per-repo mutex guard (`ForgeStore::lock_mut` + consuming `commit()`) and gated `ForgeStore::save` with `#[cfg(test)]`.
   - Migrated all 68 remaining `store.save(` call sites across all 9 `web_ui/*.rs` modules to atomic `ForgeStoreTx` transactions (`0` non-atomic saves remain in production).
   - Added 23rd E2E suite `serve_v120_heterogeneous_60_thread_atomic_store_zero_lost_updates` (20 issues + 20 comments + 20 releases concurrently, 0 lost updates).
   - Implemented Protocol v2 `fetch` packfile response parsing in `crates/arks-remote/src/fetch.rs` with unit test.
3. **Wave 2 (Q3 Authoritative Docker Clean-Room Gate, Nightly CI Hygiene & Promotion) — DONE:**
   - Executed `verify/scripts/run-v120-atomic-store-v2-cleanroom.sh` inside Docker `arks-verify-m1:0.1.0` (`overall: PASS`) and landed `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/`.
   - Upgraded `.github/workflows/nightly-cleanroom.yml` (`actions/checkout@v5` + Q1–Q3 clean-room gate); promoted SoT to **Verified (Docker)** and updated `docs/completion.md`.
