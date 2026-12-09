---
id: sot:root/product-naming
title: Product naming lock
status: active
created: 2026-11-08T08:15:00Z
updated: 2026-11-30T00:00:00Z
tags: [naming, brand, cli, crates, public, expansion, motive, sub-brands]
verify: manual
rel:
  depends_on: [research:root/20261108170644]
  evidence: [research:root/20261108170644]
  related: [sot:root/public-surface, sot:root/product-intent]
---

# Product naming lock

Version **0.3.1**. Normative **product / crate / bin** identity and **public sub-brand family** for this repository. Collision research lives in [[research:root/20261108170644]]; this SoT records the owner lock. Expansion lock below records an owner-directed brand story for multi-agent revision contention (not a second product identity).

## Rule

### Locked identity

1. **Product name:** `arks`
2. **Primary crate / package name:** `arks` (no literal `git` substring)
3. **CLI binary name:** `arks`
4. **Tagline form:** `arks for Git`
5. **GitHub repository:** `modootoday/arks` (public)
6. **Working expansion (informal brand story):** **Agent Revision Kinetic System**
   - Owner directed (2026-11-11): public copy MAY center agent-governance / multi-session orchestration environments, Git revision contention under tens-to-hundreds of concurrent sessions, and Git-symmetric alias adoption as the brand motive.
   - Letter reading (memorable + accurate, not clever-only):
     - **A**gent — built **for** multi-agent / many concurrent session environments (arks is **not** an agent framework product)
     - **R**evision — Git-compatible revision control (same `.git`, CLI symmetry)
     - **K**inetic — concurrent motion / contention relief across diverse Git revision scenarios (commit, worktree, merge, checkout, …)
     - **S**ystem — native Rust CLI + infra (leases, optional high-concurrency modes, claimed server role)
   - Public copy MUST introduce the expansion **at most once** near first brand contact (README hero and/or Pages home), then use short name `arks` and tagline **arks for Git**.
   - Do **not** imply arks replaces agent orchestrators, IDEs, or forge UX — it is a **Git-compatible revision CLI/infra** built for contention in those environments.

### Public sub-brand family (Option B — owner lock)

7. Owner directed (2026-11-30): human-facing public copy (`docs/`, `README.md`, landing hero, navigation, and brand collateral) MUST group capabilities of the **single `arks` binary** under a unified `Arks <Capability>` sub-brand family without putting a literal `git` substring inside any sub-brand short name and without appending release-version suffixes (`v2`, `V2`, `(v2.0)`) to feature names:

| Sub-brand | Scope (same single `arks` binary) | Entry commands |
|-----------|-----------------------------------|----------------|
| **Arks Core** | Drop-in Git-symmetric CLI, scoped leases, batched writes, sharded refs, shared-index, Reftable, native LFS, same `.git` on disk | `alias git=arks`, `arks status`, `arks lease …` |
| **Arks Kinetic** | Opt-in dual-plane revision mode under `.git/arks/kinetic/`: stacked `ChangeUid` commits, non-blocking conflicts, lock-free `K-Journal` undo, portable `refs/notes/arks/meta` history, 100+ concurrent workspaces, `push --onto`, Zero-Node Graph UI | `arks kinetic enable`, `arks sl`, `arks ws`, `arks undo`, `arks history`, `arks ui` |
| **Arks Hub** | Flat forge collaboration client (`gh` command parity on the same `arks` binary) | `alias gh=arks`, `arks pr`, `arks issue`, `arks auth` |
| **Arks Serve** | Single-binary self-hosted forge (Smart HTTP, in-process SSH & TLS, SSR Web UI, REST API, RBAC/2FA/audit) | `arks serve --root …` |
| **Arks Daemon** | Native `git://` daemon parity | `arks daemon …` |

8. Sub-brand constraints:
   - Never name the core drop-in capability `Arks Git` (violates the no-`git`-substring trademark guardrail in Constraints #1–#2); use **Arks Core** under tagline **arks for Git**.
   - Never brand Kinetic Mode as `Kinetic v2` or `Kinetic V2`; use **Arks Kinetic** (reserve `v1.3.0` / `v2.0` strictly for release tags, migration notes, and verification receipts; on-disk paths stay version-free under `.git/arks/kinetic/` per [[sot:root/arks-repository-layout-and-history-preservation]]).
   - Never imply sub-brands ship as separate binaries or crates; single release = **`arks` only**.

### Constraints that remain in force

1. Do **not** put the substring `git` in the crate, bin, or product/sub-brand short name.
2. Tagline may say “for Git”; that does not authorize a `*git*` crate or sub-brand short name.
3. crates.io exact-name free at lock is a snapshot, not a reservation — publish/reserve before relying on exclusivity.
4. Known hearing/collision notes (Noah’s ark first-hear; Arc browser bleed) are accepted by owner decision; do not reopen demotion without a new owner decision.
5. Earlier informal advice that avoided Agent-centric backronyms is **superseded** for this expansion lock by the owner motive above. Alternate expansions considered at lock (runners-up: **Alias-Ready Repository Kinetic System**, **Agent Repository Kinetic Stack**) remain historical unless this SoT is revised.

### Public surface

6. Public Pages, README, and crates.io metadata MUST use the locked product name, tagline form, and Option B sub-brand family. The working expansion MAY appear once as defined above. Trademark care and “no secrets on public paths” are owned by [[sot:root/public-surface]]; this SoT remains the naming lock.

### Out of scope here

Alternative shortlist names (`sokko`, `horreum`, `pijl`, etc.) stay historical in research unless this SoT is revised. Domain / trademark counsel is still required before public launch branding. Full product motive and goals remain in [[sot:root/product-intent]].
