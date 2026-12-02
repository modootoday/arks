---
id: sot:root/post-ga-maintenance-and-tech-radar
title: Post-GA maintainability, test determinism, and upstream tech radar
status: active
created: 2026-11-29T12:30:00Z
updated: 2026-12-02T17:55:00Z
tags: [maintenance, ops, security, osv, msrv, git-pin, tech-radar, determinism, multi-branch]
verify: manual
rel:
  depends_on:
    - sot:root/autonomous-operation
    - sot:root/clean-room-git-pin-advance
    - sot:root/release-symmetry-precheck
    - sot:root/product-verification-clean-room
    - sot:root/public-surface
    - sot:root/multi-line-maintenance-and-session-topology
    - adr:root/20261130113500
  governs:
    - .spec/plan/20261129123000-post-ga-maintenance-and-tech-radar.plan.md
    - .spec/research/20261129123000-git-pin-advance-2-39-5-to-2-56-gap-baseline.research.md
    - .github/workflows/upstream-radar.yml
    - scripts/upstream-tech-radar.py
    - crates/arks-server/src/ssh_serve.rs
---

# Post-GA maintainability, test determinism, and upstream tech radar

Version **0.3.0**. Normative specification for post-GA maintenance operations after `v1.0.0` GA
(maintenance mode per [[sot:root/autonomous-operation]] §11). Maximizes long-term maintainability,
eliminates flaky loopback test races, and provides automated weekly multi-branch visibility
across every active release line declared in `.github/release-lines.json` ([[sot:root/multi-line-maintenance-and-session-topology]])
for upstream Git, GitHub CLI (`gh`), Rust/MSRV, OSV vulnerability, and crates.io dependency drift
without violating clean-room verification honesty.

## 1. Upstream Tech Radar (weekly multi-branch automated observability)

Workflow `.github/workflows/upstream-radar.yml` (weekly schedule + `workflow_dispatch` on `main`)
resolves every active `cve_scan: true` branch from `.github/release-lines.json` via
`scripts/port-control.py matrix`, checks out each line independently, and invokes
`scripts/upstream-tech-radar.py` (stdlib-only Python 3, zero external secrets) to publish a
consolidated central Markdown Job Summary, per-line 30-day JSON/Markdown artifacts, and (on
scheduled CVE findings) a central `security-tracking` GitHub issue covering five signals:

1. **Upstream Git & `gh` surface continuity:** records current runner `git --version`,
   `gh --version`, and clean-room pinned `verify/images.lock.json` versions, then runs
   `verify/scripts/run-symmetry-latest-inventory.sh` (`ARKS_INVENTORY_MODE=latest`) to detect any
   new built-in `git` subcommands, `git-daemon` long options, or top-level `gh` commands missing
   from the living CSVs.
2. **Rust toolchain & MSRV health:** records pinned `rust-toolchain.toml` channel, workspace MSRV
   (`Cargo.toml` `rust-version = "1.89"` unified across `main`, `v1.0`, and `v2.0`), effective
   locked MSRV across `Cargo.lock` (detecting any transitive drift), and latest stable `rustc`
   release from upstream release metadata, and verifies `cargo check --locked --workspace` compiles
   cleanly under the effective locked MSRV.
3. **Zero-CVE OSV security posture (fail-closed):** queries live OSV.dev (`/v1/querybatch`) across
   every crate and version resolved in `Cargo.lock`. Any unaddressed vulnerability (`cve_count > 0`)
   MUST fail the workflow run so security remediation is never silently ignored.
4. **Direct dependency freshness (advisory):** surveys crates.io latest stable versions for direct
   workspace dependencies declared in root `Cargo.toml` (`[workspace.dependencies]`), providing
   major-version awareness alongside weekly grouped Dependabot PRs (`.github/dependabot.yml`).
5. **Pin-advance tracking:** explicitly contrasts clean-room pin (`verify/images.lock.json`,
   currently Git `2.39.5`) against runner latest Git so maintainers can plan deliberate pin
   advances under [[sot:root/clean-room-git-pin-advance]].

## 2. Honesty invariants (normative)

1. **Telemetry ≠ Verification:** A green `upstream-radar.yml` run proves zero OSV CVEs on
   `Cargo.lock`, MSRV compilation, and `untracked=0` inventory continuity. It NEVER replaces
   Docker clean-room receipts ([[sot:root/product-verification-clean-room]]) and NEVER claims a
   newer stock Git version is verified.
2. **No silent pin advance:** `upstream-radar.yml` MUST NOT auto-edit `verify/images.lock.json`.
   Advancing the clean-room Git pin strictly follows the 6 ordered steps in
   [[sot:root/clean-room-git-pin-advance]] (starting with the Step-1 gap audit baseline in
   [[research:root/20261129123000]]).
3. **Zero secrets & zero product subprocess leakage:** `scripts/upstream-tech-radar.py` is a
   maintainer ops script under `scripts/` and uses unauthenticated public APIs (`api.osv.dev`,
   `crates.io`, `static.rust-lang.org`) plus local oracle binaries; product crates MUST NEVER
   invoke `git`, `gh`, or network telemetry.

## 3. Loopback test determinism

In-process server test helpers (including `crates/arks-server/src/ssh_serve.rs`
`spawn_loopback_ssh`) MUST pass an already-bound `std::net::TcpListener` directly to the serving
loop rather than binding an ephemeral port, dropping the listener, re-binding inside a spawned
thread, and sleeping a fixed interval. Eliminating the port-drop TOCTOU window prevents
intermittent `ConnectionRefused` flakes under macOS and loaded CI runners.

## 4. Verification

1. `cargo fmt --all -- --check`, `cargo clippy -p arks-server --all-targets -- -D warnings`, and
   `cargo test -p arks-server --test fuzz_resilience` pass without flakiness.
2. `python3 scripts/upstream-tech-radar.py --help` and a live `workflow_dispatch` run of
   `.github/workflows/upstream-radar.yml` on `main` succeed, asserting OSV CVE count `0`,
   MSRV `1.89` `--locked` compile pass (`0` drifting crates), and `untracked=0` inventory
   continuity.
3. `verify/images.lock.json` remains unchanged at Git `2.39.5` until a full clean-room pin-advance
   re-prove is explicitly executed.
