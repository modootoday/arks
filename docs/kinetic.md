---
title: Arks Kinetic
description: Opt-in dual-plane Git-pure workflow in arks with stable Change IDs, non-blocking algebraic conflicts, lock-free undo, Smartlog, Revsets, and multi-agent primitives
nav_order: 51
sections:
  - {c: features, name: pillars, cols: 3}
  - quickstart
  - dual-plane
  - kflow
  - safety
  - revsets
  - portable-history
  - verification
  - benchmarks
  - {c: cta, name: next}
---

# Arks Kinetic

**Arks Kinetic** adds stacked commits, non-blocking conflicts, full undo, sub-millisecond agent workspaces, atomic server-side `push --onto`, and an embedded Zero-Node Graph UI to `arks`. Your repo stays **100% standard `.git` on disk** (`git fsck --full --strict` clean with zero extra tree files).

- **Arks Core & Arks Hub stay untouched:** Running `arks` via `alias git=arks`, `alias gh=arks`, or `arks shim install` keeps strict `git` and `gh` behavior with **0 regressions** across all 185 verified commands.
- **Opt-in by default:** `arks init` stays classic Git-compatible. Turn **Arks Kinetic** on per repo with `arks init --kinetic` or `arks kinetic enable`. Multi-agent commands (`arks workspace spawn`, `arks sandbox fork`) enable it automatically.

## At a glance

- **Zero `.git` pollution** — Conflicted revisions stay valid Git trees while conflict manifests live under `.git/arks/kinetic/`. Stock `git`, IDEs, and GitHub or GitLab always see a pure Git repo. `status:available`
- **Non-blocking stacks & instant undo** — Stable 128-bit `ChangeUid` IDs (`k-...`) survive `amend`, `absorb`, `split`, `fold`, and restacks. Every write logs into a lock-free operation journal (`K-Journal`) with `arks undo --preview` and `--at-op <id>`. `status:available`
- **Agent-native scale & Zero-Node UI** — Spawn 100 in-memory or CoW workspaces (`arks workspace`), land 32 concurrent agents with `arks push --onto main` (`0` rejects), inspect stacks in `arks ui`, and combine 24-agent attested swarms (`arks sandbox` + `arks swarm integrate`). `status:available`

## 30-second quickstart

Enable **Arks Kinetic** on a new or existing Git repository without changing `.git/objects` or breaking `git status`:

```bash
# New repository or existing Git clone:
arks init --kinetic
# Or enable in place on an existing repo:
arks kinetic enable
arks kinetic status

# Daily stacked-commit loop:
arks sl                                # Compact Smartlog of draft stacks
arks draft -m "wip: add parser"        # Start a new tracked draft revision
arks amend --to <change-uid>           # Amend an earlier commit and auto-restack descendants
arks absorb --dry-run                  # Preview automatic hunk routing across your stack
arks absorb                            # Route working-copy hunks into owning commits
arks undo --preview                    # Inspect exact ref and head restoration before undoing
arks undo                              # Atomically roll back the previous operation and list what was undone
arks undo --include-external           # Also undo a change made with Git outside arks (refused by default)
```

## Dual-plane `.git` architecture

![Arks Kinetic Dual-Plane .git Storage Architecture](../assets/diagrams/dual-plane-storage.svg)

**Arks Kinetic** splits repository state into two separate planes so external Git tools never see non-standard tree entries:

| Plane | On-disk path | Responsibility | Interop guarantee |
|-------|--------------|----------------|-------------------|
| **Standard Git plane** | `.git/objects/`, `.git/refs/`, `.git/HEAD`, `.git/index` | Pure commits, trees, blobs, packs, and refs | 100% readable/writable by stock `git`, IDEs, and remotes (`git fsck --full --strict` clean) |
| **Kinetic sidecar plane** | `.git/arks/kinetic/` (`meta`, `conflicts`, `journal`, `attestations`) | `ChangeUid` lineage, conflict manifests, lock-free operation journal, SHA-256 attestations | Content-addressed atomic files ignored by stock Git; zero `.jjconflict-*` tree leaks |

- **Portable identity across hosts:** Standard Git notes (`refs/notes/arks/meta`) and optional commit trailers (`Arks-Change-Id: <crockford-base32>`) preserve change identity across GitHub, GitLab, and plain Git servers without mutating commit hashes.
- **External `git` reconciliation:** If an IDE, hook, or teammate runs stock `git commit` or `git rebase`, Arks Kinetic imports those external changes cleanly on the next command.
- **Lossless off-ramp:** `arks kinetic disable [--branch <name> | --detach] [--purge]` cleanly returns any Kinetic repository to classic Git (`git fsck --full --strict` clean), with optional `--purge` removing `.git/arks/kinetic/` and internal `refs/arks/*` refs completely.
- **Internal ref isolation (`refs/arks/*`):** `arks kinetic enable` sets `transfer.hideRefs = refs/arks/` and `arks push --mirror` / wildcard globs (`refs/*:refs/*`) skip internal `refs/arks/keep/*` and `refs/arks/lanes/*` by default. Note that stock `git push --mirror` and `git push <remote> 'refs/*:refs/*'` read local refs directly and will publish `refs/arks/*` to the remote unless negative refspecs (`^refs/arks/`) or `arks push` are used (`arks doctor` and `arks kinetic enable` warn when `remote.<name>.mirror = true` or wildcard `push` refspecs are present).
- **Repository workflow symmetry:** `.arks/` mirrors `.github/` conventions (`workflows/`, `ISSUE_TEMPLATE/`, `PULL_REQUEST_TEMPLATE.md`, `CODEOWNERS`, `dependabot.yml`, `resolvers.toml`) with zero forced migration.

## Everyday `K-Flow` commands (Two-Tier Hybrid CLI)

Every **Arks Kinetic** command works both under **`arks kinetic <subcmd>`** (`arks kinetic --help` prints the full map) and as a flat shortcut under the native **`arks`** personality. Classic `git` and `gh` personalities stay 100% isolated. Run `arks help --json` for machine discovery ([CLI personality](../cli-personality/)).

| Goal | Command (flat shortcut or `arks kinetic <cmd>`) | Notes |
|------|------------------------------------------------|-------|
| Inspect active stacks & concurrency | `arks sl`, `arks sl --all`, `arks sl --live` | Read-only safe on classic repos; shows virtual lanes, linked worktrees, and workspaces; `--live` adds PR/CI badges; `-r <revset>` filters |
| Single-path virtual lanes *(v2.0 active target)* | `arks lane create|list|status|apply|unapply|assign|commit|absorb|retire|push` | Isolate parallel tasks inside one checkout (`arks kinetic lane ...` alias; not yet clean-room verified) |
| `ChangeUid`-tracked bookmarks *(v2.0 active target)* | `arks bookmark create|move|rename|delete|track|list` | Follow rewrites across `amend`/`absorb`/`stack sync` and sync `refs/heads/<name>` (`arks kinetic bookmark ...`; not yet clean-room verified) |
| Create & navigate drafts | `arks draft -m "..."`, `arks next`, `arks prev` | Optional `--intent`, `--task`, `--agent` headers; full `--json` support |
| Amend & route hunks | `arks amend [--to <rev>]`, `arks absorb [-n]` | Auto-restacks descendants while keeping `ChangeUid`; full `--json` support |
| Split & fold history | `arks split --paths <p1,p2> -m "..."`, `arks fold --from <a> --into <b>` | Non-interactive, script-friendly history shaping with `--json` |
| Multi-parent megamerge | `arks kinetic compose <rev1> <rev2> [-m "..."]` | Composes parallel streams non-modally via algebraic `K-Merge` (alias `arks compose`) |
| Resolve divergent changes | `arks kinetic converge [<change-uid>]` | Merges divergent rewrites sharing one `ChangeUid` (alias `arks converge`) |
| Inspect non-blocking conflicts | `arks conflict list [--json]`, `arks conflict inspect [<rev>] [--json]` | Read-only safe on classic repos; edit files and run `arks amend` to propagate |
| Full undo & time-travel | `arks undo [--preview\|-i]`, `arks redo`, `arks op log\|restore\|revert` | Full `--json`; query past states via `--at-op <id>`; compact with `gc-journal` |
| Portable history notes | `arks history status\|export\|import\|sync [<remote>] [--json]` | Mirrors & recovers `ChangeUid`, lineage, provenance & attestations via `refs/notes/arks/meta` |
| Parallel workspaces & swarms | `arks workspace` (alias `ws`), `arks worktree`, `arks sandbox`, `arks swarm integrate` | Unified `worktree` / `ws --colocate`, Tier 1A/1B (`--cow --share-cache`), attested sandboxes, and atomic fan-in |

## Single-path virtual lanes (`arks lane`) & `ARKS_LANE`

> [!NOTE]
> **Status honesty:** Single-directory virtual lanes (`arks lane`), `ChangeUid`-tracked `arks bookmark`, unified `worktree` / `ws` registration, and `--share-cache` are active `v2.0` target capabilities under rollout and are **not** yet covered by the clean-room verification receipts below.

Run multiple disjoint tasks inside **one physical checkout** (sharing one IDE, LSP, and build cache) without stashing or switching branches. Lane manifests stay inside `.git/arks/kinetic/lanes/` so `.git` remains `git fsck --full --strict` clean, and every mutation records a `K-Journal` entry reversible via `arks undo --preview`:

```bash
# Create and list virtual lanes (read-only list/status never auto-enable Kinetic):
arks lane create feat-auth --intent "add JWT middleware"
arks lane create fix-typo --from main --no-apply
arks lane list --json
arks lane status feat-auth

# Bind unassigned files or line ranges, or auto-attribute edits via ARKS_LANE / lease:
arks lane assign src/auth/mod.rs src/lib.rs:12-20 --lane feat-auth
ARKS_LANE=feat-auth arks lane status
arks lease acquire --path src/auth --lane feat-auth --holder agent-01 --ttl 300 --json

# Toggle lane projection in the working directory, route hunks, commit, and push independently:
arks lane unapply fix-typo
arks lane apply fix-typo
arks lane absorb --lane feat-auth --dry-run
arks lane commit feat-auth -m "feat(auth): validate bearer tokens"
arks lane push feat-auth --remote origin --onto main --force-with-lease

# After the work landed in HEAD (merge, rebase, or squash), retire the lane without --force:
arks lane retire feat-auth
```

- **Disjoint isolation:** `arks lane commit <name>` extracts only `<name>`'s owned files and hunks while keeping sibling applied lanes' uncommitted working-tree edits intact.
- **One change per commit:** each new `arks lane commit` gets its own `Arks-Change-Id`, so `k-<id>` names one commit of the lane. The lane's first commit carries the change id shown by `arks lane list`; `arks lane commit --amend` keeps the id of the commit it replaces.
- **Same-hunk fail-closed safety:** Overlapping uncommitted hunks across two lanes fail closed on `lane commit` instead of mixing edits, and `arks conflict list` / `arks undo --preview` remain available.
- **Retire landed lanes:** `arks lane retire <name>` removes a lane whose work is already in `HEAD`, either because its commits are ancestors of `HEAD` or because `HEAD` holds the lane's change at every path it touched (this recognises squash merges). It refuses lanes that have not landed or still own uncommitted edits, records a journal entry so `arks undo` restores the lane, and never touches the working tree. `arks lane delete --force` on a landed lane prints a notice pointing at `retire`. The check compares against the local `HEAD` only, so update the checkout first. `arks lane status` and `arks sl` show the same decision beforehand: a landed lane is marked `[landed: ancestry]` or `[landed: content]` in `lane status` (`"landed"` with `--json`) and `[lane:<name>:landed:<how>]` in `sl`.
- **Stale state after stock Git:** If a new file owned by a lane is removed before it was committed (`git clean`, `rm`), `arks lane status` marks it `(missing; run: arks lane repair <name>)` and `arks lane commit` refuses with `nothing to commit` instead of writing an empty commit. If `refs/arks/lanes/<name>` was deleted, `arks lane list`, `arks lane status`, and `arks sl` flag the lane (`[ref missing]`, a warning, `[lane:<name>:ref-missing]`), and `arks lane repair <name>` recreates the ref from the lane record.
- **Committed content put back to `HEAD`:** `git stash`, `git restore <path>` and `git checkout -- <path>` also remove the committed, not yet landed content a lane projects onto that file. `arks lane status` then warns on the lane and `arks lane commit` refuses instead of committing the removal of its own earlier commit. Bring the content back with `git stash pop` when a stash holds it, or with `arks lane repair <name> --restore-content`; pass `--allow-revert` to `arks lane commit` when the revert is intended.
- **When to use separate directories instead:** When parallel tasks touch conflicting `Cargo.toml` / lockfiles or need concurrent conflicting builds, spawn a CoW workspace (`arks ws spawn <id> --cow --profile <name> --share-cache`) or linked worktree (`arks worktree add` / `arks ws spawn --colocate`).

## First-class `arks bookmark` & unified `arks sl`

Name revisions with `arks bookmark` (`arks kinetic bookmark`) to keep branch pointers aligned automatically as commits evolve across `amend`, `absorb`, `split`, `fold`, `lane commit`, and `stack sync`:

```bash
# Create, inspect, and move bookmarks (synced bidirectionally with refs/heads/<name>):
arks bookmark create feat/auth -r @
arks bookmark list --all --json
arks bookmark move feat/auth --to @
arks bookmark rename feat/auth feat/auth-v2

# Manage remote tracking and clean up without dropping K-Journal history:
arks bookmark track feat/auth-v2@origin
arks bookmark delete feat/auth-v2
```

- **External `git` divergence safety:** If external `git` advances `refs/heads/<name>` concurrently with a Kinetic rewrite, the bookmark records a recoverable conflict (`arks bookmark list --conflicted`) rather than silently dropping commits; resolve it explicitly with `arks bookmark move <name> --to <rev>`.
- **Unified concurrency view:** When Kinetic mode is enabled, `arks worktree add|remove|prune` shares `K-Journal` workspace registration with `arks ws spawn --colocate`, and `arks sl` displays virtual lanes, linked worktrees, and CoW / in-memory workspaces in one view. When Kinetic mode is disabled, `arks worktree` stays a pure classic-Git no-op with zero `.git/arks/kinetic/` sidecar writes.

## Guarded auto-snapshot safety gates

Working-copy snapshotting in **Arks Kinetic** checks three built-in guards before touching `.git/objects/`:

1. **Size fence:** Large binaries above the byte limit are skipped with a warning (`arks lfs track <path>` or `.gitignore`) so they never bloat `.git/objects/`.
2. **Secret quarantine:** High-entropy secrets (cloud keys, API tokens, private key headers) are blocked before entering `.git/objects/`.
3. **`.git/HEAD` stabilization:** External tools (`cargo`, `rustc`, IDE Git plugins, `git status`) always see a valid `.git/HEAD` and index — never a broken state mid-edit.

Read-only queries (`arks sl`, `arks revset`, `arks conflict list|inspect`, `arks op log`, `arks doctor`) never mutate a classic repo or create `.git/arks/kinetic/` before you opt in.

## Revset queries & unified leases (`arks lease`)

Query commit graphs and working sets with the pure-Rust `arks-revset` evaluator:

```bash
arks revset 'mutable() & ~conflicts()'
arks revset 'ancestors(main) & author("alice")'
arks revset 'agent("*") & verified()'
arks revset 'mutable()' --json
arks revset 'lane(auth)'            # head commit of lane `auth`
arks ws spawn v1 --cow --from 'lane(auth)'
```

`lane(<name>)` names a lane head anywhere a revision is expected, and `lanes()` names all lane heads wherever a revset is accepted. In a Kinetic repository, Git-shaped verbs such as `arks show 'lane(auth)'`, `arks log 'lane(auth)'`, `arks diff main 'lane(auth)'`, and `arks rev-parse 'lane(auth)'` also resolve `lane(<name>)`; a ref or a file with that literal name still wins, and repositories without Kinetic Mode are unaffected. The `[lane:<name>]` label in `arks sl` is display-only.

Coordinate parallel sessions with **`arks lease`** (unified resource leases + Kinetic path/`ChangeUid` intent leases; also reachable via `arks kinetic lease`):

```bash
arks lease acquire --path crates/arks-core --holder agent-01 --ttl 300 --intent "refactor parser" --json
arks lease acquire --path crates/arks-auth --lane feat-auth --holder agent-02 --ttl 300 --json
arks lease list --json
arks lease check --holder agent-01 --path crates/arks-core --json
arks lease release --holder agent-01 --path crates/arks-core --json
```

## Portable history (`refs/notes/arks/meta`) & `arks.*` config

When working with teammates on stock `git`, GitHub, GitLab, or regulated repositories with strict `commit-msg` hooks, **Arks Kinetic** preserves commit identity, evolution predecessors, provenance, and attestation summaries without altering commit hashes or requiring teammates to install `arks`. Zero-coercion bidirectional Git interoperability and portable `refs/notes/arks/meta` history are Docker clean-room verified on `v2.0` (`396/396` tests PASS):

```bash
# Inspect portable notes wiring and local envelope coverage:
arks history status --json

# Mirror local .git/arks/kinetic/meta/ + attestations into standard git-notes(1):
arks history export

# Recover Kinetic lineage on a fresh plain git clone (opt-in remote sync):
arks history sync origin --enable-auto

# Stock git users can inspect the same notes natively without arks:
git log --notes=arks/meta -n 5
```

- **Stock `git` rewrite survival:** `arks kinetic enable` sets standard Git keys `notes.rewriteRef = refs/notes/arks/*`, `notes.rewrite.amend = true`, and `notes.rewrite.rebase = true`, so plain `git commit --amend` and `git rebase` automatically copy metadata notes to rewritten commits.
- **GitHub / GitLab Squash & Merge survival:** `arks stack submit` embeds `<!-- arks:meta ... -->` in PR descriptions so `arks stack sync` recovers lineage even after a web Squash & Merge rewrites commit OIDs.

All settings live in standard Git config files (`.git/config`, `config.worktree`, `~/.gitconfig`) so `git config` and `arks config` interoperate 1:1:

| Config key (`git config` / `arks config`) | Default | Behavior |
|---|---|---|
| `arks.history.notes` | `auto` | Mirror envelopes & attestations to `refs/notes/arks/meta` (`auto` \| `always` \| `off`) |
| `arks.history.sync` | `manual` | Remote `refs/notes/arks/*` sync policy (`manual` \| `push` \| `both` \| `off`) |
| `arks.history.trailer` | `auto` | Emit `Arks-Change-Id:` commit trailer (`auto` \| `always` \| `never` for strict hook repos; `off`, `false`, and `no` are synonyms of `never`). When disabled, lane, sandbox, draft, amend, restack, and `swarm integrate` commits carry no trailer and change identity lives in `refs/notes/arks/meta` and local envelopes |
| `arks.history.githubPrMeta` | `auto` | Embed `<!-- arks:meta ... -->` in GitHub/GitLab PR bodies (`auto` \| `off`) |
| `arks.hooks` | `auto` | Honor Git hooks at commit/push boundaries (`auto` \| `enforce` \| `off`) |
| `arks.snapshot.max-file-bytes` / `secret-guard` | `10485760` / `block` | Guarded auto-snapshot size fence & secret quarantine (`block` \| `warn`) |
| `arks.journal.retain` / `arks.fabric.enabled` | `30d` / `false` | Journal GC retention window & opt-in Commit Fabric mirroring |

A `pre-commit` hook may rewrite and re-stage the files of an `arks lane commit` (for example a formatter followed by `git add`). The lane commits the re-staged content, as `git commit` does. A new file the hook creates and stages joins the lane commit as well; when the lane cannot take that path (another lane owns it, or a lease refuses it), the commit stops and names the path.

A Kinetic command that writes the index waits up to five seconds for `.git/index.lock` and reads the index then, so what another command stages meanwhile stays staged. If the lock is still there, the command ends with an error that names the file, before it changes `HEAD` or a file of the work tree. Remove `index.lock` only when no other command is running. The Git commands do not wait for the lock, as `git` does not.

## `--json` error contract

When `--json` is passed and a command fails, `arks` emits `{"ok":false,"error":{"code":"...","message":"...","hint":"..."}}` using fixed machine-readable error codes. The envelope is printed once, on stdout; the plain-text `error: ...` line is not repeated on stderr, so a caller that captures both streams together still reads a single JSON document:

| `error.code` | Meaning |
|---|---|
| `usage_error` | Unknown flag, missing required option, or invalid CLI argument |
| `not_found` | Missing lane, revision, file path, ref, or workspace target |
| `not_a_repo` | Command invoked outside a valid Git repository (`exit 128`, as `git`) |
| `conflict` | Merge, rebase, or swarm integration conflict (`exit 3`) |
| `lock_timeout` | Bounded lock acquisition timed out (`index.lock`, `wt-*`, or `lane-*` lock) |
| `lease_held` | Action blocked because another holder/lane owns an active lease |
| `not_holder` | Lease release/renew attempted by a non-holder identity |
| `dirty_worktree` | Operation refused due to uncommitted/untracked local changes |
| `unsupported` | Requested command or option is not supported in this mode |
| `command_failed` | Non-zero child/Git failure without a more specific class |
| `error` | Unclassified operational failure |

## Clean-room verification summary

All **21/21** baseline **Arks Kinetic**, zero-coercion interoperability, and engine integrity suites (`G40–G60`) plus the **VL5 Virtual Lanes & Workspace Unification** clean-room suite (`244/244` tests + live Linux binary smoke, `git version 2.47.3`, `0` `G40` violations) pass Docker clean-room checks on the `v2.0` line with zero `v1.x` regressions and `0/140` OSV.dev advisories (`/dev/fuse` kernel mounts remain host-gated in containers, and the Windows ProjFS VFS backend remains explicitly deferred to a follow-up track):

| Verified area | Clean-room result | Receipt |
|---------------|-------------------|---------|
| **Virtual lanes, bookmarks, worktree & `--share-cache` (VL5)** | `244/244` clean-room tests + live Linux `arks` binary smoke (`lane` disjoint commit, `undo --preview`, `ARKS_LANE`/`lease --lane`, `bookmark`+`amend`, `worktree`/`ws`, `--share-cache`, `git fsck`), `0` `G40` violations | [VL5 receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261208213534-v210-vl5-kinetic-lanes/receipt.json) |
| **Clean-room IP & supply chain** | `0` license/IP violations (`Apache-2.0 OR MIT`), `0` `gix`/CELIR/stock-tool spawns, `0/140` OSV CVEs | [IP & license](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129161000-v200-g40-cleanroom-ip/receipt.json) · [integrated receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130015200-v200-g49-post-main-v130-sync/receipt.json) |
| **Dual-plane `git fsck` purity** | 1,000 randomized interleaved Kinetic + stock `git` writes (incl. conflicts), `0` `git fsck` errors, `0` tree leaks | [dual-plane receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129162000-v200-g41-dual-plane-fsck/receipt.json) |
| **Algebraic merge & 64-proc journal** | 256-seed cancellation & 4-commit stack propagation PASS; 64-process concurrent storm, `0` lost ops, `0` `.tmp` residue | [MVCC receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129162500-v200-g42-algebraic-mvcc-stress/receipt.json) |
| **`K-Flow` UX, Revsets & isolation** | Secret quarantine `0` bypasses, `v1.x` CLI oracle `0` regressions, strict `git`/`gh` personality isolation | [UX receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261129164000-v200-g43-kinetic-ux-and-personality/receipt.json) |
| **Two-Tier Hybrid CLI & adaptive factory** | `72/72` help cases, `arks help --json` (`128` commands incl. `history`), unified `arks lease`, read-only opt-in safety PASS | [CLI UX receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130034205-v200-cli-ux-governance/receipt.json) |
| **Zero-coercion bidirectional Git interop** | `396/396` tests PASS: `.git/arks/kinetic/` layout, `.arks/`↔`.github/` symmetry, `refs/notes/arks/meta`, `disable --purge` & `git gc` clean | [zero-coercion receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130110343-v200-g50-g54-zero-coercion-interop/receipt.json) |
| **Kinetic engine completeness & integrity** | `190/190` tests PASS: crash/pin-safe GC, racy-git `DirstateV2`, 10k-seed rename/criss-cross `K-Merge`, 100k `K-DAG` (191ms) + 5k revset fuzz, 19-op FUSE v7 + dynamic OS watcher, mixed chaos oracle + 1 GiB cgroup | [engine integrity receipt](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130210013-v200-g55-g60-kinetic-integrity/receipt.json) |

Dive deeper into each **Arks Kinetic** subsystem:
- [Workspaces & monorepo scale](../kinetic-workspaces/) — 100-agent `arks workspace`, 100k-commit graph (`K-DAG`), `dirstate-v2`, optional `--features vfs`
- [Stacks, `push --onto` & Kinetic UI](../kinetic-forge-ui/) — 32-agent zero-reject `push --onto`, Commit Fabric, Stacked PRs, embedded Zero-Node `arks ui`
- [Agent swarms & headless API](../kinetic-swarm/) — 24-agent `arks sandbox`, SHA-256 attestations, `arks swarm integrate`, zero-checkout cloud API

## Measured reliability, stability & performance

The compiled `v2.0` binary was measured in resource-capped Docker containers (`--cpus=2`, `--memory=768m`, stock Git **2.43.0**, `git fsck --full --strict` after every suite):

| Dimension | Measured Docker cgroup result | Integrity & resource footprint |
|---|---|---|
| **Kinetic stack & undo latency** | `sl` **`5.76ms`**, `revset` **`4.64ms`**, `undo` **`17.53ms`**, `redo` **`17.72ms`**, `amend` **`48.81ms`**, `draft` **`54.12ms`**, `absorb` **`77.24ms`** (p50) | `git fsck` clean, `0` dummy conflict entries |
| **Non-blocking conflict handling** | Conflicted swarm integrate **`37.71ms`** with delegation ticket; single-command `arks undo` **`16.15ms`** | `git fsck` clean during conflict and after rollback |
| **100-agent in-memory workspaces** | **`45.37 spawns/s`** (`p50 = 21.37ms`, `p95 = 25.61ms`) + 100 concurrent isolated writes | **`0`** cross-contamination, **`0`** `.tmp` residue |
| **32-agent concurrent `push --onto`** | **`32 / 32`** first-attempt success (**`0` rejections**), **`19.16 commits/s`**, p50 `740.13ms` | Server peak RSS **`17.0 MiB`**, **`fd_delta = 0`**, `git fsck` clean |
| **Embedded Kinetic UI Keep-Alive soak** | 256 Keep-Alive requests across `/graph`, `/stacks`, `/agents/topology` & API: p50 **`0.51ms`**, p95 **`1.23ms`**, p99 **`1.84ms`** | **`256/256`** HTTP 200, **`96/96`** strict CSP verified, **`fd_delta = 0`** |
| **24-agent autonomous swarm (12+12)** | 12 local attested sandboxes (`integrate` **`30.76ms`**) + 12 cloud API agents (**`12/12`** HTTP 201) in **`1.28s`** | **`24/24`** files landed, **`0`** rejections, **`fd_delta = 0`**, `git fsck` clean |
| **24-workload scale suite vs Git 2.43.0** | **`21/24`** workloads `<= 1.00×` Git (**`16/16`** on 10k monorepo: `add` `0.36×`, `commit` `0.22×`, `repack` `0.31×`), **`0.73×`** geomean | 1,000-commit pack **`0.98×`** (`637 KB` vs `653 KB`), peak RSS **`22.1 MiB`** |
| **Overload, chaos & 5-minute soak** | 100/100 commits (`71.13 c/s`), 48/48 Slowloris `408`, 180/180 Forge writes, `SIGKILL ×3`/`ENOSPC`/`EMFILE`/`SIGHUP ×10`, 300s soak (`46,669` 200s) | **`0` findings**, soak p95 **`1.58ms`**, peak RSS **`16.4 MiB`**, **`fd_delta = 0`** |

Receipts: [Kinetic benchmark report](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130022149-v2-0-kinetic-bench/report.md) · [24-workload scale report](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130021459-v2-0-scale-bench/report.md) · [Overload, chaos & soak report](https://github.com/modootoday/arks/blob/v2.0/.spec/evidence/20261130022115-v2-0-stress-s1-s6-zero-findings/report.md).

Reproduce locally inside Docker:

```bash
bash verify/bench/run-kinetic-bench-docker.sh --arks-bin target/release/arks
bash verify/bench/run-scale-docker.sh --arks-bin target/release/arks --repeats 3 --assert-targets
bash verify/stress/run-stress-docker.sh --profile overload --scenarios s1,s2,s3,s4,s5,s6 --soak-minutes 5 --arks-bin target/release/arks
```

## Next

[Workspaces & monorepo scale](../kinetic-workspaces/) [Stacks, push --onto & UI](../kinetic-forge-ui/) [Agent swarms & headless API](../kinetic-swarm/) [Built-in Agent Skills](../agent-skills/) [From Git / jj / Sapling](../migrating-from-jj-sapling/)
