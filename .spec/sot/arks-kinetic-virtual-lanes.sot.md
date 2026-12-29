---
id: sot:root/arks-kinetic-virtual-lanes
title: Kinetic Virtual Lanes, Bookmark Unification, and Shared-Cache Workspaces (v2.0)
status: active
created: 2026-12-08T09:00:00Z
updated: 2026-12-29T00:00:00Z
tags: [sot, v2, kinetic, virtual-lanes, bookmark, worktree, workspace, share-cache, design]
verify: manual
rel:
  depends_on:
    - research:root/20261208081500
    - adr:root/20261208090000
    - sot:root/arks-v2-nextgen-kinetic-architecture
    - sot:root/arks-v2-frontier-scale-vfs-agent-forge
    - sot:root/arks-repository-layout-and-history-preservation
    - sot:root/arks-lease
    - sot:root/lease-concurrency-intent
    - sot:root/arks-cli-personality-factory
    - sot:root/product-verification-clean-room
    - sot:root/storage-celir-boundary
    - sot:root/arks-built-in-agentic-skills
  governs:
    - .spec/plan/20261208090500-kinetic-virtual-lanes-rollout.plan.md
    - crates/arks-kinetic
    - crates/arks-lease
    - crates/arks-agent
    - crates/arks
---

# Kinetic Virtual Lanes, Bookmark Unification, and Shared-Cache Workspaces (`v2.0`)

Version **0.1.0** (SoT document revision — **not** a Cargo or product release tag).

**Honesty class: VERIFIED ON `v2.0` (DOCKER CLEAN-ROOM VL5 RECEIPT COMMITTED; WINDOWS PROJFS DEFERRED).**
Grounded in [[research:root/20261208081500]] and [[adr:root/20261208090000]], this Source of Truth defines the normative contract for single-path Kinetic Virtual Lanes (`arks lane`), `ChangeUid`-tracked `arks bookmark` synchronization, unified `worktree` / `ws` registration, and opt-in `--share-cache` Copy-on-Write (`CoW`) workspace acceleration on `v2.0`. Implementation proceeds through [[plan:root/20261208090500]]. Layer 1 (`arks lane`), Layer 2 (`arks bookmark` + `worktree`/`ws` unification + `sl`/`ui`), Layer 3 (`--share-cache`), and the `2.2.0` Agentic Skills/Plugin sync are verified by the Linux Docker clean-room VL5 receipt (`.spec/evidence/20261208213534-v210-vl5-kinetic-lanes/receipt.json`, `244/244` tests PASS, `0` `G40` violations, live binary `git fsck --full --strict` PASS; `dev_fuse_kernel_mount_available: false`, Windows ProjFS explicitly deferred to a follow-up R&D track).

---

## 1. Foundational Invariants & Personality Isolation

1. **Personality gate:** `arks lane` and `arks bookmark` (including `arks kinetic lane` and `arks kinetic bookmark` aliases) MUST dispatch strictly under `Personality::Arks` per [[sot:root/arks-cli-personality-factory]]. `ARKS_PERSONALITY=git` and `ARKS_PERSONALITY=gh` MUST remain 100% unchanged and regression-free.
2. **Engine & license purity:** All virtual-lane, bookmark, and cache-sharing logic MUST be implemented in pure Rust (`Apache-2.0 OR MIT`, `#![forbid(unsafe_code)]`) inside `arks-kinetic`, `arks-lease`, `arks-server`, `arks-agent`, and `arks`. Zero `gix`, zero CELIR ([[adr:root/20261119200000]]), zero external VCS code contamination (`jj`/`sapling`), and zero stock `git`/`gh`/Node/Python subprocess spawns.
3. **Standard `.git` purity:** `$GIT_COMMON_DIR` MUST remain 100% `git fsck --full --strict` clean at all times. Virtual lane manifests live exclusively inside the Kinetic Sidecar Plane under `$GIT_COMMON_DIR/arks/kinetic/lanes/` (ignored by stock `git`). No `.jjconflict-*` dummy trees or non-standard `core.repositoryformatversion` extensions may be written.
4. **Read-only safety:** Read-only inspection commands (`arks lane list`, `arks lane status`, `arks bookmark list`, `arks sl`) MUST NOT enable Kinetic mode or mutate `.git/arks/kinetic/` when Kinetic mode is disabled.
5. **Reversibility, lock ordering & CAS ref updates:** Every mutating `arks lane`, `arks bookmark`, or unified `arks worktree` operation (when Kinetic is active) MUST append an immutable `K-Journal` `Operation` capturing pre/post `RepoView` and lane state so `arks undo --preview` and `arks undo` restore exact prior state. `arks undo` (`undo_strict` / `preview_undo_strict`) MUST fail closed when `heads.len() > 1` until `arks converge` or `arks op restore <op-id>` resolves divergence. Multi-lock acquisition MUST follow total monotonic `(rank, slug)` ordering across `Repo (0) < RefTarget (1) < Worktree (2) < Workspace (3) < Bookmarks (4) < Lane (5)` both intra-thread and cross-process via `ARKS_ACTIVE_LOCKS`, and all Kinetic/CLI Git ref mutations MUST use fail-closed CAS operations (`update_if_absent`, `update_cas`, `set_symbolic_cas`, `delete_cas`).

### Primary Standards Cited

- Git working-tree, branch ref, and linked-worktree interchange: [`gitrepository-layout(5)`](https://git-scm.com/docs/gitrepository-layout), [`git-worktree(1)`](https://git-scm.com/docs/git-worktree), [`git-branch(1)`](https://git-scm.com/docs/git-branch), [`git-fsck(1)`](https://git-scm.com/docs/git-fsck).
- Single-directory virtual branch and hunk-ownership reference models: [GitButler Virtual Branches](https://docs.gitbutler.com/), [Jujutsu Bookmarks](https://jj-vcs.github.io/jj/latest/bookmarks/), [Jujutsu Working Copy & Workspaces](https://jj-vcs.github.io/jj/latest/working-copy/).

---

## 2. Layer 1 (P0) — Kinetic Virtual Lanes (`arks lane`)

### 2.1 CLI Surface

All subcommands below MUST accept `-h`/`--help` and `--json` for deterministic machine-readable output:

| Command | Contract |
|---|---|
| `arks lane create <name> [--from <rev>] [--intent <summary>] [--no-apply] [--json]` | Validate `<name>`, resolve `<rev>` (default current working-copy base / `HEAD`), generate a fresh 128-bit `ChangeUid`, write `.git/arks/kinetic/lanes/<lane>.json` with `applied: true` unless `--no-apply` is given, and record a `K-Journal` operation. |
| `arks lane list [--applied \| --unapplied] [--json]` | List all virtual lanes in the repository with `name`, `applied`, `base_commit_oid`, `head_commit_oid`, `change_uid`, `owned_files`, `owned_hunks` count, and optional `bookmark`/`intent`. |
| `arks lane status [<name>] [--json]` | Show detailed per-lane status (or all applied lanes + unassigned working-tree hunks/files when `<name>` is omitted), highlighting any overlapping or conflicted hunks without blocking on another lane's lock. |
| `arks lane apply <name> [--json]` | Re-project an unapplied lane's `head_commit_oid` delta (and any stored unapplied lane delta) onto the composite working tree via algebraic `K-Merge`; sets `applied: true`. |
| `arks lane unapply <name> [--force] [--json]` | Snapshot/preserve `<name>`'s uncommitted owned hunks/files onto the lane's state, remove them from the physical working tree, re-project remaining applied lanes, and set `applied: false`. |
| `arks lane assign <path-or-hunk-spec>... --lane <name> [--all-unassigned] [--force] [--json]` | Bind unassigned repo-relative file paths, untracked files, or `<path>:<start>-<end>` hunk selectors to `<name>`, or transfer ownership when no hunk overlap conflict exists (with `--force`, transferring stale/superseded lane files and hunks). |
| `arks lane commit <name> -m <msg> [--all] [--amend] [--json]` | Commit ONLY `<name>`'s `owned_files` and `owned_hunks` onto `<name>`'s `head_commit_oid` (anchored at `base_commit_oid`), preserving sibling applied lanes' uncommitted changes in the working directory and `.git/index`. |
| `arks lane absorb [--lane <name>] [--dry-run] [--json]` | Route uncommitted working-tree hunks automatically to matching applied lanes (or ancestor lane commits via existing `absorb` logic when unambiguous); `--dry-run` reports planned attributions without mutating disk. |
| `arks lane push <name> [--remote <name\|url>] [--onto <branch>] [--force-with-lease] [--json]` | Push `<name>`'s commit chain (`head_commit_oid`) cleanly to the target remote branch or `--onto <branch>` server-side integration endpoint without bundling sibling applied lanes. |
| `arks lane repair [<name>] [--json]` | Rebuild lane file/hunk ownership from active leases and the working tree, drop stale entries, and restore a missing `refs/arks/lanes/<name>`; see §2.10. |
| `arks lane retire <name> [--json]` | Remove a lane whose work has landed in the checkout `HEAD` (by ancestry or by content, including upstream squash merges) without `--force`; see §2.9. Refuses when the lane has not landed or still owns uncommitted files or hunks. |

All subcommands MUST also be reachable via `arks kinetic lane <subcommand>`.

### 2.2 Safe Lane-Name Validation

Lane identifiers MUST pass strict path-traversal validation before any disk path is constructed:

1. Length MUST be `1..=64` ASCII bytes.
2. Allowed characters: `[A-Za-z0-9._-]`, starting with `[A-Za-z0-9]`.
3. MUST reject empty strings, `.`, `..`, any `..` substring, `/`, `\`, `:`, `\0`, whitespace, control characters, leading `-`, and trailing `.` or `.lock`.
4. Canonical path resolution of `.git/arks/kinetic/lanes/<lane>.json` MUST stay strictly inside `$GIT_COMMON_DIR/arks/kinetic/lanes/`. Invalid names fail closed with usage/validation exit status before mutating `.git/arks/kinetic/`.

### 2.3 On-Disk Lane Manifest Schema

Each virtual lane persists atomically (`write_atomic` / `write_atomic_nosync`) at `$GIT_COMMON_DIR/arks/kinetic/lanes/<lane>.json`:

```json
{
  "schema": 1,
  "name": "feat-auth",
  "base_commit_oid": "0123456789abcdef0123456789abcdef01234567",
  "head_commit_oid": "89abcdef0123456789abcdef0123456789abcdef",
  "applied": true,
  "change_uid": "01jfh2k3m4n5p6q7r8s9t0vwxy",
  "owned_files": ["src/auth/mod.rs"],
  "owned_hunks": [
    {
      "path": "src/lib.rs",
      "base_start": 12,
      "base_count": 3,
      "new_start": 12,
      "new_count": 5,
      "hunk_hash": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    }
  ],
  "intent": "Optional short lane summary",
  "bookmark": "feat/auth",
  "updated_at_ms": 1796720400000
}
```

Required fields are `schema`, `name`, `base_commit_oid`, `head_commit_oid`, `applied`, `change_uid`, `owned_files`, and `owned_hunks`. The optional boolean `base_landed` (default `false`, omitted when `false`) records that `base_commit_oid` was advanced onto a commit observed in the checkout history (§2.8). Every entry in `owned_files` and `owned_hunks[*].path` MUST be a normalized repo-relative POSIX path without `..`, root prefixes, or NUL bytes.

### 2.4 Synthetic Composite Working-Tree Projection & Single-Lane Commit Invariants

1. **Composite projection:** When one or more lanes have `applied: true`, the single physical working directory represents the algebraic composition (`ConflictExpr::merge` / `merge_trees_algebraic` and optional symbol-aware `ast_merge`) of all applied lanes over the repository's composite integration base.
2. **Independent single-lane commit, ref pinning & `.git/index` invariant:** `arks lane commit <name> -m <msg>` MUST reconstruct an isolated Git tree by applying ONLY `<name>`'s `owned_files` and `owned_hunks` onto `<name>.head_commit_oid` (using Myers hunk patching against `<name>`'s base tree rather than copying sibling lanes' working-tree bytes), create a standard Git commit carrying `Arks-Change-Id: <lane.change_uid>` (unless suppressed by `.arks/policy.toml` `kinetic.publish = false`) and a `KineticEnvelope` under `.git/arks/kinetic/meta/`, pin the lane commit under `refs/arks/lanes/<name>` so stock `git gc --prune=now` never collects it, advance `<name>.head_commit_oid` (and ONLY an explicitly bound `bookmark` on new lane commits, restricting `advance_bookmarks_for_change_rewrite` to `--amend`), clear the committed hunks/files from `<name>`'s pending ownership diff, synchronize `.git/index` to `HEAD`'s tree so unintegrated lane commits never remain staged against trunk, and re-project the working directory so every sibling applied lane's uncommitted edits remain byte-for-byte intact. **User staging (#907):** an index entry that differs from the `HEAD` tree before the operation is the user's staging (`git add`, `git add -p`, `git rm --cached`) and MUST survive `arks lane commit`, `arks lane apply`, `arks lane unapply`, and `arks swarm integrate`: a staged modification stays staged, a staged new file stays in the index, and a staged deletion stays absent. Synchronizing the index refreshes only entries that matched the old `HEAD` tree. When `arks swarm integrate` moves `HEAD` and the new `HEAD` tree also changes a path the user had staged, the staged entry is kept and the command MUST warn with the path, so the next `git commit` is a visible decision and not a silent revert. Exception (#996): when the work-tree file of that path already equals the new `HEAD` blob, and the staged blob is content the old `HEAD` tree already had (at that path or at another one, as after `git mv`), the staged entry carries nothing of the user's own; it is dropped, the index follows the new `HEAD`, and no warning is printed. An unborn `HEAD` and `arks undo` restoring a recorded index tree other than the `HEAD` tree keep the exact-sync behavior.
3. **Immutable-head snapshot guard & remote pre-validation (#769):** Guarded auto-snapshotting (`snapshot_working_copy`) MUST treat commits not in `Visibility::Draft` (e.g. `Visibility::Public`) or reachable from any `refs/remotes/*` or `refs/tags/*` reference as immutable and MUST NOT amend them in place (spawning a new draft child instead without moving published local branches such as `main`). `arks push --onto` and `arks lane push --onto` MUST validate remote HTTP capability before running any working-copy snapshot and skip working-copy snapshotting when an explicit `-r <rev>` is supplied. When that validation finds a plain Git remote, the error MUST name only commands that work as written (#988): `--fallback` is an option of `arks push --onto` and is not accepted by `arks lane push`, so the hint MUST spell the complete `arks push --onto <branch> [<remote>] [-r <rev>] --fallback` invocation for the revision being pushed (the lane head for `arks lane push --onto`) and MUST NOT tell the user to pass `--fallback` to the failing verb. That fallback is a standard `arks push` of the revision to the target branch (no server-side rebase), so a target that has moved is refused as non-fast-forward.
4. **Unapply/apply round-trip:** `arks lane unapply <name>` MUST persist `<name>`'s uncommitted owned hunks/files in an internal snapshot commit (referenced by `<name>.head_commit_oid` or lane unapplied-stash metadata inside the lane manifest and `K-Journal` operation) before stripping `<name>`'s edits from disk, so a subsequent `arks lane apply <name>` restores those edits losslessly.

### 2.5 Auto-Attribution (`ARKS_LANE` and `arks lease`) & Strict Lease Mode (#770, #857)

1. **`ARKS_LANE=<name>` environment binding:** When `ARKS_LANE` is set to a valid existing lane name and strict lease mode is disabled, Kinetic working-copy attribution (`snapshot`, `lane status`, `lane assign --all-unassigned`, and `lane commit <name> --all`) binds newly created untracked files and unassigned modified hunks to `<name>` unless already owned by another applied lane, and emits a stderr warning whenever hunks outside active lease scopes are claimed by `ARKS_LANE`.
2. **Strict lease mode (`[kinetic] require_lease = true` / `arks.lane.requireLease = true`):** When configured, auto-attribution via ambient `ARKS_LANE` is suppressed so unleased edits remain unassigned until covered by an active lane-bound lease or an explicit `arks lane assign`. Concurrent multi-session shared checkouts require lane-bound leases or explicit assignment for deterministic correctness.
3. **Unconditional live-lease fencing (#857):** Even when `require_lease` is `false`, `arks lane commit` MUST refuse committing any touched path covered by another lane's active non-expired intent lease (`epoch` fencing).
4. **Lease-coupled attribution & takeover (#857):** `arks lease acquire (--path <prefix> | --symbol <file#kind:name> | --change <uid>) --lane <name> [--take-hunks]` MUST validate `<name>`, record `lane: Some(<name>)` on the scoped intent lease in `.git/arks/leases/intent.json`, enforce lease conflict rules against sibling holders/lanes, and auto-attribute uncommitted edits matching that leased scope to `<name>`. Passing `--take-hunks` (or `arks lane assign --force <path> --lane <name>`) transfers expired/superseded lanes' `owned_files` and `owned_hunks` under that scope cleanly within a `K-Journal` operation; `arks lane unassign <path> --lane <name>` releases both file-level and hunk-level ownership on `<path>`.

### 2.7 Scoped OS Advisory Locking & Lock-Free Hook/Build Execution (#851)

1. **OS kernel advisory locks (`std::fs::File::try_lock()`):** Lane and worktree locks under `$GIT_COMMON_DIR/arks/kinetic/lanes/.locks/` MUST use persistent lock files backed by OS kernel advisory locks (`flock` / `LockFileEx`, `#![forbid(unsafe_code)]`) so process crashes or `SIGKILL` release locks instantaneously (`0 ms`) without multi-minute stale-lock delays or racy lockfile deletion. Active lock holders write diagnostic metadata (`pid`, `ts_ms`, `scope`, `cmd`) to a sibling `.meta` sidecar reported on contention timeout.
2. **Minimal lock granularity & fixed ordering:**
   - **Lock-free:** `lane list`, `lane status` (non-blocking `try_lock` fallback when contended), `preview_lane_commit_tree`, `pre-commit`/`prepare-commit-msg`/`commit-msg`/`post-commit` hooks, GPG/SSH commit signing, and content-addressed ODB blob/tree/commit construction.
   - **Per-lane (`lane-<name>.lock`):** single-lane manifest and `refs/arks/lanes/<name>` CAS updates.
   - **Per-worktree (`wt-<worktree_id>.lock`):** short-lived critical sections mutating shared working-tree projection, `.git/index` sync, or cross-lane ownership maps within one worktree (zero contention across separate linked worktrees; strict lock order `wt-*` before `lane-*` to prevent deadlocks).
   - **Per-target-ref (`ref-<target>.lock`) and cross-worktree `swarm integrate` serialization:** `arks swarm integrate --onto <target>` MUST canonicalize symbolic `HEAD`/`@` and shorthand ref prefixes (`heads/`, `tags/`, `remotes/`) to the underlying canonical ref BEFORE acquiring the repository-wide `ref-<target>.lock`, acquiring `wt-<worktree_id>.lock`, checking `refuse_onto_branch_checked_out_elsewhere`, or reading any ref or view. It MUST fail closed if opening the lock repository fails, reject zero-commit lanes (`head_commit_oid == base_commit_oid`) cleanly rather than landing `base_commit_oid`, delete integrated lanes only under per-lane lock while skipping lanes applied in sibling worktrees, and update non-checked-out target refs with initial-snapshot expected-old compare-and-swap (`Some(&target_oid)`), so concurrent integrates from sibling worktrees serialize cleanly without silent commit loss. Candidate tokens that do not resolve as a revset or workspace ID fall back to matching a virtual lane name (`lanes/<name>.json` head commit) before failing.
   - **Per-workspace (`ws-<id>.lock`):** `arks workspace spawn`, `arks workspace exec`, and `arks workspace remove` MUST hold the per-workspace lock across uniqueness checks, record load/creation, hook/commit execution, symlink-safe workspace writes (`canonicalize` containment under `root_path`), CAS symbolic branch ref validation and updates (`Some(&expected_base_oid)`), index sync, and record persistence so concurrent workspace spawns reject duplicates cleanly and concurrent workspace commits form a single linear chain with zero orphaned commits or external-commit overwrites. `arks workspace exec --commit` releases `ws-<id>.lock` before best-effort `post-commit`.
   - **Bookmarks (`bookmarks.lock`):** mutating bookmark verbs (`create`, `move`, `rename`, `delete`, `track`, `untrack`) and `swarm integrate` bookmark reconciliation MUST hold `bookmarks.lock` across existence/ancestry validation, ref updates, and `K-Journal` commits, skipping bookmarks checked out in any worktree and using snapshot expected-old CAS so concurrent `bookmark create` yields strictly one winner and reconciled bookmarks never resurrect deleted branches.
   - **Global lock acquisition order & fast-fail guards:** callers holding multiple scopes MUST acquire locks strictly in monotonic rank order `Repo` (0) -> `RefTarget` (1) -> `Worktree` (2) -> `Workspace` (3) -> `Bookmarks` (4) -> `Lane` (5). `HELD_LANE_LOCKS` MUST reject any cross-scope rank inversion immediately without blocking, and hook subprocesses receive active lock slugs in `ARKS_ACTIVE_LOCKS` so reentrant `arks` invocations on an already-held lock fail fast (<1 ms) instead of timing out across `LANE_LOCK_TIMEOUT`.
   - **`arks swarm integrate` holds the per-worktree lock for the whole command (#1018):** integrate reads the target branch, replays onto it and writes the result back, so two integrates of one checkout that both read the old target would each report success while the later ref write dropped the earlier one. The lock is taken before any ref or view is read, which serialises them; each later integrate then replays onto the target the earlier one wrote. This is an exception to the short critical sections above (hooks run by integrate execute while it is held). Integrates started from different worktrees are serialised on the shared target branch via `ref-<target>.lock` above.
   - **`arks op restore` holds the per-worktree lock for the whole command (#1737):** it compares `HEAD`, the index and the files before it writes them. Two restores of one checkout side by side read each other's half-done state, refused, or left the index with the entries from before. The lock is taken before any of them is read.
3. **Bounded wait for `index.lock` (#1737):** a Kinetic command that writes `.git/index` MUST wait for `index.lock` for at most five seconds, MUST read the index only after it has the lock, and MUST keep the lock until the index is written. A command that moves `HEAD` or a branch MUST take the lock before it moves them. An entry that another command has staged or taken out of the index since the command began, during the wait too, MUST stay so in the index that is written. A lock that is still held after the wait ends the command with a message that names the lock file, and the index is not written. Commands of the `git` personality MUST NOT wait: they refuse at once, as Git does.

### 2.6 Same-Hunk Overlap & Conflict Handling

1. **Fail-closed on `lane commit`:** If two applied lanes assert overlapping `owned_hunks` on the same `path` (overlapping base line intervals) or a modified hunk in the working tree overlaps another lane's already-owned hunk without disambiguation, `arks lane commit <name>` MUST fail closed (non-zero exit, zero partial commit or working-tree loss) and identify the conflicting lane, path, and line span.
2. **Structured conflict manifests:** When algebraic `lane apply` or `compose` encounters a same-hunk conflict, `arks` MUST materialize a structured `ConflictManifest` under `.git/arks/kinetic/conflicts/` (inspectable via `arks conflict list|inspect`) while leaving standard `.git` `fsck`-clean and reversible via `arks undo --preview`. For `lane apply`, the conflict is also recorded on the lane and finished as §2.14 describes.
3. **Refusal wording & machine code (#898):** Lane ownership, overlap, and projection refusals MUST be reported as `lane conflict: <detail>` and MUST NOT reuse the algebraic conflict-expression parser wording (`invalid conflict expression:`), which is reserved for malformed `ConflictExpr` terms. With `--json`, these refusals carry `error.code = "conflict"`.

### 2.8 Lane Base Advancement onto Landed Commits & Checkout-Behind Guard (#899, #902)

The composite projection of §2.4 is `HEAD + sum(lane.head - lane.base)`. Once part of a lane's chain is contained in `HEAD`, keeping the old base makes the next commit of that lane a three-way change against content `HEAD` already has, and a later edit to the same file is refused as a conflict although no other lane is involved.

1. **Integration re-points the lane.** When `arks swarm integrate` lands cleanly (no conflicts) and an applied lane's `head_commit_oid` is one of the integrated source commits, the lane's `head_commit_oid` and `base_commit_oid` MUST both move to the corresponding integration commit, provided that commit is contained in the checkout's `HEAD` after the integration. `refs/arks/lanes/<name>` follows the lane head, and `base_landed` becomes `true`; `--json` lists the lanes under `repointed_lanes`. Undoing the integration restores the lane state recorded before it. A lane whose integration commit is not contained in `HEAD` (for example `--no-attach-head` with `HEAD` elsewhere) is left unchanged.
2. **Lazy advancement.** Before `arks lane commit`, and during `arks lane status` when the worktree lock is free, each applied lane's `base_commit_oid` MUST advance to the newest commit of its own first-parent chain (`base..head`) that is contained in `HEAD`, setting `base_landed`. This covers lanes fast-forwarded into the checkout by stock Git and lanes integrated by earlier releases. Advancement never changes the projected working tree: the part of the chain it drops from the lane delta is, by definition, already in `HEAD`.
3. **Checkout-behind guard.** When a lane has `base_landed` and the checkout's `HEAD` is a strict ancestor of the lane's `base_commit_oid` (a stock `git reset`, a sync script, or a checkout of an older commit moved the checkout back), `arks lane commit <name>` MUST refuse without creating a commit, naming the lane, its base, and the current `HEAD`, and `arks lane status` MUST report the same condition as a warning on that lane. The difference between the lane's landed work and the rewound checkout is never attributed to the lane as a pending change.
4. **Bounded ancestry.** Containment checks walk commit ancestry bounded by commit time relative to the lane base and by a fixed commit budget; when the bound is exceeded the lane is treated as not landed and behaves as before this section.
5. **A lane without commits follows the checkout (#986).** An applied lane with `head_commit_oid == base_commit_oid` contributes nothing to the projection. A lane created on the checked-out `HEAD` records that in the optional manifest boolean `follows_checkout`. For such a lane, when its base is a strict ancestor of the checkout's `HEAD`, the lazy advancement of item 2 MUST move both `base_commit_oid` and `head_commit_oid` to `HEAD` (`base_landed` is left as it is). A lane created from another revision (`arks lane create --from <rev>` naming a commit other than `HEAD`) keeps its base, and so does a lane whose manifest predates the field; recreating such an empty lane gives it the new behaviour. The lane's first commit is then built on the checked-out `HEAD`, so an edit next to lines a newer commit added is a plain addition, not a conflict with the lane base. The ancestry check is bounded as in item 4.
6. **Index handed to commit hooks (#978).** The index a `pre-commit` hook of `arks lane commit` reads (`GIT_INDEX_FILE`) MUST hold the checked-out `HEAD` tree with only the paths this commit changes (lane head tree against the new commit tree) taken from the new commit tree. `git diff --cached` inside the hook then lists the commit's own change, also when the lane head lags `HEAD`. On an unborn `HEAD` the index holds the new commit tree.
7. **Out of scope here.** A lane whose landed commit reached `HEAD` only as a replayed copy with a different object ID (#905) or as an upstream squash (#904), and a general command to move a lane base forward onto unrelated new history, are not covered by this section.

### 2.9 Retiring Landed Lanes (`arks lane retire`, #904)

A lane whose work already reached `HEAD` (including by an upstream squash merge, where the lane commits are not ancestors of `HEAD`) otherwise needs `arks lane delete --force`, which also discards work that has not landed. `arks lane retire <name>` removes only lanes that have landed.

1. **Landed criterion.** A lane is landed when at least one of the following holds against the current checkout `HEAD`:
   - **Ancestry:** the lane's `head_commit_oid` is contained in `HEAD`, or `head_commit_oid == base_commit_oid` and `base_landed` is `true` (§2.8) and the checkout is not behind the lane base (§2.8 item 3).
   - **Content:** for every path that differs between the tree of `base_commit_oid` and the tree of `head_commit_oid`, `HEAD`'s entry at that path (mode and object ID, or absence for a deleted path) equals the lane head's entry. A lane whose base and head trees are identical has no changed paths and is never landed by content.
2. **Pending work blocks retirement.** A lane that still owns uncommitted files or hunks MUST NOT be retired, regardless of the criterion above. The refusal names the lane and tells the user to commit, unassign, or delete it with `--force`. A lane that is not landed is refused without mutation and the message names the `HEAD` it was compared with.
3. **Effect.** Retirement runs under the worktree lock followed by the lane lock (§2.7), deletes `<lane>.json` and `refs/arks/lanes/<name>`, releases the lane's intent leases, and records a `K-Journal` operation together with a `LaneOpSnapshot` so `arks undo` restores the lane manifest and ref. It does not change the working tree, the index, or any branch: for a landed lane the projected delta of §2.4 is already part of `HEAD`. With `--json` the result carries `ok`, `retired`, `landed_by` (`"ancestry"` or `"content"`), `deleted_ref`, and `op_id`.
4. **Delete notice.** When `arks lane delete <name> --force` removes a lane that satisfies item 1, it MUST print a notice naming `arks lane retire`, and with `--json` it MUST set `landed_by` to the matching value. Deletion behaviour is otherwise unchanged.
5. **Known limits.** The content criterion compares only against `HEAD`; it does not fetch or consult remotes. It misses a squash whose result was edited afterwards on the same paths (the lane then reads as not landed) and treats a lane as landed when `HEAD` happens to hold identical bytes at every changed path for unrelated reasons. Ancestry checks keep the bounds of §2.8 item 4; when the bound is exceeded only the content criterion applies.
6. **Landed marker (#929).** `arks lane status` and `arks sl` MUST report, for every lane they list, the result of the same landed decision as item 1, evaluated against the current checkout `HEAD` by the same routine `arks lane retire` uses, so the marker and the verb never disagree on the criterion. The marker is read-only and adds no history walk beyond the bounds of item 5. With `--json`, `arks lane status` sets `landed` on the lane entry and `arks sl` sets `landed` on the lane object, to `"ancestry"` or `"content"`; the field is omitted when the lane is not landed. In text output `arks lane status` appends `[landed: ancestry]` or `[landed: content]` to the lane line, and `arks sl` renders the lane badge as `[lane:<name>:landed:<ancestry|content>]`. The marker states item 1 only: a landed lane that still owns uncommitted files or hunks is marked but remains blocked by item 2, so `arks lane status` prints the hint `retire with: arks lane retire <name>` only for a marked lane that owns no uncommitted files or hunks and is not applied in another worktree.

### 2.10 Stale Lane State After Stock Git (#908)

A stock Git command can change the working tree or delete `refs/arks/lanes/<name>` without updating the lane manifest. The manifest then describes state that no longer exists.

1. **Vanished owned new file.** An entry of `owned_files` is vanished when the path exists in none of: the working tree, the composite committed tree of §2.4, and the tree of the lane's `head_commit_oid`. This is the state left when an untracked file owned by a lane is removed (`git clean`, `rm`) before it was committed. A path that is absent from the working tree but present in one of those trees is a deletion and is not vanished; it commits as before.
2. **Status marks vanished files.** For a lane applied in the current worktree, `arks lane status` MUST NOT count a vanished file in `pending_files`, MUST mark it in text output as `file  <path> (missing; run: arks lane repair <name>)`, and with `--json` MUST list it under `vanished_files` on the lane entry (omitted when empty). `arks lane status` does not rewrite the manifest for this; `arks lane repair` drops the entry and counts it under `removed_clean_files`.
3. **No commit from vanished files only.** `arks lane commit` MUST ignore vanished files when it builds the lane commit. When nothing else is owned (after `--all` attribution), it MUST refuse with `nothing to commit` naming the lane and the vanished paths, exit non-zero, and write no commit, ref, manifest, or `K-Journal` change. When other owned files or hunks remain, the commit proceeds with those, and the vanished entries are removed from the lane's `owned_files` by that commit. `--amend` without owned files or hunks (message-only amend) is unchanged.
4. **Missing lane ref.** A lane is expected to have `refs/arks/lanes/<name>` when `head_commit_oid != base_commit_oid` (a lane that never committed has no ref). When the ref is expected and absent, `arks lane status` MUST add a warning naming the ref and `arks lane repair <name>` to that lane's `warnings`; `arks lane list` MUST append `[ref missing]` to the lane line and with `--json` set `ref_missing: true` on the lane object (omitted otherwise); `arks sl` MUST render the badge as `[lane:<name>:ref-missing]` (after any `unapplied` / `landed` parts) and with `--json` set `ref_missing: true` on the lane object (omitted otherwise). These checks are read-only.
5. **Repair restores the ref.** `arks lane repair` MUST recreate an expected and absent `refs/arks/lanes/<name>` at the lane's `head_commit_oid` when that commit exists in the object store, under the worktree lock followed by the lane lock (§2.7), and record it in the `K-Journal` operation of the repair. With a lane name it covers that lane (a named repair still requires the lane to be applied in the current worktree); without one it covers every lane in the repository regardless of `applied` state or owning worktree. Each repaired lane entry reports `refs_restored` (`0` or `1`) with `--json`, and `+refs=<n>` in text output. A ref that exists is never moved by repair, and a lane whose head commit is missing from the object store is left as is and keeps the warning of item 4.
6. **Out of scope here.** A lane ref that exists but points at a commit other than `head_commit_oid`, and a workspace whose linked worktree was removed by stock `git worktree remove`, are not covered by this section.

### 2.11 Committed Lane Content Reverted by Stock Git (#950)

A stock Git command that puts a file back to its `HEAD` content (`git stash`, `git restore <path>`, `git checkout -- <path>`) also removes the committed, not yet landed content that applied lanes project onto that file (§2.4). Read against the lane head, the working tree then shows that content as removed, and a lane commit would record the removal of the lane's own earlier commit.

1. **Reverted path.** For a lane applied in the current worktree, a path is reverted when all of the following hold: the path differs between the tree of `base_commit_oid` and the tree of `head_commit_oid`; the working-tree content at the path equals the entry of the checkout `HEAD` tree at that path (or the path is absent from both); and that `HEAD` entry differs from the lane head's entry. The last condition excludes a lane whose content already reached `HEAD` as identical bytes (§2.9 content criterion). A lane with `head_commit_oid == base_commit_oid` has no reverted paths.
2. **Status warns.** `arks lane status` MUST add a warning naming the reverted paths and the two commands of items 3 and 4 to that lane's `warnings`, and with `--json` MUST list the paths under `reverted_paths` on the lane entry (omitted when empty). The check is read-only and uses the working-tree scan status already performs.
3. **Commit refuses.** `arks lane commit <name>` (with or without `--all` or `--amend`, except a message-only amend) MUST refuse when the lane has a reverted path, exit non-zero, and write no commit, ref, manifest, or `K-Journal` change. The message names the lane, the reverted paths, and how to bring the content back. `--allow-revert` skips this check for a user who reverted the file on purpose; the commit then records the removal as before this section.
4. **Repair restores the content.** `arks lane repair [<name>] --restore-content` MUST write the composite committed content of §2.4 back to every reverted path of the named lane (or of every lane applied in the current worktree when no name is given) before it rebuilds ownership, so the hunk records that described the removal are dropped as stale by the same repair. Because a reverted path holds exactly its `HEAD` content, this overwrites no uncommitted edit. Other paths are not touched, and the index, lane heads, and refs do not change. Text output lists each path as `restored <path>`; with `--json` the paths are listed under `restored_content` (omitted when empty). Without the flag, repair does not write lane content to the working tree.
5. **Known limits.** Only whole-file reverts to `HEAD` content are detected. A partial revert (some of the lane's committed lines removed, other edits kept) is an ordinary edit and commits as before. When a stash holds the user's own uncommitted edits to the same file, `git stash pop` brings both back and is the better recovery; after `--restore-content` the same pop can conflict on that file, as it would after any edit made while the stash was in place.

### 2.12 Change Identity of Lane Commits (#952)

A `ChangeUid` names one change: the commits that carry it are successive rewrites of each other, and two active commits with the same `ChangeUid` are a divergence (§3.2 item 2). A lane's `change_uid` is created with the lane (§2.1) and identifies the lane.

1. **One change per new lane commit.** `arks lane commit <name>` MUST give the commit it creates the lane's `change_uid` only when no active commit carries that `ChangeUid` yet (the lane's first commit). Every later new commit of the lane MUST get a freshly generated `ChangeUid`, so `Arks-Change-Id`, `k-<id>`, and `arks log -r k-<id>` name exactly one commit of the lane chain.
2. **Rewrites keep the identity.** `arks lane commit --amend` replaces the lane head and MUST keep the `ChangeUid` of the commit it replaces. Rewrites by `arks amend`, `arks absorb`, `arks restack`, and linear `arks swarm integrate` replay keep the `ChangeUid` of the rewritten commit as before.
3. **Lane manifest unchanged.** The lane's own `change_uid` field does not change when the lane commits; `arks lane list`, `arks sl`, and change-bound intent leases keep resolving it to the lane. With `--json`, `arks lane commit` reports the `ChangeUid` of the commit it created under `change_uid`.
4. **Existing history.** Lane commits created before this section keep the shared `ChangeUid` they were written with; no command rewrites them.

---

### 2.13 Whole-Working-Tree Snapshots While Lanes Are Applied (#993)

`arks draft` and `arks amend` (and the MCP tools `arks_draft`, `arks_amend`) snapshot the whole working tree into the working-copy commit. In a checkout with applied lanes that snapshot would take every lane's applied commits and every uncommitted lane edit into one anonymous commit and detach `HEAD`, leaving the lane holders with nothing to commit.

1. **Refusal.** While a lane applied in the current worktree holds work there, these verbs MUST refuse before they snapshot or move anything, and name the lanes. A lane holds work when it owns uncommitted files or hunks, or when `head_commit_oid` differs from `base_commit_oid` and the lane is not landed (§2.9).
2. **No lane work, no refusal.** Applied lanes without commits and without owned changes do not block; neither do lanes applied only in another worktree, nor unapplied lanes.
3. **Not covered.** Classic `arks commit -a` over a path leased to another holder is not checked by this rule.
4. **Auto-attribution.** Because `draft` refuses while applied lanes hold work, it is not an attribution point of §2.5 item 1: a lane takes the edits that `ARKS_LANE` names through `snapshot`, `lane status`, `lane assign --all-unassigned` or `lane commit <name> --all`.

### 2.14 Lane Applied With Conflicts (#982)

`arks lane apply` re-projects a lane whose committed changes (`base_commit_oid..head_commit_oid`) may overlap changes the checked-out `HEAD` made since. Such a conflict is not a projection error: the lane is applied, the conflicted files hold the merge result with conflict markers, and the conflict stays visible until it is finished or aborted.

1. **Record.** The lane manifest carries the optional field `apply_conflict` with `manifest_id` (a `ConflictManifest` whose sides are the lane base, `HEAD` as ours and the lane head as theirs), `onto_commit_oid` (the `HEAD` the lane was applied onto) the conflicted `paths` with their kind (`content`, `modify/delete`, ...), and `pending_tree_oid`, the lane's unapplied snapshot before the apply when it had one. Absent means no conflict.
2. **Index.** While the record exists, the index holds each recorded path as unmerged entries, as `git merge` leaves a conflicted path: stage 1 for the lane base, stage 2 for `HEAD`, stage 3 for the lane head, each stage left out when that side has no file. `git status` shows them as unmerged (`UU`, `UD`, `DU`), `git commit` / `arks commit` without `-a` refuses ("Committing is not possible because you have unmerged files"), and `commit -a` stages the files as they are, as it does after a conflicted `git merge` (Git 2.55 behaviour, measured). Other Kinetic commands do not count these paths as classic unmerged paths. Sources: git-merge(1) "How conflicts are presented" (https://git-scm.com/docs/git-merge#_how_conflicts_are_presented), gitformat-index(5) stage bits (https://git-scm.com/docs/gitformat-index), git-status(1) short format `XY` (https://git-scm.com/docs/git-status#_short_format).
3. **Visibility.** `arks lane status` lists each recorded path as a conflict of the lane; `arks conflict list` (text and `--json` `lane_conflicts`) lists the lane with its paths; `arks lane apply` names the paths and the commands that finish or abort.
4. **Finish.** With the markers removed from every recorded path, `arks lane commit <lane> -m <msg>` records the resolution as a merge commit with parents `[onto_commit_oid, previous lane head]` (first parent `HEAD`, as `git merge` on the checked-out branch), whose tree is the lane's committed changes merged onto `HEAD` with the recorded paths taken from the work tree. The lane head moves to it, `base_commit_oid` becomes `onto_commit_oid`, the record is dropped, and ownership of the recorded paths is released. Other uncommitted changes the lane owns stay pending for a later `lane commit`. The commit hooks run as for any `lane commit` (`pre-commit`, `prepare-commit-msg` with source `merge`, `commit-msg`, `post-commit`; the index they see holds the merge tree) and a failing hook refuses the finish; `--no-verify` skips them. `arks conflict resolve --lane <lane> --ours|--theirs` writes the chosen side of every recorded path into the work tree and finishes the same way (default message `Merge lane '<lane>' into <branch>`).
5. **Refusals.** While markers remain in a recorded path, `lane commit` refuses and names the path. When `HEAD` is no longer `onto_commit_oid`, finishing refuses; `lane unapply` then `lane apply` records the conflict again on the new `HEAD`. `lane commit --amend` refuses on a lane with a record. `lane apply` of another lane, `swarm integrate` in the same worktree and `lane delete` of the lane refuse while a record exists there, as Git refuses to merge with unmerged files. Other applied lanes still commit and unapply; the recorded paths do not count as a conflict between lanes. When a conflicted path is also changed by the commits of another applied lane, `lane apply` refuses before it changes anything (`lane conflict: committed changes of lane <lane> overlap another applied lane on <path>`).
6. **Abort.** `arks lane unapply <lane>` on a lane with a record drops the recorded paths' work-tree edits made since the apply (as `git merge --abort`), unapplies the lane and clears the record and its index stages. The lane's unapplied snapshot takes back, for the recorded paths, what `pending_tree_oid` held, so its own earlier uncommitted edits survive; its other owned edits are kept as before. `--ours` / `--theirs` of item 4 take the whole file of the chosen side.
7. **Undo.** The record is part of the lane manifest, so `arks undo` of an apply or of a finishing commit restores the record and the index stages with it.
8. **Stopped integration.** When `arks swarm integrate` stops on a conflict, its output names `arks conflict resolve <commit> --ours|--theirs` and the `swarm integrate` of the resolved commit; `arks conflict resolve` names a resolved commit that is on no branch and the command that lands it.

## 3. Layer 2 (P1) — First-Class `arks bookmark` & `worktree` / `ws` Unification

### 3.1 `arks bookmark` CLI & `ChangeUid` Tracking

| Command | Contract |
|---|---|
| `arks bookmark create <name> [-r <rev>] [--json]` | Create a named bookmark at `<rev>` (default working copy / `HEAD`), recording `RefState::Resolved(oid)` in `K-Journal` `RepoView.refs` and syncing `refs/heads/<name>`. |
| `arks bookmark move <name> [--to <rev>] [--allow-backwards] [--json]` | Move `<name>` to `<rev>` (default `@` / current working copy). Refuses non-fast-forward / divergent moves unless `--allow-backwards` (or conflict resolution) is explicitly requested; resolves `RefState::Conflicted` targets. Refuses to move a bookmark that is checked out, in another worktree or in the current one, to a different commit: the checkout's index and files would be left behind the ref (#996; stock `git branch -f` refuses the same, <https://git-scm.com/docs/git-branch>). The refusal names `arks reset` as the way to move the checked-out branch. |
| `arks bookmark rename <old> <new> [--json]` | Rename bookmark `<old>` to `<new>` atomically in `RepoView.refs` and `refs/heads/*` (updating lane `bookmark` back-references if any). |
| `arks bookmark delete <name> [--json]` | Delete bookmark `<name>` from `RepoView.refs` and `refs/heads/<name>` without deleting underlying commits or `K-Journal` history. |
| `arks bookmark track <name>@<remote> [--json]` / `untrack` | Bind/unbind remote tracking configuration (`branch.<name>.remote` / `branch.<name>.merge`) in repo config and `RepoView`. |
| `arks bookmark list [--all] [--conflicted] [--json]` | List bookmarks with resolved or conflicted target OID(s), bound `ChangeUid`, remote tracking state, and divergence indicators. |

All subcommands MUST also be reachable via `arks kinetic bookmark <subcommand>`.

### 3.2 `ChangeUid` Evolution & Bidirectional `refs/heads/<name>` Sync

1. **Automatic rewrite tracking:** Across `arks amend`, `arks absorb`, `arks split`, `arks fold`, `arks lane commit --amend`, snapshot auto-restack, and `arks stack sync`, every bookmark whose target commit OID is rewritten MUST automatically advance inside the same single `K-Journal` operation (`apply_bookmarks_for_change_rewrite_in_view`) to the successor commit carrying the same `ChangeUid` (and mirror the updated OID to `refs/heads/<name>` via CAS in `arks-refs`) so `arks undo 1` atomically reverts both commit rewrite and bookmark advancement.
2. **Ambiguous split / external divergence:** If a single commit rewrite produces multiple divergent active commits for the same `ChangeUid`, or if external stock `git` advances `refs/heads/<name>` concurrently with a Kinetic rewrite, reconciliation MUST transition the bookmark to `RefState::Conflicted(Vec<String>)` preserving all candidate target OIDs deterministically rather than silently dropping commits. `arks bookmark move <name> --to <rev>` resolves the conflict back to `RefState::Resolved(oid)`.
3. **Standard Git interchange:** Every `RefState::Resolved(oid)` bookmark MUST stay bidirectionally synchronized with standard `refs/heads/<name>` so `git`, `gh`, `arks hub`, and CI workflows observe ordinary branches.

### 3.3 Unified `worktree` / `ws` Registration

1. **When Kinetic mode is enabled (`is_kinetic_enabled(common_dir) == true`):**
   - `arks worktree add <path> [<commit-ish>]` MUST register both the standard `.git/worktrees/<id>` metadata AND a corresponding `WorkspaceRecord` (`.git/arks/kinetic/workspaces/<id>.json`, `WorkspaceTier::Physical`) + `K-Journal` `RepoView.workspaces` `WorkspaceView` entry matching `arks ws spawn --colocate`.
   - `arks worktree remove <worktree>` and `arks worktree prune` MUST unregister the matching `WorkspaceRecord` and `WorkspaceView` entries atomically alongside `.git/worktrees/<id>` cleanup inside a `K-Journal` operation.
2. **When Kinetic mode is disabled (classic Git mode or `ARKS_PERSONALITY=git`):**
   - `arks worktree add|remove|prune` MUST remain a pure Git-compat **no-op** with respect to `.git/arks/kinetic/` (it MUST NOT create `.git/arks/kinetic/`, enable Kinetic mode, or write `WorkspaceRecord` files).
3. **Workspace placement, nested git-ignored `--dir`, and fail-closed `ws remove` (#773):**
   - `arks ws spawn --cow` and `arks ws spawn --physical` register standard Git linked worktrees (`colocated: true`, visible in `git worktree list`) alongside `--colocate` and MUST state this explicitly in CLI help.
   - When `--dir` is omitted, `arks ws spawn` resolves the target workspace parent from Git config (`workspace.root` / `arks.workspace.root`), then `.arks/policy.toml` `[workspace] root`, and finally sibling `<repo-parent>/.arks-workspaces/<repo-name>/wt-<id>`.
   - `arks ws spawn --dir <path>` MUST allow directories inside the main worktree ONLY when the target path is git-ignored (`gitignore(5)` rules) AND contains no tracked files in `HEAD` or the index; parent `snapshot_working_copy` and `dirstate_v2` MUST skip registered workspace directories and linked `.git` boundaries.
   - **Non-empty target (#984).** `arks ws spawn --cow|--physical` MUST refuse when the resolved target directory (from `--dir` or the default placement) already exists and is not empty, as `git worktree add <path>` does (`fatal: '<path>' already exists`; <https://git-scm.com/docs/git-worktree>). The refusal MUST happen before any file is written: files in the target stay as they were, and no workspace record, linked worktree entry, or Kinetic state is created. A target that does not exist or is an empty directory is accepted.
   - `arks ws remove <id>` MUST fail closed with `not_found` (non-zero exit) when `<id>` has no registered workspace record, linked worktree admin entry, or `RepoView.workspaces` entry.
   - **Unsaved work (#2058).** Without `--force` or `--keep-files`, `arks ws remove <id>` MUST end with 1 and delete nothing when the workspace directory holds modified or untracked files, and also when that cannot be read: damaged index or `HEAD`, `.git` entry missing or of another repository. A directory that is gone or empty does not stop it. When `worktree move` took the directory elsewhere (#2060), this holds for the place in the record of the workspace and for the one below `.git/worktrees`. An edit that is only in the overlay of the workspace, as in every workspace in memory, stops it in the same way, also with `--keep-files`.
4. **Missing workspace worktree (#951).** A materialized workspace (`WorkspaceTier::Cow` / `WorkspaceTier::Physical`) whose linked worktree is no longer registered and whose recorded `root_path` no longer holds a `.git` entry (for example after stock `git worktree remove`) is stale. `arks ws list` MUST keep the entry and append a `[worktree missing]` field to its text line, and MUST add `"worktree_missing": true` to its `--json` object (the field is absent otherwise). `arks ws spawn <id>` for such an id MUST still refuse, and its message MUST say that the existing entry is stale and name `arks ws remove <id>` as the command that clears it. No command other than `arks ws remove` (or `arks worktree remove|prune`) deletes the registry entry.
5. **Workspace commit hooks and empty message (#989).** `arks ws exec <id> --commit` is an explicit commit boundary and MUST treat hooks and the message as `arks lane commit` does. Unless `--no-verify` (`-n`) is given or `arks.hooks` disables hooks, it MUST run `pre-commit`, `prepare-commit-msg` (source `message`) and `commit-msg` before it writes the commit, and `post-commit` best-effort after it (<https://git-scm.com/docs/githooks>). A non-zero exit from one of the first three MUST fail the command with a non-zero exit, write no commit, leave the workspace head where it was, and keep the pending workspace changes for a later commit. The hooks run in the workspace's linked worktree when it has one (otherwise in the worktree the command runs in), with `GIT_INDEX_FILE` naming a temporary index that holds the tree to be committed and `ARKS_WORKSPACE` naming the workspace; a message edited by `prepare-commit-msg` or `commit-msg` is the message committed. `[trunk] require_hooks = true` applies as it does to `arks lane commit`. A `-m` message that is empty after trimming whitespace MUST be refused with `Aborting commit due to empty commit message.` before anything is changed, unless `--allow-empty-message` is given, as `git commit` refuses it (<https://git-scm.com/docs/git-commit>).

### 3.4 Unified `arks sl` & `arks ui` Concurrency Surface

`arks sl [--json]` and `arks ui` (`/graph`, `/agents/topology`, `/stacks`, and `/api/v1/kinetic/*`) MUST surface a unified concurrency inventory spanning:

1. **Virtual Lanes:** lane name, `applied` state, `base_commit_oid`..`head_commit_oid`, `change_uid`, owned file/hunk counts, bound bookmark, and conflict status.
2. **Physical Linked Worktrees:** worktree ID, root filesystem path, `HEAD` OID/branch, and lock state.
3. **CoW / In-Memory Workspaces:** `WorkspaceRecord` tier (`in-memory`, `cow`, `physical`, `vfs`), profile name, shared-cache status, and `WorkspaceView.commit_oid`.

### 3.5 Swarm Fan-In Integration Modes & Trailer Compliance (`arks swarm integrate`, #771)

1. **Valid trailer formatting:** `upsert_change_id_trailer` MUST separate `Arks-Change-Id:` from non-trailer subjects/bodies by at least one blank line so `git interpret-trailers --parse` and `%(trailers)` always recognize it as a Git trailer.
2. **Integration modes & policy default:** `arks swarm integrate` supports `--squash` (default unless `.arks/policy.toml` sets `[trunk] integrate = "linear"`), `--linear` / `--preserve` (replaying each candidate's commits onto `--onto` in order via 3-way `K-Merge` preserving original subject, body, author, and `ChangeUid` inside one `K-Journal` op), `-m`/`--message <msg>`, and `--message-from <rev>` (for squash commits; default squash body lists integrated commit subjects). `--preserve` is a second spelling of `--linear` and selects the same mode (#985): the two flags MUST behave identically, and the mode is reported as `linear` (`"mode": "linear"` in `--json`, `(linear)` in the text summary) whichever spelling was used. What linear mode preserves is each commit's subject, body, author, and `ChangeUid`, one commit per source commit; it does not preserve object IDs or merge structure, because every source commit is re-created on a single-parent chain on top of `--onto`, so its object ID changes whenever its parent, committer, or tree does (`integrated_commits[].source_commit_oid` names the source it was replayed from). `arks swarm integrate --help` MUST state what `--squash`, `--linear`, and `--preserve` do.
3. **Skipped ancestors:** Candidate revisions already reachable from `--onto <target>` MUST be reported in `--json` output under `skipped` (`{ id, commit_oid, reason: "already-ancestor" }`). In `--linear` / `--preserve` mode, a candidate commit whose replay onto the current integration tip changes nothing (the target already holds the change, for example as a cherry-picked or rebased copy with a different object ID) MUST NOT produce a commit: it is skipped and reported under `skipped` with a reason naming the target, as `git rebase` drops already-applied patches. The decision is made on the replayed tree, not on the `Arks-Change-Id` trailer, so it holds when trailers are disabled. A source commit that was itself empty is still replayed. An applied lane whose head is such a skipped commit is re-pointed (§2.8 item 1) onto the integration tip it was replayed against, and `--delete-lane` treats it as landed (#905).
4. **Bookmark advancement & optional cleanup (`--delete-bookmarks`):** When `arks swarm integrate` succeeds cleanly (or with `--allow-conflicts`), any non-target local bookmark (`refs/heads/<name>`) pointing at an integrated source commit MUST be advanced onto the corresponding integration commit inside the same `K-Journal` operation by default (`updated_bookmarks` in `--json`), or deleted from Git `refs/heads/<name>` and `RepoView` when `--delete-bookmarks` is passed (`deleted_bookmarks` in `--json`).
5. **`HEAD` reattachment & draft cleanup (`#786`):**
   - `arks swarm integrate --onto <branch>` accepts `--attach-head` and `--no-attach-head` (or policy `[trunk] attach_head = true | false`). When `<branch>` advances cleanly (or with `--allow-conflicts`) and `HEAD` was detached, `HEAD` reattaches symbolically onto `<branch>` by default (emitting `"head_attached": "<branch>"` in `--json`) unless suppressed by `--no-attach-head` or `[trunk] attach_head = false`.
   - Passing `--abandon-drafts` removes integrated or empty anonymous draft revisions from `RepoView.visible_heads` and `RepoView.change_index` inside the same atomic `K-Journal` operation (`"abandoned_drafts"` in `--json`, reversible via `arks undo`).
   - While `HEAD` is detached at a `Visibility::Draft` commit, `arks sl` (`head_detached_by: "draft"`, `reattach_hint` in `--json` plus concise footer text) and long-format `arks status` (under `Personality::Arks` only; `--porcelain`, `--short`, and `ARKS_PERSONALITY=git` unchanged) MUST surface the draft-detached state and the branch reattach hint.
6. **Target checked out in another worktree (#979):** when `--onto <branch>` names a local branch that a different worktree (the primary checkout or a linked worktree) has checked out, `arks swarm integrate` MUST refuse before it changes anything and name that worktree's path. Integrate updates the index and files of the worktree it runs in only; moving the branch under another checkout would leave that checkout's index and files behind the ref, and its next commit would revert the integrated change. Stock Git refuses the same move (`git branch -f`, <https://git-scm.com/docs/git-branch>; shared-branch rule of <https://git-scm.com/docs/git-worktree>). Running the integrate from the worktree that holds the branch works as before.

---

## 4. Layer 3 (P2) — Opt-In CoW Shared Build Cache & ProjFS Boundary

### 4.1 `arks ws spawn --cow --profile <name> --share-cache`

1. **Opt-in only:** Build/package cache sharing is disabled by default so isolated CoW directories preserve full compiler/dependency isolation unless `--share-cache` is explicitly specified.
2. **Supported behavior:** Passing `--share-cache` (optionally with explicit `--share-cache=<relpath,...>` or defaulting to standard ecosystem build cache directories such as `target`, `.cargo`, or `node_modules` when absent from `--profile` conflicts) maps the designated cache directory in the spawned CoW workspace to a repository-scoped shared cache root under `$GIT_COMMON_DIR/arks/cache/<cache-key>/` (or sibling `.arks-workspaces/<repo>/.cache/<cache-key>/`) via OS-supported directory link/junction/reflink semantics.
3. **Strict containment & security invariants:**
   - Every cache relative path MUST reject `..`, root/drive prefixes, NUL bytes, and control characters.
   - Pre-linking and post-linking canonical path checks MUST verify that the workspace target resides strictly inside the spawned workspace root and the shared backing directory resides strictly inside the designated shared-cache root, failing closed on any pre-existing symlink escape or traversal attempt.
4. **Links inside a shared cache directory (#903):**
   - **Workspace-package links stay per workspace.** A symlink at `<cache-dir>/<pkg>` or `<cache-dir>/@<scope>/<pkg>` in the primary worktree that resolves to a directory inside that worktree but outside `<cache-dir>` (a package-manager workspace link such as `node_modules/@x/lib -> ../../packages/lib`) MUST NOT be stored in the shared cache. When at least one exists, the workspace's `<cache-dir>` is a real directory: each shared-cache entry is linked into it individually, and each workspace-package link is recreated to point at the same repo-relative path inside the spawned workspace, so the workspace loads its own checkout. A package absent from the workspace's checkout is left unlinked. Without such links, `<cache-dir>` remains one directory link into the shared cache.
   - **Links internal to the cache directory are preserved.** A relative symlink that resolves inside the seeded directory (for example a `.pnpm` store entry or a `.bin` shim) is recreated verbatim in the shared cache on first seed. Absolute links and links resolving outside the directory are not copied.
   - **Containment.** Every link created under these rules passes the same post-link canonical containment check: cache links resolve strictly inside the shared-cache root, workspace-package links strictly inside the spawned workspace root.
   - **Scope of the per-entry layout.** Entries are enumerated when the workspace is bound; a package installed into the shared cache afterwards is visible to workspaces bound later, not to an already bound per-entry directory.

### 4.2 Explicit Deferral: Windows ProjFS VFS Backend

A native Windows Projected File System (`ProjFS`) provider in `crates/arks-vfs` is **explicitly deferred to a follow-up R&D track** and is out of scope for this SoT and [[plan:root/20261208090500]]. Existing `crates/arks-vfs` Linux `/dev/fuse` and loopback NFSv3 codecs (`--features vfs`) remain unchanged and host-gated (`dev_fuse_kernel_mount_available: false` in container runners).

---

## 5. Mandatory Co-Evolution & Clean-Room Verification Gates

1. **Mandatory 2.2.0 Skills & Plugin Co-Evolution:** Shipping Layer 1 and Layer 2 is incomplete without synchronous updates to the single-source plugin surface governed by [[sot:root/arks-built-in-agentic-skills]] (skills `parallel-lane`, `stacked-pr`, `kinetic-flow`, `kinetic-workspaces`; `rules/AGENTS.md`; `agents/arks-kinetic-operator.md`; all 7 JSON plugin manifests bumped to `2.2.0`; `crates/arks-agent/src/skills.rs`; and user-facing `docs/`).
2. **Required Clean-Room Acceptance Gates (before any Claimed/Verified status):**
   - `git fsck --full --strict` clean after `arks lane` create/apply/unapply/assign/commit/absorb/push and `arks bookmark` lifecycles.
   - Concurrent multi-lane single-directory integration test: two applied lanes (`lane-a`, `lane-b`) editing disjoint hunks (including same file, disjoint lines) where `arks lane commit lane-a` preserves `lane-b`'s uncommitted edits intact.
   - Same-hunk overlap fail-closed check + `arks conflict` manifest + `arks undo --preview` / `arks undo` 100% rollback verification.
   - `ARKS_LANE=<name>` and `arks lease acquire --lane <name>` automatic attribution tests.
   - `ChangeUid` bookmark survival across `amend`, `absorb`, `split`, `fold`, and `stack sync`, plus `RefState::Conflicted` external Git divergence recovery.
   - `arks worktree add|remove|prune` parity with `arks ws spawn --colocate` when Kinetic is enabled, and strict zero-sidecar no-op when Kinetic is disabled.
   - `--share-cache` path-traversal and symlink-escape rejection tests.
   - Zero `v1.x` regressions (`ARKS_PERSONALITY=git` and `ARKS_PERSONALITY=gh`) and `arks agent skills` 7-manifest `2.2.0` validation passing.
