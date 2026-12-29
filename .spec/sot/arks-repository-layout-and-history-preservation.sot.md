---
id: sot:root/arks-repository-layout-and-history-preservation
title: arks Canonical Repository Layout, .arks/.github Symmetry & Portable History Preservation
status: active
created: 2026-11-30T09:30:00Z
updated: 2026-12-23T00:30:00Z
tags: [sot, layout, git-compat, zero-coercion, kinetic, notes, history, github-symmetry, config, v2, verified]
verify: manual
rel:
  depends_on:
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/arks-self-host-server
    - sot:root/arks-cli-personality-factory
    - sot:root/git-compat-surface
    - sot:root/structural-conventions
    - sot:root/public-surface
    - sot:root/product-verification-clean-room
  evidence:
    - evidence:root/20261130110343-v200-g50-g54-zero-coercion-interop
---

# arks Canonical Repository Layout, `.arks/`↔`.github/` Symmetry & Portable History Preservation

Version **0.1.0** (SoT document revision — **not** a Cargo or product release tag).

**Honesty class: VERIFIED ON `v2.0` BRANCH (DOCKER CLEAN-ROOM `G50–G54` PASS — `.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json`).** `main` and `v1.0` remain strictly frozen pending Level A2 owner promotion.

## Primary Git Standards Cited

1. [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout) — standard `$GIT_COMMON_DIR` vs `$GIT_DIR` separation, semantic domain directory names without embedded format versions, and fail-closed `core.repositoryformatversion` / `extensions.*` contract.
2. [`git-notes(1)`](https://git-scm.com/docs/git-notes) — standard non-commit-mutating object annotations under `refs/notes/*`, fan-out tree reading, and `notes.rewriteRef` / `notes.rewrite.<command>` automatic propagation across stock `git commit --amend` and `git rebase`.
3. [`git-config(1)`](https://git-scm.com/docs/git-config) — standard layered repository/worktree/global configuration (`$GIT_COMMON_DIR/config`, `$GIT_DIR/config.worktree`, `~/.gitconfig`, `$XDG_CONFIG_HOME/git/config`).
4. [`git-interpret-trailers(1)`](https://git-scm.com/docs/git-interpret-trailers) — optional commit message trailers (`Arks-Change-Id:`) when permitted by repository hook policy.

---

## 1. Semantic Version-Free On-Disk Layout (`$GIT_COMMON_DIR/arks/` & `$GIT_DIR/arks/`)

### 1.1 Core Naming & Isolation Invariants

1. **Semantic domain naming only (no version segments in paths):** Directory and file paths MUST reflect functional domain rather than engine or release versions (never `.git/arks/v2/`, `kmeta/`, `intent_v2.json`, or `refs/arks/v2/keep/`). Schema/format versions live inside file headers (e.g., `arks/kinetic/format` containing `arks-kinetic\nschema=2\nstate=enabled\n` or `state=disabled\n`, and JSON `schema` fields).
2. **Single vendor root inside `$GIT_COMMON_DIR`:** All repository-shared `arks` internal state MUST live under the single root `$GIT_COMMON_DIR/arks/`. Placing new `arks-*` files or hidden `.arks-*` dotfiles directly inside `.git/` or `.git/hooks/` is forbidden.
3. **Strict `$GIT_COMMON_DIR` vs `$GIT_DIR` separation:** Shared repository domains (`kinetic/`, `leases/`, `forge/`, `locks/`, `sync/`, `state/`) live in `$GIT_COMMON_DIR/arks/`; per-worktree ephemeral CLI state (`bisect/`, `fsm-transition`) lives in `$GIT_DIR/arks/state/`. `$GIT_DIR/rebase-apply/arks-opts` remains inside Git's `rebase-apply/` lifecycle directory so stock `git am --abort` cleans it up automatically.
4. **Zero-Coercion repository format invariant:** `arks` MUST NEVER bump `core.repositoryformatversion` or inject proprietary `extensions.*` entries into `.git/config` for Kinetic or history preservation. Stock `git` MUST remain able to read, write, `fsck`, `gc`, and push the repository without requiring `arks`.
5. **Single-root fork/purge boundary:** `arks-hub` repository `fork()` MUST exclude the entire `arks/` directory (plus legacy `v1.x` paths below) along with `refs/arks`, `logs/refs/arks`, `hooks`, and `info/refs`, guaranteeing zero leakage of forge credentials, sessions, leases, locks, or Kinetic metadata across forks.

### 1.2 Canonical Path Table

| Scope | Canonical Path | Purpose | Compatibility Policy |
|---|---|---|---|
| Shared (`$GIT_COMMON_DIR`) | `arks/kinetic/` | Kinetic sidecar root (`format`, `meta/`, `journal/`, `conflicts/`, `dag/`, `workspaces/`, `attestations/`) | **Clean cutover** (unreleased `v2.0`; ZERO legacy `.git/arks/v2/` or `kmeta/` fallback) |
| Shared (`$GIT_COMMON_DIR`) | `arks/leases/durable.json` | `v1.x` durable resource leases (+ `.lock`) | Read-fallback from GA `v1.x` `arks/leases/leases.json` |
| Shared (`$GIT_COMMON_DIR`) | `arks/leases/intent.json` | `v2.0` scoped intent leases (+ `.lock`) | **Clean cutover** (unreleased `v2.0`; ZERO legacy `intent_v2.json` fallback) |
| Shared (`$GIT_COMMON_DIR`) | `arks/leases/server/` | `arks serve` Web UI / API agent leases | Read-fallback from GA `v1.x` `arks-leases/` |
| Shared (`$GIT_COMMON_DIR`) | `arks/forge/` | `arks serve` ForgeStore (`store.json`, `audit.jsonl`, `authorized_keys`, `dav-locks/`, `logs/`, `artifacts/`, `backups/`) | Read-fallback from GA `v1.x` `arks-forge/` & `arks-dav-locks/` |
| Shared (`$GIT_COMMON_DIR`) | `arks/locks/ref-gate.lock` | Cross-process `RefUpdateGate` serialization lock | **Clean cutover** (unreleased `v2.0`; ZERO legacy `arks-ref-gate.lock` fallback) |
| Shared (`$GIT_COMMON_DIR`) | `arks/sync/` | Portable history sync cache/watermarks | New canonical path |
| Shared (`$GIT_COMMON_DIR`) | `arks/state/bundle-uris` | Server bundle URI list | Read-fallback from GA `v1.x` `arks-bundle-uris` |
| Shared (`$GIT_COMMON_DIR`) | `arks/state/hooks-swap` | Hook swap state for `arks lock` | Read-fallback from GA `v1.x` `hooks/.arks-hooks-swap` |
| Worktree (`$GIT_DIR`) | `BISECT_*`, `refs/bisect/*` | Bisect state, in the files that git-bisect(1) keeps, so that Git and arks go on with the same bisect | `bisect reset` ends a bisect that an earlier arks left in `arks-bisect/` or `arks/state/bisect/` |
| Worktree (`$GIT_DIR`) | `arks/state/fsm-transition` | Worktree-local FSM marker | Read-fallback from GA `v1.x` `.arks-fsm-transition` |
| Worktree (`$GIT_DIR`) | `rebase-apply/arks-opts` | `git am` option state | Preserved in Git's `rebase-apply/` lifecycle |
| Multi-repo root | `<root>/.arks-server/auth/` | Multi-repo shared auth & global `authorized_keys` | Read-fallback from GA `v1.x` `<root>/.arks-global-auth/` |

### 1.3 Clean Cutover Rule (Owner-Locked)

Because `v2.0` has not yet shipped as a GA release, paths and configuration keys newly introduced on the `v2.0` integration branch MUST perform a **100% clean cutover with zero legacy fallback** (no silent fallback reads of `.git/arks/v2/`, `kmeta/`, `refs/arks/v2/keep/`, `intent_v2.json`, `arks-ref-gate.lock`, or `kinetic.*` config keys). Read-fallback compatibility is retained **strictly** for already-GA-shipped `v1.x` (`v1.3.0`) paths (`arks-forge/`, `arks-leases/`, `arks-dav-locks/`, `arks/leases/leases.json`, `arks-bundle-uris`, `hooks/.arks-hooks-swap`, `arks-bisect/`, `.arks-fsm-transition`, `.arks-global-auth/`).

---

## 2. Tracked `<worktree>/.arks/` ↔ `<worktree>/.github/` 100% Symmetry

1. **Strict tracked vs untracked boundary:** `<worktree>/.arks/` is 100% Git-tracked declarative repository configuration (identical in role to `<worktree>/.github/`). Runtime state, locks, caches, tokens, and secrets MUST NEVER be placed under `<worktree>/.arks/`.
2. **Deterministic lookup precedence:** Every `arks serve`, `arks hub`, and CLI lookup for repository community/CI/governance files MUST resolve in the strict order:
   $$\text{1. } \texttt{.arks/<path>} \;\longrightarrow\; \text{2. } \texttt{.github/<path>} \;\longrightarrow\; \text{3. } \texttt{<path>}\;(\text{repository root})$$
3. **100% Symmetric File Inventory:**

| Standard `.github/` Path | Symmetric `.arks/` Path | Scope & Support |
|---|---|---|
| `.github/workflows/*.{yml,yaml}` | `.arks/workflows/*.{yml,yaml}` | Local/server CI workflows (`actions.rs`) |
| `.github/actions/<name>/action.{yml,yaml}` | `.arks/actions/<name>/action.{yml,yaml}` | Local reusable composite actions |
| `.github/ISSUE_TEMPLATE/{*.md,*.yml,config.yml}` | `.arks/ISSUE_TEMPLATE/{*.md,*.yml,config.yml}` | Issue templates (`arks serve` & `arks hub issue`) |
| `.github/PULL_REQUEST_TEMPLATE.md` (+ `PULL_REQUEST_TEMPLATE/*.md`) | `.arks/PULL_REQUEST_TEMPLATE.md` (+ `PULL_REQUEST_TEMPLATE/*.md`) | PR templates (`forge_extras.rs`) |
| `.github/CODEOWNERS` (or root `CODEOWNERS`) | `.arks/CODEOWNERS` | Code ownership rules |
| `.github/SECURITY.md` | `.arks/SECURITY.md` | Security policy |
| `.github/CONTRIBUTING.md` | `.arks/CONTRIBUTING.md` | Contribution guide |
| `.github/FUNDING.yml` | `.arks/FUNDING.yml` | Repository funding links |
| *(arks-native declarative)* | `.arks/profiles/<name>.toml` | Sparse checkout profiles (`clone --profile`, `ws spawn --profile`) |
| *(arks-native declarative)* | `.arks/resolvers.toml` | Deterministic algebraic conflict resolvers |

---

## 3. Git Ref Namespaces & Portable History Preservation

### 3.1 Git Ref Hierarchy

| Ref Namespace | Visibility & Wire Policy | Purpose |
|---|---|---|
| `refs/heads/*`, `refs/tags/*`, `refs/remotes/*` | Standard public Git refs | Branches, tags, remote tracking |
| `refs/arks/keep/<oid>` | **Local-only / wire-hidden** (never advertised, never pushed by `push --mirror`, rejected on external `receive-pack`) | Commit-backed GC reachability pins for local Kinetic drafts and conflict trees |
| `refs/arks/fabric/<actor>/<uid>` | **Server-private / wire-hidden** | `arks serve` Commit Fabric draft recovery |
| `refs/notes/arks/meta` | **Standard `git-notes(1)` ref** (hidden from default `git clone`/`pull` for Zero-Coercion; opt-in push/fetch supported on GitHub, GitLab, plain bare Git, and `arks serve`) | Portable per-commit JSON metadata (`change_uid`, `predecessors`, `cause`, `actor`, `provenance`, `attestations`) |
| `refs/notes/arks/ops` | **Standard `git-notes(1)` ref** (optional opt-in) | Milestone operation checkpoint summaries |

### 3.2 `refs/notes/arks/meta` Canonical Payload (`schema = 1`)

Each note blob attached to a commit OID under `refs/notes/arks/meta` is a deterministic, compact UTF-8 JSON object (`< 2 KiB` typical):

```json
{
  "schema": 1,
  "change_uid": "<crockford-base32-or-hex>",
  "predecessors": ["<old_commit_oid>"],
  "cause": "user-amend",
  "actor": "alice",
  "provenance": { "actor_kind": "agent", "session_id": "...", "task_ref": "...", "intent_summary": "..." },
  "attestations": [{ "policy_id": "ci-unit", "exit_code": 0, "stdout_digest": "sha256:..." }]
}
```

1. **Zero commit-hash mutation:** Attaching or updating a note under `refs/notes/arks/meta` NEVER alters the commit OID, tree OID, signature (`gpgsig`), or commit message, ensuring 100% compatibility with strict enterprise `commit-msg` hooks (`arks.history.trailer = never`) and GPG/SSH-signed commits.
2. **Stock `git` readability & rewrite survival:**
   - Pure stock `git` users can inspect history directly via `git notes --ref=arks/meta show <commit>` and `git log --notes=arks/meta`.
   - `arks kinetic enable` MUST configure repo-local Git settings:
     - `notes.rewriteRef = refs/notes/arks/*`
     - `notes.rewrite.amend = true`
     - `notes.rewrite.rebase = true`
     so even pure stock `git commit --amend` and `git rebase` automatically copy `arks` metadata notes onto rewritten commits.
3. **Deterministic 3-way notes merge:** Merging divergent `refs/notes/arks/meta` trees MUST union non-overlapping commit entries and, for same-commit entries, deterministically merge `predecessors` and `attestations` without duplicate entries or data loss.

### 3.3 Unified `arks.*` `git config` Namespace (Clean Cutover from `kinetic.*`)

All configuration lives in standard Git config files (`$GIT_COMMON_DIR/config`, `$GIT_DIR/config.worktree`, `~/.gitconfig`) so `git config` and `arks config` interoperate natively:

| Config Key | Default | Allowed Values & Normative Behavior |
|---|---|---|
| `arks.history.notes` | `auto` | `auto` (mirror envelopes & attestations to `refs/notes/arks/meta` when Kinetic is enabled) \| `always` \| `off` |
| `arks.history.sync` | `manual` | `manual` (Zero-Coercion default: no automatic remote notes push/fetch) \| `push` (best-effort notes push on `arks push`) \| `both` (also configures `remote.<name>.fetch = +refs/notes/arks/*:refs/notes/arks/*` and syncs on `fetch`/`push`) \| `off` |
| `arks.history.trailer` | `auto` | `auto` \| `always` \| `never` (replaces unreleased `kinetic.commit.change-id-trailer`). `off`, `false`, and `no` are accepted synonyms of `never`. When disabled, every Kinetic commit producer (lane, sandbox, draft, amend, stack restack, `swarm integrate`) omits the `Arks-Change-Id:` trailer and change identity is tracked through `refs/notes/arks/meta` and local envelopes only |
| `arks.history.githubPrMeta` | `auto` | `auto` (embed `<!-- arks:meta {"schema":1,"change_uid":...} -->` in GitHub/GitLab PR bodies for Squash & Merge lineage survival) \| `off` |
| `arks.hooks` | `auto` | `auto` \| `enforce` \| `off` (replaces unreleased `kinetic.hooks`) |
| `arks.snapshot.max-file-bytes` | `10485760` | Size Fence byte limit (replaces unreleased `kinetic.snapshot.max-file-bytes`) |
| `arks.snapshot.secret-guard` | `block` | `block` \| `warn` (replaces unreleased `kinetic.snapshot.secret-guard`) |
| `arks.journal.retain` | `30d` | Journal GC retention window (replaces unreleased `kinetic.journal.retain`) |
| `arks.fabric.enabled` | `false` | Opt-in Commit Fabric mirroring (replaces unreleased `kinetic.fabric.enabled`) |

### 3.4 Portable History CLI (`arks history` / `arks kinetic history`)

Exposed strictly under the native `arks` personality (never polluting `git` or `gh` personalities), registered in `CommandRegistry` (`KineticLayer`) with 100% `--json` symmetry:

- `arks history status [--json]` — reports `arks.history.*` config, `notes.rewriteRef` wiring, local note count under `refs/notes/arks/meta`, and local `arks/kinetic/meta/` envelope count.
- `arks history export [--json]` — exports all local `arks/kinetic/meta/` envelopes and `attestations/` into `refs/notes/arks/meta` (idempotent, atomic CAS update).
- `arks history import [--json]` — imports `refs/notes/arks/meta` notes into local `arks/kinetic/meta/` (enabling instant Change-ID, evolution, and provenance recovery after a plain `git clone`).
- `arks history sync [<remote>] [--push-only | --fetch-only | --enable-auto] [--json]` — fetches remote `refs/notes/arks/*` (merging cleanly with local notes), imports reconstructed envelopes locally, and pushes merged `refs/notes/arks/*` to `<remote>` (best-effort; reports clean structured status if remote policy rejects `refs/notes/*`). With `--enable-auto`, configures `arks.history.sync = both` and adds `+refs/notes/arks/*:refs/notes/arks/*` to `remote.<remote>.fetch`.

---

## 4. Verification

1. `spec check` and `public-surface-drift-check.py --strict` pass with 0 Hangul in committed specs/code/docs.
2. Unit and integration tests verify:
   - Canonical `.git/arks/kinetic/`, `meta/`, `refs/arks/keep/`, `arks/leases/intent.json`, `arks/locks/ref-gate.lock`, and `arks/forge/` layout with zero new `.git/arks/v2/` or `arks-ref-gate.lock` artifacts.
   - `v1.x` GA read-fallback for `arks-forge/`, `arks-leases/`, `arks/leases/leases.json`, `arks-bundle-uris`, and `.arks-global-auth/`.
   - 100% `.arks/` → `.github/` → root precedence across workflows, PR templates, issue templates, `CODEOWNERS`, `SECURITY.md`, `CONTRIBUTING.md`, `FUNDING.yml`, and local composite `actions/`.
   - `refs/notes/arks/meta` interoperability with real stock `git notes --ref=arks/meta show`, `git log --notes=arks/meta`, stock `git commit --amend` (`notes.rewriteRef`), and fresh `git clone` + `arks history sync` round-trip reconstruction.
   - GitHub/GitLab PR `<!-- arks:meta {...} -->` generation and parsing across Squash & Merge.
3. Authoritative Docker clean-room receipts (`G50–G54` on `arks-verify-m1:0.1.0`, `git 2.39.5`) land under `.spec/evidence/` in PR 4.
