---
id: sot:root/v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene
title: Full atomic ForgeStore transactions, Protocol v2 fetch pack parsing, and CI hygiene (Q1–Q3)
status: active
created: 2026-11-29T02:40:00Z
updated: 2026-11-29T02:40:00Z
tags: [sot, verified, atomic-store, concurrency, protocol-v2, ci-hygiene]
rel:
  depends_on:
    - sot:root/v1-1-0-edge-parity-verified-and-production-soak
    - sot:root/product-verification-clean-room
  governs:
    - .spec/plan/20261129024000-v1-2-0-atomic-forgestore-v2-fetch-and-ci-hygiene.plan.md
---

# Full atomic ForgeStore transactions, Protocol v2 fetch pack parsing, and CI hygiene (Q1–Q3)

Version **0.1.0** (**Design** — not Claimed/Verified until implementation + 3-OS CI + Docker clean-room receipts land).

Normative specification eliminating all remaining non-atomic `ForgeStore::load` → `save()` write
races across `arks-server`, adding Git Wire Protocol v2 `fetch` packfile response parsing in
`arks-remote`, and clearing Node 20 deprecation warnings from nightly CI.

Executable delivery plan: [[plan:root/20261129024000]].

---

## 1. Epics (Q1–Q3)

| Epic | Scope | Target crate(s) / paths | Status |
|------|-------|-------------------------|--------|
| **Q1** | Eliminate all 68 remaining non-atomic `ForgeStore::load` → `save()` read-modify-write paths across `arks-server/src/web_ui/*.rs` via atomic per-repo mutex transactions (`ForgeStore::update` / `ForgeStore::try_update`); enforce 0 direct `store.save(` calls outside `store.rs` and unit tests; prove zero lost updates with a 60-thread heterogeneous concurrent write E2E suite | `crates/arks-server/src/web_ui/*.rs`, `crates/arks/tests/serve_web_ui_cli.rs` | **Design** |
| **Q2** | Git Wire Protocol v2 `fetch` packfile response parsing (`acknowledgments` / `shallow-info` / `wanted-refs` / `packfile` sections + `Packet::Delim` / `Packet::ResponseEnd`) in `arks-remote/src/fetch.rs` with unit tests | `crates/arks-remote/src/fetch.rs` | **Design** |
| **Q3** | Upgrade deprecated Node 20 actions in `.github/workflows/nightly-cleanroom.yml`, run authoritative Docker clean-room gate (`verify/scripts/run-v120-atomic-store-v2-cleanroom.sh`), land receipt in `.spec/evidence/20261129030000-v1-2-0-atomic-store-v2/`, and update `docs/completion.md` | `.github/workflows/nightly-cleanroom.yml`, `verify/scripts/`, `docs/completion.md` | **Design** |

---

## 2. Normative Requirements

1. **Zero non-atomic ForgeStore writes:** Every production mutating handler in `crates/arks-server/src/web_ui/` MUST perform read-modify-write inside `ForgeStore::update` or `ForgeStore::try_update` holding the per-repo mutex across `load_unlocked → mutate → sync_all → atomic rename`.
2. **Heterogeneous concurrency proof:** A 60-thread concurrent E2E suite performing simultaneous issue creates, comments, PRs, and labels/releases MUST persist 100% of writes with zero lost updates.
3. **Protocol v2 packfile parsing:** `arks-remote/src/fetch.rs` MUST cleanly parse Protocol v2 `fetch` responses containing `Packet::Delim` section separators, `packfile\n` header, sideband pack data, and `Packet::ResponseEnd` terminator.
4. **Single binary, zero external CDN, zero `git`/`gh` spawns, zero `gix`/`celir`.**
