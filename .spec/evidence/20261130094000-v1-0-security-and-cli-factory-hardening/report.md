# v1.0 Maintenance Branch Security, Core & Adaptive CLI Hardening — Final Convergence Report

- **Generated (UTC):** `2026-11-30T09:40:00Z`
- **Target branch:** `v1.0` (`191c09c`)
- **Scope boundary:** Strict `v1.0` 18-crate Git-compat GA domain (`0` `v2.0` Kinetic crates, files, verbs, or REST routes)
- **Overall verdict:** **PASS (all 5 exit criteria verified in Docker clean-room)**

## Merged Wave Trail (`--base v1.0`)

| Wave | PR | Merge Commit | Scope |
|-----:|---:|--------------|-------|
| Wave 1 | #279 | `a909fec` | `x25519-dalek` / `ed25519-dalek` 3.0 (`curve25519-dalek 5.1.0`), pure-Rust `sealed_box`, unprivileged Docker `daemon_cli` |
| Wave 2 | #282 | `1e0fcba` | Core atomic refs/locks, lease path traversal fail-closed, worktree config, duplicate tree rejection, `core.hooksPath`, `push --mirror` |
| Wave 3 | #283 | `507b3ef` | 7-layer Adaptive `CommandFactory`, SSOT `CommandRegistry`, `arks help --json`, live `completion`/typo suggestions, user-output cleanup |
| Wave 4 | #284 | `9ffc13c` | Cookie JSON `_csrf`, RFC 9112 HTTP smuggling `400` rejection, zero-panic SSH/index/pack/reftable/artifact parsers, pure `v1.x` OpenAPI 3.1.0 |
| Wave 5 | #285 | `191c09c` | CI docs-only fast-pass, Drift Checks #13-#16, 44px mobile CSS ergonomics, 0-warning `v1.0` public surface |

## Authoritative Verification Matrix

| Gate | Venue | Measured Result | Verdict |
|------|-------|-----------------|---------|
| Boundary & Crate Audit | Local repo | `18` crates preserved; `0` Kinetic crates/files/routes; `16` pure `v1.x` OpenAPI paths | **PASS** |
| Live Supply-Chain Audit | `api.osv.dev` (`querybatch`) | **`0 / 140` CVEs** (`RUSTSEC-2026-0620` eliminated; `curve25519-dalek 5.1.0`) | **PASS** |
| `v1.0` CLI UX & Factory SSOT | Docker (`arks-stress:latest`) | `in_docker=true`, **6/6 PASS**, `catalog_counts={arks: 105, git: 67, gh: 42}`, `0` Kinetic leakage | **PASS** |
| Overload, 10k Monorepo, Chaos & 5m Soak (`S1`-`S6`) | Docker cgroup (`--memory 512m`) | **6/6 PASS, `0` open findings** (`S1` 100/100; `S2` 48/48 Slowloris `408`, `fd_delta=0`; `S3` 0 lost writes; `S4` 10,002 files `0.17x-0.87x`; `S5` SIGKILL/ENOSPC/NOFILE=128/SIGHUP; `S6` 46,750 HTTP 200, 0 lost updates, `fd_delta=0`) | **PASS** |
| 24-Workload Large-Scale Benchmark | Docker cgroup (`--cpus 2 --memory 768m --assert-targets`) | **`23/24` `<= 1.00x` Git 2.43.0**, **`0` `> 1.20x`**, **`0.69x`** geomean, **`0.98x`** pack size (`637 KB` vs `653 KB`), **`22688 kB`** peak RSS, `git fsck` + `verify-pack` OK | **PASS** |
| Packaging & Public Surface Drift | Local workspace | `cargo package --workspace --locked --allow-dirty --no-verify` **18/18 PASS**; `public-surface-drift-check.py --strict` **0 errors / 0 warnings** | **PASS** |
