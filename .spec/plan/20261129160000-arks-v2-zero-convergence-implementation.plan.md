---
id: plan:root/20261129160000
title: arks v2.0 Zero-Convergence Implementation Plan — concrete crate/module waves (Wave 0..Wave 7) and iterative defect-to-zero execution loop
status: done
created: 2026-11-29T16:00:00Z
updated: 2026-11-29T19:02:00Z
tags: [plan, v2, implementation, zero-convergence, goal-directive, kinetic, clean-room, bottom-up, waves, gates, verified]
verify: manual
rel:
  depends_on:
    - research:root/20261129153000
    - adr:root/20261129153000
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - plan:root/20261129153000
    - sot:root/autonomous-operation
    - sot:root/agy-automated-development
    - sot:root/crate-architecture
    - sot:root/product-verification-clean-room
---

# `arks v2.0` Zero-Convergence Implementation Plan (`Wave 0` .. `Wave 7`)

**Execution philosophy:** Iterative **Zero-Convergence Engineering** — the proven delivery pattern that brought `arks v1.0–v1.7` to `185/185 Verified (0 Partial)`, `0 Deferred`, `0 OSV CVEs`, `0 production .unwrap()`, and `0 unreasoned diffs`. Every wave implements a concrete bottom-up vertical slice, hunts down all defects via adversarial/oracle/clean-room tests, and loops until **every defect/gap counter in the Zero-Convergence Vector ($\vec{Z}$) converges to `0`** before advancing.

---

## 1. Dedicated `v2.0` Branch Topology & Zero-Convergence Invariant Vector ($\vec{Z} = \vec{0}$)

**Branch isolation (owner directive):**
- **`main`** stays strictly frozen on `v1.x` GA production (zero `v2.0` commits pushed or merged to `main` during `Wave 0..Wave 7`).
- **`v2.0`** is the dedicated long-lived integration branch for `arks v2.0`.
- Every wave (`Wave 0..Wave 7`) branches from **`origin/v2.0`** onto a task-scoped topic branch **`agy/<lane>/v200-<slug>`**, runs `agy-governance-check.py gate --base origin/v2.0`, and merges into **`v2.0`** via Pull Request (`gh pr create --base v2.0 ...`, merge commit) after 3-OS CI and Docker clean-room receipts pass.
- Promoting `v2.0` to `main` or tagging `v2.0.0` is strictly **Level A2 (Owner-Only)** after `G49` passes with $\vec{Z} = \vec{0}$.

`arks v2.0` is **NOT DONE** until **ALL TEN** measurable counters below equal **`0`** simultaneously on **`v2.0`** with committed Docker clean-room receipts:

| # | Counter | Exact Zero-Convergence Bar | Measurement Authority |
|---|---------|----------------------------|-----------------------|
| **Z1** | `ip_license_violations` | **`0`** GPL/LGPL/AGPL crates, **`0`** `gix`, **`0`** CELIR, **`0`** `git`/`gh` product spawns, **`0`** code copied/translated from `jj` or `sapling` | `G40` CI license/SPDX & subprocess scanner (`Cargo.lock` + `crates/`) |
| **Z2** | `v1_regressions` | **`0`** regressions across `185/185` CLI, `1,852/1,852` options, `171/171` hub, `37/37` daemon, `19/19` journeys, `27/27` serve E2E, `6/6` v1.7.0 oracle | Existing `v1.x` Docker clean-room suites + 3-OS CI |
| **Z3** | `git_fsck_and_pollution` | **`0`** `git fsck --full --strict` failures and **`0`** synthetic `.jjconflict-*` or non-standard tree entries across all Kinetic & conflicted commits | `G41` 1,000-op randomized interleave oracle |
| **Z4** | `stubs_and_partials` | **`0`** `todo!()`, `unimplemented!()`, `NotImplemented`, or `Partial` rows across the `v2.0` matrix | Static AST/grep scan + `v2.0` feature verification matrix |
| **Z5** | `unwrap_and_lint_defects` | **`0`** production `.unwrap()`/`expect()` panics in new/modified `crates/arks-kinetic`, `arks-revset`, `arks-vfs`, `arks-server/src/web_ui`; **`0`** `clippy -D warnings` or Windows cross-check errors | `cargo fmt` + `cargo clippy --workspace --all-targets -- -D warnings` + Windows cross-check |
| **Z6** | `algebraic_invariant_failures` | **`0`** property-test failures on signed-multiset conflict cancellation, revert identity, lazy subtree skip, and descendant resolution propagation | `G42` property & fuzz suite |
| **Z7** | `concurrency_races_and_leaks` | **`0`** lost operations in 64-process `K-Journal` storm, **`0`** push-race rejects in 32-agent `push --onto`, **`0`** cross-sandbox leaks in 100-agent spawn, **`0`** `fd_delta` / `.tmp` residue | `G42`, `G44`, `G46`, `G48` stress harnesses |
| **Z8** | `security_and_cve_findings` | **`0`** OSV.dev CVEs in `Cargo.lock`, **`0`** CSP/XSS/CSRF/SSRF/RBAC DAST failures on `arks ui` & Headless Commit API, **`0`** secret-quarantine bypasses | `G43`, `G47`, `G48`, `upstream-radar.py` OSV batch query |
| **Z9** | `unverified_v2_gates` | **`0`** unverified gates across `G40–G49` (every gate has a committed `.spec/evidence/<ts>-<gate>/receipt.json` with `overall: PASS`) | Docker clean-room (`arks-verify-m1:0.1.0`) + `nightly-cleanroom.yml` |
| **Z10** | `governance_and_ci_defects` | **`0`** broken Specfold links, **`0`** Hangul in tracked files, **`0`** failing 3-OS CI or Nightly CI jobs, **`0`** orphan `agy/*` branches | `agy-governance-check.py gate --base origin/v2.0` + live GitHub Actions green |

---

## 2. Per-Wave Zero-Convergence Inner Loop (mandatory for every wave)

Execute this exact loop for every wave (`Wave 0` .. `Wave 7`):

1. **Step 0 Sweep:** Fetch `origin/v2.0` and `origin/main`; inspect open PRs targeting `v2.0`; create dedicated topic branch `agy/<lane>/v200-<slug>` from `origin/v2.0`.
2. **Room-B Clean-Room Implementation:** Read ONLY `.spec/` and `arks` codebase (NEVER `jj`/`sapling` source). Implement bottom-up (inner crates → outer crates → CLI/UI) with zero stubs and zero `.unwrap()` on production paths.
3. **Host Fast Gate:** Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, Windows `x86_64-pc-windows-gnu` check (when touching OS/platform code), and `G40` license/subprocess check.
4. **Adversarial Defect Hunt (Converge Local Defects → 0):** Actively try to break the wave (fuzz malformed inputs, interleave stock `git`, spawn multi-process races, test empty/unborn/symlink/conflict/crash recovery). Fix every discovered defect at root cause and repeat Step 3–4 until `local_defects == 0`.
5. **Authoritative Docker Clean-Room Gate (`G4x`):** Run the wave's clean-room script inside `arks-verify-m1:0.1.0` against stock `git 2.39.5` (sole Docker runner; halt cleanly on host OOM). If ANY assertion fails, fix root cause and re-run until `overall: PASS`; commit scrubbed receipt under `.spec/evidence/`.
6. **Governance Gate + PR (`--base v2.0`) + 3-OS CI + Merge to `v2.0`:** Run `python3 verify/scripts/agy-governance-check.py gate --base origin/v2.0`, push topic branch, open PR targeting **`--base v2.0`** in the same turn with Parallel Lease header + Verification evidence, wait for 3-OS CI green, and merge into `v2.0` (merge method `merge`). NEVER push `main` or tags, NEVER publish releases. If 3-OS CI fails, fix root cause in the same PR.
7. **Post-Merge Counter Re-Audit:** Pull merged `origin/v2.0`, re-evaluate $\vec{Z}$ for this wave. If any counter in this wave is `> 0`, open a targeted convergence fix PR (`agy/fix/v200-w<N>-<defect>` → `--base v2.0`). Advance to `Wave N+1` ONLY when `Wave N` defect count `== 0`.

---

## 3. Concrete Wave-by-Wave Implementation Blueprint (`Wave 0` .. `Wave 7`)

### Wave 0 — Spec Canonization, `v2.0` Branch Plumbing & Clean-Room IP/License Gate (`G40`)
- **Base branch:** `v2.0` (created cleanly from `origin/main`) · **Topic Branch:** `agy/gov/v200-kinetic-ip-gate` · **Lane:** `L-gov` · **Level:** `A0` (separate `A1` PR if modifying `.github/workflows/`)
- **Deliverables:**
  - Verify all 5 clean-room design & implementation specs (`research:root/20261129153000`, `adr:root/20261129153000`, `sot:root/arks-v2-nextgen-kinetic-architecture`, `plan:root/20261129153000`, `plan:root/20261129160000`) are landed on `v2.0`.
  - Lock Open Decisions `OD-1`..`OD-5` defaults (unless owner overrides in prompt): `OD-1` opt-in Kinetic on `init` / default-on for `ws spawn` & `sandbox`; `OD-2` optional `Arks-Change-Id` trailer; `OD-3` `--features vfs` optional crate; `OD-4` zero-Node embedded SVG/Canvas UI; `OD-5` keep `2.39.5` non-regression oracle.
  - Add `verify/scripts/check-v2-cleanroom-license.py` verifying: (a) workspace crates declare `Apache-2.0 OR MIT`, (b) `cargo metadata` contains `0` GPL/LGPL/AGPL, `0` `gix*`, `0` `celir*` packages, (c) `crates/` contains `0` product `Command::new("git"|"gh")` calls.
  - Update `verify/scripts/agy-governance-check.py` (on `v2.0`) to recognize `v2.0` alongside `main` as a protected long-lived integration base branch (never flagged as an orphan branch by `sweep`).
- **Exit Gate:** `G40` PASS + `agy-governance-check.py gate --base origin/v2.0` PASS + `v1.x` baseline green (`Z1 = 0`, `Z2 = 0`).

### Wave 1 — Inner Core Engine: `K-Store` + `K-Merge` + `K-Journal` (`G41`, `G42`)
- **Branch:** `agy/feat/v200-w1-arks-kinetic-core` · **Lane:** `L-core` · **Level:** `A0` (note: touches `Cargo.toml` hot file — keep sole PR)
- **New Crate:** `crates/arks-kinetic` (Ring 4–5; depends ONLY on `arks-hash`, `arks-oid`, `arks-object`, `arks-store`, `arks-refs`, `arks-index`, `arks-repo`, `thiserror`, `tempfile`).
- **Concrete Modules:**
  - `src/lib.rs`, `src/error.rs`, `src/format.rs`: `.git/arks/v2/format` feature header + atomic unique `.tmp` write helper (`sync_all` + `rename`).
  - `src/envelope.rs`: 128-bit `ChangeUid` (UUIDv7/random + Crockford Base32 short-prefix resolver), `MutationEdge`, `ProvenanceHeader`, `KineticEnvelope` canonical binary/JSON codec, `Arks-Change-Id` trailer parse/emit, deterministic synthetic `ChangeUid` for stock-`git` commits.
  - `src/store.rs`: `KineticStore` managing `.git/arks/v2/{kmeta,conflicts,attestations}`, hidden GC keep-refs (`refs/arks/v2/keep/*`), and `reconcile_external_git()` detecting external `git` ref/HEAD mutations.
  - `src/conflict.rs`: `ConflictExpr<T>` odd-length alternating signed multiset (`p_0, b_1, p_1, ...`), `flatten()`, `simplify()` (exact `+X - X` cancellation), `SameChangePolicy::{Accept, Strict}`, lazy OID-short-circuit recursive tree merger, blob hunk lattice over `arks`'s zero-alloc Myers `xdiff`, and **Clean Git Materialization Projection** (writes standard diff3 conflict markers into valid Git blobs/trees — ZERO `.jjconflict-*` directories!).
  - `src/resolvers.rs`: `.arks/resolvers.toml` registry + built-in deterministic resolvers (sorted line-set / JSON key-merge / Cargo-style manifest hook).
  - `src/journal.rs`: `OpId`, `ViewId`, `RepoView`, `Operation`, lock-free atomic multi-head commits (`journal/heads/<op_oid>`), deterministic CRDT 3-way view join (with first-class Ref Conflict & Divergent Change representation), `op_log`, `undo`/`redo`/`op_revert`/`op_restore`/`load_at_op`, and bounded `gc_journal(retention)` checkpoint compaction.
- **Verification & Clean-Room Gates:**
  - Unit + property-based tests (cancellation, revert identity, lazy subtree, 64-thread & 64-process concurrent op-log stress).
  - `verify/scripts/run-g41-dual-plane-fsck.sh` (**`G41`**): 1,000 randomized interleaved `arks` Kinetic + stock `git 2.39.5` ops (including conflicted rebases/merges) → `git fsck --full --strict` PASS + `0` `.jjconflict-*` trees.
  - `verify/scripts/run-g42-algebraic-mvcc-stress.sh` (**`G42`**): algebraic laws + 64-process lock-free op-log convergence + `gc-journal` recovery.
- **Exit:** `Z3 = 0`, `Z6 = 0`, Wave 1 `Z4 = Z5 = Z7 = 0`, `G41` & `G42` receipts committed.

### Wave 2 — `K-DAG`, `arks-revset`, `K-Flow` CLI & `arks-lease v2` (`G43`)
- **Branch:** `agy/feat/v200-w2-kdag-revset-kflow` · **Lane:** `L-cli` (after Wave 1 merges) · **Level:** `A0`
- **New Crate:** `crates/arks-revset` (Ring 5; depends ONLY on `arks-kinetic`, `arks-repo`, `arks-oid`):
  - `lexer.rs`, `ast.rs`, `parser.rs`, `fileset.rs`, `optimizer.rs`, `eval.rs` supporting all operators (`@`, `x-`, `x+`, `::x`, `x::`, `x..y`, `x::y`, `|`, `&`, `~`) and predicates (`trunk()`, `mutable()`, `immutable()`, `heads()`, `roots()`, `conflicts()`, `divergent()`, `mine()`, `author()`, `description()`, `file()`, `bookmark()`, `change()`, `agent()`, `verified()`, `unverified()`, `leased()`).
- **Extensions to `crates/arks-kinetic`:**
  - `src/dag.rs`: `K-DAG` topological generation + post-order `[entry, exit]` interval index + changed-path Bloom filters (`O(1)` ancestry tests; incremental update).
  - `src/absorb.rs`: clean-room hunk-origin blame attribution across mutable stack ancestors + non-blocking automatic descendant restack.
  - `src/snapshot.rs`: Guarded Auto-Snapshotting (`10 MiB` default size fence, built-in secret-pattern quarantine, `.git/HEAD` build-system stabilization).
- **Extensions to `crates/arks-lease`:**
  - `src/intent.rs`: Scoped Intent Leases (`path:<prefix>`, `change:<uid>`) bound to `K-Journal` epoch tokens.
- **Extensions to `crates/arks` (native `arks` personality ONLY — `git`/`gh` personalities untouched!):**
  - `crates/arks/src/cmd/kinetic/` (`mod.rs`, `sl.rs`, `draft.rs`, `amend.rs`, `absorb.rs`, `split_fold.rs`, `compose.rs`, `undo_op.rs`, `conflict.rs`, `converge.rs`, `mode.rs`):
    `arks kinetic enable|status`, `arks sl`, `arks draft`, `arks next`/`prev`, `arks amend --to`, `arks absorb [-n]`, `arks split`/`fold`, `arks compose`, `arks converge`, `arks undo [--preview|-i]`, `arks redo`, `arks op log|restore|revert`, `arks conflict list|inspect --json`, global `--at-op <op>`.
- **Clean-Room Gate (`G43`):**
  - `verify/scripts/run-g43-kinetic-ux-and-personality-isolation.sh`: proves full `K-Flow` journeys, secret quarantine block, size fence, `.git/HEAD` stability, `arks-lease v2` conflict prevention, AND re-runs `v1.7.0` 1:1 stock-Git oracle under `ARKS_PERSONALITY=git` confirming **`0` regressions**.

### Wave 3 — `K-Scale`: In-Memory Workspaces, OS CoW, FS-Watcher & Optional `arks-vfs` (`G44`, `G45`)
- **Branch:** `agy/feat/v200-w3-kscale-workspaces-vfs` · **Lane:** `L-core` · **Level:** `A0` (separate `A1` PR if adding optional OS FUSE crate dependency)
- **Concrete Modules:**
  - `crates/arks-kinetic/src/mem_ws.rs` (**Tier 1A**): Headless In-Memory Workspace over `arks-store` (virtual tree overlay, read/write/patch/diff/commit in RAM, `0 B` working-tree disk, `<5ms` spawn target).
  - `crates/arks-kinetic/src/cow_ws.rs` (**Tier 1B**): OS-native block-cloning (`FICLONE` Linux, `clonefile` macOS, ReFS Windows, clean fallback copy) + `.arks/profiles/*.toml` versioned sparse profile parser & cone projector.
  - `crates/arks-kinetic/src/dirstate_v2.rs` (**Tier 3**): hierarchical directory Merkle cache (`O(changed files)` stat/snapshot) + lightweight OS FS-watcher daemon/listener.
  - Optional crate `crates/arks-vfs` (Ring 6, `--features vfs`, **Tier 2**): pure-Rust userspace projection mount over Linux FUSE3 (plus macOS/Windows OS-API adapters with graceful compile-time gating so Linux/macOS/Windows CI and musl static builds all stay green).
  - CLI wiring in `crates/arks/src/cmd/kinetic/ws.rs`: `arks ws spawn [--in-memory|--cow|--vfs] [--profile <name>]`, `arks ws exec`, `arks ws list`, `arks ws remove`, `arks clone --profile <name>`.
- **Clean-Room Gates (`G44`, `G45`):**
  - `verify/scripts/run-g44-100agent-workspace-scale.sh` (**`G44`**): 100 concurrent isolated agent workspaces (in-memory + CoW) over a 50k-file synthetic repo; verify `0` cross-workspace contamination, `0` disk leaks on teardown, and record real latency/RSS receipts.
  - `verify/scripts/run-g45-monorepo-kdag-scale.sh` (**`G45`**): 100k-commit synthetic repo `K-DAG` `O(1)` ancestry & `dirstate-v2` `O(changed)` snapshot benchmark + optional FUSE3 check (or explicit kernel-capability skip classification if container lacks `/dev/fuse`, with Linux host/privileged-runner test documented honestly).

### Wave 4 — `K-Forge` Wire & Server: `arks-kinetic-v1`, Commit Fabric, Push-Rebase & Stacked PRs (`G46`)
- **Branch:** `agy/feat/v200-w4-kforge-fabric-push-onto-stacks` · **Lane:** `L-serve` · **Level:** `A0`
- **Concrete Modules:**
  - `crates/arks-protocol/src/kinetic_v1.rs`: negotiated Protocol v2 capability `arks-kinetic-v1` (lazy `K-DAG` segment exchange, `KineticEnvelope` transport, Commit Fabric sync frames, `push --onto` directive).
  - `crates/arks-remote/src/fabric.rs` & `push_onto.rs`: client-side background Commit Fabric mirror (`refs/arks/fabric/<actor>/<change-uid>`) + `arks push --onto <branch>` client flow.
  - `crates/arks-server/src/push_onto.rs`: server-side atomic in-memory `K-Merge` rebase onto live target ref + fast policy check + atomic ref CAS (returns structured conflict descriptor on genuine conflict).
  - `crates/arks-server/src/fabric.rs`: Commit Fabric endpoint & recovery lookup (`arks switch <change-uid>` fetches missing draft from server).
  - `crates/arks-server/src/web_ui/stacks.rs`: first-class `Stack` & `StackItem` models inside atomic `ForgeStoreTx` (auto-retarget remaining stack PRs when bottom lands).
  - `crates/arks-hub/src/stack.rs` + `crates/arks/src/cmd/kinetic/stack.rs`: forge-agnostic `arks stack submit|sync|status` for `arks serve`, GitHub, and GitLab + live badge provider for `arks sl --live`.
- **Clean-Room Gate (`G46`):**
  - `verify/scripts/run-g46-fabric-and-push-onto-contention.sh` (**`G46`**): 32 concurrent agents execute `arks push --onto main` with disjoint edits → **100% first-attempt success (`0` push-race rejects)** + simulated container crash recovers 100% of unpushed drafts from Commit Fabric + `git fsck --full --strict` PASS.

### Wave 5 — `K-Forge` UI: Embedded Zero-Node Interactive Kinetic Graph (`arks ui` & `arks serve`, `G47`)
- **Branch:** `agy/feat/v200-w5-zero-node-kinetic-ui` · **Lane:** `L-serve` · **Level:** `A0`
- **Concrete Modules:**
  - `crates/arks-server/src/web_ui/kinetic_ui.rs`: strict-CSP SSR + JSON API routes (`/graph`, `/api/v1/repos/{o}/{r}/graph`, `/api/v1/repos/{o}/{r}/graph/rebase`, `/api/v1/repos/{o}/{r}/graph/undo`, `/agents/topology`).
  - `crates/arks-server/src/assets/kinetic_graph.js` & `kinetic_graph.css`: zero-build, zero-CDN, zero-Node self-contained vanilla JS + SVG/Canvas interactive DAG renderer embedded via `include_bytes!`:
    - Drag-and-drop non-blocking commit/stack rebasing (works even with dirty working copy or active conflicts!)
    - Stacked-diff & `ChangeUid` evolution inter-diff inspector
    - Visual `K-Journal` undo timeline scrubber
    - Live Multi-Agent Swarm Topology view (workspaces, leases, sandboxes, attestations, conflict hotspots)
  - `crates/arks/src/cmd/kinetic/ui.rs`: local `arks ui [--port <p>] [--no-open]` serving the embedded graph over loopback with CSRF token protection.
- **Clean-Room Gate (`G47`):**
  - `verify/scripts/run-g47-stacked-pr-and-ui-security.sh` (**`G47`**): end-to-end stacked PR lifecycle (`arks serve` + mock GitHub/GitLab APIs) + drag-drop rebase/undo API E2E + strict CSP/XSS/CSRF/RBAC DAST suite + `fd_delta == 0` HTTP Keep-Alive soak.

### Wave 6 — `K-Agent`: Speculative Sandboxes, Attestations, Headless Commit API & Swarm Fan-In (`G48`)
- **Branch:** `agy/feat/v200-w6-kagent-sandbox-attest-swarm` · **Lane:** `L-agent` · **Level:** `A0`
- **Concrete Modules:**
  - `crates/arks-kinetic/src/attest.rs`: immutable SHA-256-chained `VerificationAttestation` (`change_uid`, `tree_oid`, `exit_code`, `stdout_digest`, `policy_id`, `prev_attest_oid`, `actor`) + chain verifier.
  - `crates/arks/src/cmd/kinetic/sandbox.rs`: `arks sandbox fork --count N [--in-memory|--cow]`, `arks sandbox eval <id> -- <cmd>`, `arks sandbox promote <id>`, `arks sandbox discard <id>`, `arks sandbox list --json`.
  - `crates/arks/src/cmd/kinetic/swarm.rs`: `arks swarm integrate <revset> --onto <target> [--json]` (atomic `K-Merge` fan-in + structured conflict ticket emission for overlapping files).
  - `crates/arks-server/src/web_ui/kinetic_api.rs`: **Headless Server Commit API** (`/api/v1/repos/{owner}/{repo}/kinetic/{tree,blob,patch,merge-check,commit,attest,stack}`) with RBAC-scoped agent tokens, archived-repo `403`, and private-repo `401` enforcement.
- **Clean-Room Gate (`G48`):**
  - `verify/scripts/run-g48-autonomous-swarm-e2e.sh` (**`G48`**): 24 concurrent autonomous agents run speculative forks, execute verification attestations, issue zero-checkout Headless API commits, converge via `arks swarm integrate` + `arks push --onto main`, and verify 1-command wave rollback via `arks undo` + `git fsck --full --strict`.

### Wave 7 — Global Zero-Convergence Sweep, Nightly CI Wiring, Docs & `G49` Integrated Gate
- **Branch(es):** `agy/verify/v200-w7-zero-convergence-and-g49` (plus targeted micro-fix PRs as needed) · **Lane:** `L-verify` · **Level:** `A0` (and separate `A1` PR for `.github/workflows/nightly-cleanroom.yml`)
- **Mandatory Zero-Convergence Audit Pass (Repeat until $\vec{Z} = \vec{0}$):**
  1. Scan ALL workspace crates for `todo!()`, `unimplemented!()`, `NotImplemented`, production `.unwrap()`, dead code, and clippy warnings → fix until `Z4 = 0`, `Z5 = 0`.
  2. Run `scripts/upstream-tech-radar.py` / live OSV.dev batch check → remediate any CVE until `Z8 = 0`.
  3. Run `verify/scripts/check-v2-cleanroom-license.py` → confirm `Z1 = 0`.
  4. Run integrated **`G49`** Docker clean-room script (`verify/scripts/run-g49-v200-integrated-prerelease.sh`) executing ALL `v1.x` gates + `G40–G48` sequentially in sole Docker runner → confirm `Z2 = Z3 = Z6 = Z7 = Z9 = 0`.
  5. Wire `G40–G48` into `.github/workflows/nightly-cleanroom.yml` (separate `A1` PR), verify live Nightly CI run GREEN.
  6. Promote [[sot:root/arks-v2-nextgen-kinetic-architecture]] verified rows ONLY where Docker receipts exist (never invent PASS); update human `docs/` (English-only: Kinetic guide, Git/`jj`/`sapling` migration guides, `docs/completion.md`).
  7. Confirm `Z1..Z10 == 0` simultaneously. **STOP before any release tagging or registry publish** (`v2.0.0` tag / crates.io / PyPI / npm / RubyGems publish stays **Level A2 Owner-Only**).

---

## 4. Hard guardrails & stop signals

1. **NEVER** inspect, clone, vendor, or translate code from `jj-vcs/jj` or `meta/sapling`.
2. **NEVER** add GPL/LGPL/AGPL, `gix`, or CELIR dependencies, or spawn `git`/`gh`/Python/Node on product paths.
3. **NEVER** push directly to `main`, create git tags, or publish external packages (`A2` owner-only).
4. **NEVER** fabricate `PASS`, `Claimed`, or `Verified` without a real Docker clean-room receipt under `.spec/evidence/`.
5. **NEVER** skip, weaken, or delete tests to make CI green; fix root causes (max 2 attempts per failing step before filing an owner-blocked diagnostic report per [[sot:root/autonomous-operation]] §4.7).
6. **ALWAYS** author `.spec/`, `docs/`, code, comments, commits, and PR bodies in **English only** (0 Hangul); report progress and final summaries to the owner in **Korean**.
