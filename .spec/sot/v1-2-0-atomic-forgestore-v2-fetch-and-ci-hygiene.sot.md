---
id: sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene
title: Full atomic ForgeStore transactions, Protocol v2 fetch pack parsing, and CI hygiene (Q1–Q3)
status: active
created: 2026-11-29T02:40:00Z
updated: 2026-11-29T03:02:00Z
tags: [sot, verified, atomic-store, concurrency, protocol-v2, ci-hygiene]
rel:
  depends_on:
    - sot:root/v1-1-0-edge-parity-verified-and-production-soak
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129024000-v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene.plan.md
---

# Full atomic ForgeStore transactions, Protocol v2 fetch pack parsing, and CI hygiene (Q1–Q3)

Version **1.0.0** (**Verified (Docker)** — authoritative receipt `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json`, `in_docker: true`, `zero_non_atomic_forgestore_saves: true`, `overall: PASS`).

Normative specification eliminating all remaining non-atomic `ForgeStore::load` → `save()` write
races across `arks-server`, adding Git Wire Protocol v2 `fetch` packfile response parsing in
`arks-remote`, and clearing Node 20 deprecation warnings from nightly CI.

Executable delivery plan: [[plan:root/20261129024000]].

---

## 1. Epics (Q1–Q3)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **Q1** | Eliminated all 68 remaining non-atomic `ForgeStore::load` → `save()` read-modify-write paths across `arks-server/src/web_ui/*.rs` via RAII per-repo mutex transactions (`ForgeStoreTx` / `ForgeStore::lock_mut` + consuming `commit()`); restricted `ForgeStore::save` to `#[cfg(test)]` (compile-time 0 non-atomic saves); proved 0 lost updates with 60-thread heterogeneous concurrent E2E suite (20 issues + 20 comments + 20 releases) | `crates/arks-server/src/web_ui/*.rs`, `crates/arks/tests/serve_web_ui_cli.rs` | **Verified (Docker)** |
| **Q2** | Implemented Git Wire Protocol v2 `fetch` packfile response parsing (`acknowledgments` / `shallow-info` / `wanted-refs` / `packfile` / `ready` + `Packet::Delim` / `Packet::ResponseEnd`) in `arks-remote/src/fetch.rs` with unit test | `crates/arks-remote/src/fetch.rs` | **Verified (Docker)** |
| **Q3** | Upgraded `actions/checkout@v5` and added Q1–Q3 gate in `.github/workflows/nightly-cleanroom.yml`, ran authoritative Docker clean-room gate (`verify/scripts/run-v120-atomic-store-v2-cleanroom.sh`), landed receipt in `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/`, and updated `docs/completion.md` | `.github/workflows/nightly-cleanroom.yml`, `verify/scripts/`, `docs/completion.md` | **Verified (Docker)** |

---

## 2. Normative Requirements

1. **Zero non-atomic ForgeStore writes:** Every production mutating handler in `crates/arks-server/src/web_ui/` MUST perform read-modify-write inside `ForgeStore::lock_mut` + `commit()` or `ForgeStore::update` holding the per-repo mutex across `load_unlocked → mutate → sync_all → atomic rename`.
2. **Heterogeneous concurrency proof:** A 60-thread concurrent E2E suite performing simultaneous issue creates, comments, and releases MUST persist 100% of writes with zero lost updates.
3. **Protocol v2 packfile parsing:** `arks-remote/src/fetch.rs` MUST cleanly parse Protocol v2 `fetch` responses containing `Packet::Delim` section separators, `packfile\n` header, sideband pack data, and `Packet::ResponseEnd` terminator.
4. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**

---

## 3. Clean-Room Verification Evidence

- Receipt: `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/receipt.json`
- Summary: `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/summary.txt`
- Venue: Docker `arks-verify-m1:0.1.0` (`in_docker: true`), stock `git version 2.39.5`, `rustc 1.99.1`, `overall: PASS`.
