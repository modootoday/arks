---
id: sot:root/structural-conventions
title: Structural conventions
status: active
created: 2026-11-08T08:54:10Z
updated: 2026-12-22T06:10:17Z
tags: [structure, srp, modular, naming, crates, conventions, agents, verify, fixtures, symmetry, maintenance]
verify: manual
rel:
  depends_on:
    - sot:root/product-naming
    - sot:root/crate-architecture
    - sot:root/conventions-inherit
    - sot:root/public-surface
    - sot:root/product-intent
    - sot:root/product-verification-clean-room
    - adr:root/20261222050535
    - adr:root/20261222061017
  evidence: [research:root/20261110095355]
---

# Structural conventions

Version 0.5.0. Normative **structure and modularity** rules for arks source, Specfold, and agent surfaces. Dependency rings and proposed crate names remain owned by [[sot:root/crate-architecture]]. Product / crate / bin identity remains owned by [[sot:root/product-naming]]. Bottom-up delivery order remains owned by [[sot:root/product-intent]] and rule `70-bottom-up-build-order`. Clean-room tree ownership: [[sot:root/product-verification-clean-room]]; layout research [[research:root/20261110095355]].

Convention affinity (cite, do not fork megas): humanymous `C:\workspaces\humanymous\.spec\sot\crate-architecture.sot.md`, `C:\workspaces\humanymous\.spec\sot\rust-migration.sot.md` (Structure and naming), `C:\workspaces\humanymous\.spec\sot\structural-development.sot.md` (bottom-up / `src/<context>` pattern), `C:\workspaces\humanymous\.agents\rules\10-rust-conventions.md`.

## Rule

### 1. Single Responsibility Principle (SRP)

1. **One bounded responsibility per crate** (and per primary module). Split only when dependency direction, target (lib vs bin), or consumer isolation requires it ([[sot:root/crate-architecture]] rule “One responsibility per crate”).
2. Do not merge unrelated domains into one crate merely to reduce package count (e.g. hashing + CLI porcelain).
3. Do not treat file count or wrapper size alone as SRP proof or failure — ownership and consumer reason matter (humanymous crate-architecture affinity).

### 2. Modularization

4. Prefer **inner → outer** modules and facades: pure parsers/format logic separate from I/O; store facade before backends; CLI composes proven plumbing ([[sot:root/crate-architecture]] rings; [[sot:root/storage-celir-boundary]]).
5. Composition roots **wire** services; they do not re-own domain logic. Pure transforms stay free of clocks, randomness, and network I/O unless the owning SoT says otherwise.
6. Specfold product brain (`.spec/`) stays modular by document kind (`sot` / `plan` / `research` / `evidence`); do not dump unrelated product rules into one mega file when a sibling SoT already owns the domain.

### 3. Flat-listing prohibition

7. **No flat dump** of unrelated modules, crates, or docs at one directory level without a parent grouping or ownership reason.
8. Arks examples that fail this rule: dumping every future crate as a bare sibling under repo root; placing unrelated Rust files as a single flat `src/*.rs` catalog with no domain folders; mixing Specfold SoTs, public Pages prose, and scratch notes in one undifferentiated folder.
9. Prefer grouped parents: `crates/arks-*` (when the workspace lands), `.spec/{sot,plan,research,evidence}/`, `docs/` for public narrative only ([[sot:root/public-surface]]).

### 4. Naming convention compliance

10. Product / primary package / CLI bin: **`arks`**; no literal `git` substring in short names ([[sot:root/product-naming]]).
11. Workspace library crates: **`arks-<context>`** kebab-case package names matching [[sot:root/crate-architecture]] (e.g. `arks-hash`, `arks-oid`, `arks-store`).
12. Rust identifiers follow ecosystem norms: snake_case modules/functions/variables, PascalCase types/traits, SCREAMING_SNAKE_CASE constants (cite humanymous rust-migration Structure and naming — do not fork the mega ledger).
13. Specfold document ids and English titles follow existing arks Specfold practice; agent rules stay numbered `NN-kebab.md`.

### 5. Context-based directory structure

14. Group files by **domain context and responsibility**, not by mechanical file type alone when that would mix unrelated owners.
15. Inside a crate, prefer context modules (e.g. `src/<context>/…` or cohesive module trees) with a small public API at `lib.rs` / `main.rs` facades — affinity to humanymous `src/<context>` convention; arks adapts names to Git-compat domains (`hash`, `oid`, `object`, `pack`, `refs`, `store`, …).
16. Keep `.spec/` (product brain) distinct from `docs/` (thin public narrative) and from future `crates/` (implementation).

### 6. Anti-fragmentation

17. **Reject artificial fragmentation**: no new `arks-*` crate (or forwarding-only module) for every helper, config knob, or one-line re-export ([[sot:root/crate-architecture]]; humanymous “no artificial fragmentation”).
18. Each responsibility has **one owning implementation** and one contract; consumers reuse it. Extract shared helpers only when repeated semantics justify it, inside the context that owns those semantics.
19. Standard `lib.rs` / `mod.rs` namespace facades are allowed; redundant forwarding functions and catch-all `util` / `common` dumps are not.

### 7. Language-standard directory structures (prefer ecosystem norms)

20. **Prefer the language ecosystem’s standard layout** when implementing in that language. Do not invent alien trees when a well-known standard exists.
21. **For arks Rust code:** Cargo workspace norms apply first — root virtual workspace, members under `crates/` (`crates/arks-*` plus primary package `arks`), standard `Cargo.toml` + `src/lib.rs` or `src/main.rs`, conventional `tests/` / `benches/` / `examples/` as needed. Update [[sot:root/crate-architecture]] when membership changes.
22. **Rust test / fixture homes (normative):**
    - Unit tests beside the owning module (`#[cfg(test)]`).
    - Single-crate integration tests under `crates/arks-<ctx>/tests/`.
    - Crate-owned binary/json fixtures under `crates/arks-<ctx>/testdata/` (or a context-named subfolder of `tests/`) — not a repo-root flat `fixtures/` dump.
    - Benches under `crates/arks-<ctx>/benches/` when claimed.
23. **Product clean-room overlay (`verify/`):** Docker compose, image lock, gate scripts, matrices, and multi-crate / stock-Git oracles stay under `verify/` per [[sot:root/product-verification-clean-room]]. Grouped layout is mandatory: `verify/scripts/`, `verify/matrices/`, `verify/gates/gN/`, `verify/fixtures/`, plus gitignored `verify/out/` for cross-gate dumps — **no** flat dump of unrelated `g*` crates and `matrix-*.md` at `verify/` root. Clean-room gate crates remain **outside** the workspace member list. Naming families (`gN` vs `dod-*`), SKIP/STRICT, and residual registration: [[sot:root/verify-directory-conventions]]. Cite [[research:root/20261110095355]], [[research:root/20261111082440]].
24. **Orthogonal overlays:** Git working-tree layout, Specfold (`.spec/`, `spec.toml`), public Pages (`docs/`), and agent assets (`.agents/`) are **product/process overlays**, not substitutes for Cargo layout. They MUST NOT force non-standard Rust source roots when Cargo conventions suffice.
25. If another language appears later under an explicit SoT exception, prefer that language’s standard project layout the same way — still English-only authored prose ([[sot:root/language-english-only]]).

### 8. Single owner

Decision record for sections 8 to 10: [[adr:root/20261222050535]]. Rules here have letters so that the numbers above and below keep their meaning.

- **S1.** Before writing a helper, search for the owner of that responsibility and use it. If two exist, name one owner in the pull request.
- **S2.** Callers state the intent. Rules about how an operation is done live in the owning module only.
- **S3.** A series that introduces an owner deletes the copies it replaces. Wrapping them is not enough.
- **S4.** A refactoring keeps behaviour. Commits that only move code are separate from commits that change calls, and a pull request has one concern.

### 9. Symmetry between release lines

Applies to `v1.0` and `v2.0` until the end of life of 1.x. `main` follows `v2.0`.

- **Y1.** Code that both lines contain has the same file path, module boundary and function names and text on both. The goal is that no shared file differs, except for Y4 and the connecting file in Y2. The better text wins, whichever line has it: read the history of the lines on both sides first, and do not undo a deliberate change.
- **Y2.** Code for a feature that only 2.x has lives in its own modules, not inside shared files, and 2.x grows only there. Where shared code calls such a feature, one small connecting file per crate does it; on 1.x it has the same signatures and does nothing. `v1.0` stays feature-frozen: it receives structure, not features.
- **Y3.** A change to shared code comes as a pair of pull requests, 2.x first. If one line does not need it, the pull request says why. Fixes needed on both lines may land together or in either order; the pair is still recorded.
- **Y4.** Behaviour of 1.x comes before symmetry. An item that can be reached through the public API of a published 1.x crate keeps its path and signature. Machine-readable output, exit codes and formats of 1.x stay. Help and messages take the 2.x wording where it only informs and is true on `v1.0`; text that Git prints too follows Git on both lines.
- **Y5.** A shared file that differs is recorded with one reason: connecting file, behaviour of 1.x, public API of 1.x, or a pending pair. A file that implements a different format on disk or on the wire counts as behaviour of 1.x: the row names the format, the signatures are equal, and the file holds only the differing part. A `mod` or `pub use` line that names a module file missing on `v1.0` is not a difference.
- **Y6.** Alignment work runs in lanes with fixed, disjoint sets of files. An integrator reviews, tests and opens the pull requests.
- **Y7.** The unit is the item (function, type, constant, trait). It climbs in steps: same file, same name, same signature, same body. An alignment pull request does one kind of step, and no item ends lower than before, except as the first half of a recorded pair. Order: inside a module place, name, signature, extract, body; across crates from the inner rings outward. Design: [[adr:root/20261222061017]].
- **Y8.** Differences live at the leaves. The differing part of a shared function becomes a function of its own with the same name and signature on both lines; the function around it becomes equal. A part without a meaning that a name can say is not split off. Shared code does not ask for the version or the line.
- **Y9.** Functions that do the same job have one name on both lines, the one that says best what it does. This holds for items that cannot be reached from outside their crate; published items of either line keep name, path and signature (Y4 goes first). A parameter that only 2.x needs is taken by 1.x with its neutral value, and 1.x never ignores another value silently; a suffix that only marks the newer version does not make a second function.

### 10. How the rules are checked

| Rules | Check | State |
| --- | --- | --- |
| File and function length, duplicated blocks, dependency direction, catch-all module names (rules 1, 4, 18, 19) | structure ratchet: `verify/scripts/structure-check.py` with the committed baseline `verify/baselines/structure.tsv`, which may only shrink | in CI, job `lint (fmt + clippy)` |
| Y1, Y5 | `verify/scripts/symmetry-check.py` with the list `verify/baselines/symmetry/` on `v2.0`: a new difference without a reason or a pair fails | in CI on pull requests, job `lint (fmt + clippy)` |
| Y7 | the same check: an item that ends on a lower step fails without a pair or a reason; the one kind of step per pull request and the order | in CI for the step; review rule for the rest |
| S1 to S4, Y2 to Y4, Y6, Y8, Y9 | review | review rule |

### Agent surfaces

26. Always-on rule: `.agents/rules/15-structural-conventions.md`.
27. Router: root `AGENTS.md` hard constraint + progressive-disclosure row → this SoT.
28. Pointer row: [[sot:root/conventions-inherit]].
29. Governance: [[sot:root/agent-governance]] lists this SoT among hard process constraints agents must honor.

### Out of scope here

- Inventing Git object/pack/ref/index/protocol semantics (owned by [[sot:root/git-compat-surface]]).
- Replacing [[sot:root/crate-architecture]] ring table or proposed crate list.
- Forking humanymous L0–L5 structural ledgers or Rust-migration tables into this repo.
- Final physical tree before the first `Cargo.toml` (layout **intent** is normative; paths update when membership is real).

## Why

Agents otherwise invent flat crate dumps, catch-all utils, alien directory trees, or micro-crates that fight the inner→outer graph. A single arks SoT locks SRP, modularization, anti-flat-listing, naming, context directories, anti-fragmentation, and ecosystem-standard layouts while citing humanymous for deeper Rust/structural pattern detail.

## Verification

1. `spec check` clean for this SoT and its `depends_on` targets. Section 10 names the check for each group of rules; a pull request that adds a check updates its row.
2. New crate or top-level directory proposals cite this SoT and update [[sot:root/crate-architecture]] when membership changes.
3. Spot-check: no always-on rule or AGENTS hard constraint contradicts rings / bottom-up / product-naming.
4. When a workspace exists: `cargo metadata` membership paths follow `crates/` (or documented Cargo-standard exception) and kebab-case `arks-*` names.
