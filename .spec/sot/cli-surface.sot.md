---
id: sot:root/cli-surface
title: CLI surface
status: active
created: 2026-11-08T08:21:48Z
updated: 2026-12-29T00:00:00Z
tags: [cli, porcelain, ux, arks, parity, git-cli, alias, drop-in, server, worktree, submodule, m15, m16, full-symmetric, complete-symmetry, credential, personality]
verify: manual
rel:
  depends_on:
    - sot:root/product-naming
    - sot:root/git-compat-surface
    - sot:root/product-intent
    - sot:root/crate-architecture
    - sot:root/core-object-model
    - sot:root/product-verification-clean-room
    - sot:root/remote-host-compatibility-surface
    - sot:root/interop-test-matrix
    - sot:root/program-roadmap
    - sot:root/cli-flag-parity-m9
    - sot:root/cli-flag-parity-full
    - sot:root/cli-flag-parity-complete
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-cli-output-exit-contract
    - plan:root/20261109035335
    - plan:root/20261109043910
    - plan:root/20261109043916
    - sot:root/clean-room-git-pin-advance
    - sot:root/production-residual-register
    - plan:root/20261108082148
    - plan:root/20261108082110
    - plan:root/20261108183812
    - plan:root/20261109022956
    - research:root/20261108183800
  evidence:
    - research:root/20261108071859
---

# CLI surface

Version **0.5.1**. Normative **porcelain / plumbing CLI intent** for the `arks` binary ([[sot:root/product-naming]]). On-disk and wire semantics remain owned by [[sot:root/git-compat-surface]] and domain research — this SoT defines **Git CLI symmetric compatibility**, **`git`→`arks` alias drop-in**, how command/flag parity is judged, refuse-vs-implement rules, version pinning, phased delivery waves (including **Wave Sv** server plumbing, **Wave Fs** M15 inventory residual, and **Wave Sy** M16 complete flag symmetry), and honesty constraints.

**End-state (normative):** `arks` is a **symmetric replacement** for the stock `git` CLI for the **full** git(1) inventory minus explicit **N/A exclusions** — same subcommand names, documented options/flags for the **clean-room-pinned Git version**, interchangeable repository/worktree results on the **same `.git` layout**, and **argv suitability for shell alias substitution** (e.g. `alias git=arks`) — implemented **in-engine** (**never** spawn `git` or `gh`). **M9** closed an implement/refuse ledger (historical). **M15** closed inventory-level full symmetric residual (historical; still allowed per-flag refuse). **Active alias honesty** is **M16 / Wave Sy** — every pin command/flag is **implement** or **N/A exclusion**; **no production partial/refuse leftovers** ([[sot:root/program-roadmap]], [[plan:root/20261109043910]], [[sot:root/cli-flag-parity-complete]]). Everyday/partial/refuse subset MUST NOT be treated as the lasting production bar.

## Rule

### Identity and invocation

1. **Binary name is `arks`.** Do not ship a bin whose name contains the substring `git` ([[sot:root/product-naming]]).
2. **Porcelain composes plumbing.** CLI commands MUST wrap library crates from [[sot:root/crate-architecture]]; they MUST NOT invent on-disk or wire semantics. Format/protocol fidelity is owned by [[sot:root/git-compat-surface]].
3. **Claims must be explicit.** Docs, `--help`, public narrative, and tests MUST name the **currently claimed** command/flag subset. Advertising a Git-compatible command implies the corresponding git-compat rows **and** the man-page option contract for the pin (below).
4. **Exit and messaging.** Non-zero exit on failure. Prefer clear refuse messages for unimplemented surface. Exact stderr string identity with stock Git is **not** required unless a clean-room gate explicitly asserts it; on-disk / exit-code / documented behavioral outcomes **are** required for claimed parity.
5. **Forge UX is not part of git alias DoD.** GitHub PR/Checks/Apps UX is remote-host scope (B), exposed as **flat forge leaves** (and transitional **`arks hub …`**) on the **same** published binary ([[sot:root/arks-hub-product-intent]] / [[sot:root/arks-hub-cli-surface]] / [[sot:root/arks-hub-gh-command-matrix]] — internal `arks-hub` lib; native API; never `gh`/`git` subprocess; **no** separate hub release). **LLM review / CEV bots** are likewise **not** part of git alias DoD — exposed as **`arks agent …`** ([[sot:root/arks-agent-product-intent]] / [[sot:root/arks-agent-cli-surface]]; internal `arks-agent`; never `gh`/`git` subprocess; **no** separate agent release). **Personality dispatch**, overlap unified I/O/exit, and CommandLayer factory: [[sot:root/arks-cli-personality-factory]] (**design / Partial** — not Claimed). Normative stdout/stderr/exit **classes**: [[sot:root/arks-cli-output-exit-contract]]. CI drop-in SHOULD use personality `git` / `gh`; bare `arks` unified overlap is not the CI drop-in path unless single-peer flags are set.

### Git CLI symmetric compatibility (definition)

Primary command taxonomy: [git(1)](https://git-scm.com/docs/git) — porcelain vs plumbing; command-line conventions: [gitcli(7)](https://git-scm.com/docs/gitcli); glossary: [gitglossary(7)](https://git-scm.com/docs/gitglossary) (*plumbing* / *porcelain*). Per-command option contracts: the matching `git-<cmd>(1)` page for the **pinned** Git version in the clean-room image ([[sot:root/product-verification-clean-room]]). Catalog entry points: [[research:root/20261108071859]]; CLI-parity research note: [[research:root/20261108183800]].

| Term | Normative meaning |
|------|-------------------|
| **Symmetric CLI** | For every command in the **parity inventory** (below), `arks <cmd>` exists; documented options for the pin are either **implemented with Git semantics** or **N/A exclusion** (active M16 bar) — historical M9/M15 may still document refuse rows as history; repository/worktree/ref/index/object outcomes match stock Git for the same inputs on the claimed surface |
| **Alias drop-in** | A user who previously invoked stock `git` can configure a shell (or equivalent) alias such as `alias git=arks` / `alias git=arks.exe` (or a documented PATH wrapper with the same argv contract) and continue muscle-memory workflows: same subcommand names, comparable exit codes for success/failure classes, and on-disk results on the same `.git` layout. Alias drop-in is a **first-class product requirement**, not a docs afterthought |
| **Parity inventory** | The clean-room-pinned Git’s **main porcelain** list from git(1), plus **ancillary** and **plumbing** commands required by the inventory tables in this SoT (and amendments), minus **explicit exclusions** |
| **Flag / option parity** | For each claimed command, every option documented on that command’s man page for the pin is classified: **implement** or **N/A exclusion** (active M16). Historical M9/M15 **refuse** rows are frozen history only. Silent ignore of a documented option is forbidden |
| **Version pin** | Parity is judged against the **in-image stock Git version** locked with the clean-room — not against the developer host’s `git`, and not against an unpinned “latest Git on the internet.” When the pin advances, a gap audit + plan amendment is required before claiming production still holds |
| **Peer oracle** | Stock `git` in clean-room is the behavioral/on-disk oracle; arks remains the system under test ([[adr:root/20261108083507]]) |

### Revision spellings (gitrevisions)

Primary: [gitrevisions(7)](https://git-scm.com/docs/gitrevisions) §Specifying revisions. Every verb that takes a revision resolves it through one shared resolver, so the spellings below mean the same object in `rev-parse`, `show`, `log`, and `diff` as in stock Git (#973):

| Spelling | Normative meaning |
|----------|-------------------|
| `<refname>` | First match of `$GIT_DIR/<refname>`, `refs/<refname>`, `refs/tags/<refname>`, `refs/heads/<refname>`, `refs/remotes/<refname>`, `refs/remotes/<refname>/HEAD`; so `heads/side` names `refs/heads/side` and `origin` names `refs/remotes/origin/HEAD`. The `warning: refname '<name>' is ambiguous.` diagnostic is not yet emitted. |
| `:/<text>` | Youngest commit (by committer date) reachable from any ref, including `HEAD`, whose message matches the regular expression `<text>`. `:/!-<text>` selects a commit that does not match; `:/!!<text>` matches a literal leading `!`; any other `:/!<char>` is reserved and resolves to nothing. The text runs to the end of the argument. |
| `<rev>^{/<text>}` | The same search restricted to commits reachable from `<rev>`. `<rev>^{/}` (empty text) matches `<rev>` itself as a commit, as the peer oracle does. |
| `<refname>@{<date>}`, `@{<date>}` | Value recorded in the reflog of `<refname>` (current branch when omitted) at that time: the newest entry not later than `<date>`. When the reflog starts later, resolve to the oldest recorded value, print `warning: log for '<refname>' only goes back to <RFC 2822 date>` on stderr and exit 0. A selector of at least 100000000 is a Unix timestamp, not an entry index. |

Dialect and date limits (do not claim beyond them): the `<text>` pattern is matched by the in-engine POSIX extended matcher against the whole message, where `.` matches a newline and `^` / `$` anchor only the start and end of the message — the behaviour observed from the pinned-Git oracle, which is authoritative where the manual page is silent; commit `encoding` headers are not re-coded before matching, and an unparsable pattern is not diagnosed. `<date>` accepts the same date forms as `--since` (`now`, `yesterday`, `<n> <unit> ago` and dotted forms, ISO 8601 date or date-time with optional zone, Unix timestamp); a date without a zone is read as UTC, where stock Git uses the local zone.

### Alias drop-in (`git` → `arks`) — normative

11. **Binary remains `arks`.** Product naming forbids shipping a bin whose name contains `git` ([[sot:root/product-naming]]). Drop-in is achieved by **user alias / PATH shim**, not by renaming the crate/bin to `git`.
12. **Argv contract under alias.** After `alias git=arks`, invocations of the form `git <subcommand> [args…]` MUST be equivalent to `arks <subcommand> [args…]` for the claimed inventory (global options that git(1) documents before the subcommand MUST be accepted or refused per the pin — not silently dropped).
13. **Muscle-memory workflows.** Subcommand names match Git’s porcelain/plumbing inventory names. Users MUST NOT need to learn an arks-specific command vocabulary for claimed inventory rows.
14. **Exit codes.** Success = 0; failure classes that scripts rely on MUST be non-zero. Where git(1) / command man pages document distinct exit codes for a claimed command, arks SHOULD match those classes for implemented behavior; where undocumented, prefer non-zero on any failure and never exit 0 after a refused/unimplemented option.
15. **Refuse under alias.** Unimplemented commands/options still refuse (non-zero, no repo mutation). Prefer messages that remain honest under alias (e.g. state not implemented) — do not pretend success. Exact stderr byte identity with stock Git remains **not** required unless a clean-room gate asserts it; **behavioral** suitability for alias substitution **is** required for production.
16. **Discovery under alias.** `git --help` / `git <cmd> --help` (via alias) MUST list only implemented surface for the claim tier — same honesty rules as `arks --help`.
17. **Documented limits.** README/`docs` MUST document how to set the alias **and** that alias drop-in is **intent until M9**, and must list exclusions (GUI, LFS, …) so users do not assume `gitk`/`git-lfs` appear via alias.
18. **Not a wrapper.** Alias drop-in MUST NOT be implemented by shelling out to stock `git` for product paths ([[adr:root/20261108083507]]).

### Refuse-vs-implement (historical delivery) → implement-or-N/A (active M16)

6. **During delivery waves:** Unimplemented-but-scheduled command/option MUST exit non-zero and MUST NOT mutate the repository (honest incomplete). Message SHOULD state not yet claimed for the active wave.
7. **At M16 exit:** No scheduled inventoriable command/option may remain in production refuse/partial state — each is **implement** or **N/A exclusion** ([[sot:root/cli-flag-parity-complete]]).
8. **Unknown option** (not on the pin’s man page): exit non-zero; do not invent option aliases that imply unsupported Git behavior.
9. **Prefer fail-closed over incompatible success.** Divergent on-disk results that stock Git would not produce for the same claimed invocation are defects, not “subset UX.”
10. **Help honesty:** `arks --help` / `arks <cmd> --help` list implemented commands/options for the current claim tier. Active production help lists the full parity inventory (minus N/A exclusions).

### Explicit exclusions (not required for CLI-parity production)

These remain **out of the default parity inventory** unless a future SoT amendment explicitly claims them:

| Exclusion | Rationale | Cite / owner |
|-----------|-----------|--------------|
| GUI / browser tools (`gitk`, `git-gui`, `git-citool`, and similar) | Not CLI replacement surface | git(1) porcelain list; product non-goal |
| `scalar` | Separate suite / managing large repos; not required for CLI symmetry bar | git(1) |
| **Git LFS** (`git-lfs` and LFS-aware porcelain) | Separate project; not core Git builtins | defer; claim only with dedicated SoT |
| Host product APIs (PRs/Checks/Apps) | Remote-host scope (B); `arks hub …` (same binary) | [[sot:root/remote-host-compatibility-surface]], [[sot:root/arks-hub-product-intent]] |
| LLM review / CEV bots | Explicit extension; `arks agent …` (same binary); not Git man-page inventory | [[sot:root/arks-agent-product-intent]], [[sot:root/arks-agent-cli-surface]] |
| Forge / GitHub App **as** arks server UX | Not CLI-parity; not production-server | [[sot:root/remote-host-compatibility-surface]] |
| Lease admin UX / high-concurrency product valves | **Not** Git man-page inventory. Leases = **default product capability** (ships M10); high-concurrency = **opt-in selectable** product mode — exact CLI/config flags owned by [[sot:root/lease-concurrency-intent]], not this parity inventory | [[sot:root/lease-concurrency-intent]], [[sot:root/program-roadmap]] |
| CELIR admin UX | **Cancelled / non-product** | [[sot:root/storage-celir-boundary]] |
| Exact pager / editor / mergetool **GUI** identity | May use documented helper protocols; pixel/TUI clone not required | gitcli / mergetool docs via research |
| Byte-identical stderr / advice text | Unless a gate asserts it | this SoT §Identity |

**Hooks:** When a claimed porcelain command would run hooks under stock Git, arks MUST honor the documented hook points for that command by running **sync** hook scripts from `$GIT_DIR/hooks` (hook *scripts* are user content). Inventing a parallel hook API or async/out-of-band hook scheduler is forbidden (no L3). Skipping hooks by default on claimed commands is forbidden unless the pin’s option (e.g. documented `--no-verify`) is used. “Refuse whenever any hook file exists” is **not** hook honor.

### What a hook finds in its environment

Primary: [githooks(5)](https://git-scm.com/docs/githooks) and [git(1)](https://git-scm.com/docs/git). The first page says where a hook starts and that `GIT_DIR`, `GIT_WORK_TREE` "etc." are exported, but not when. Where the pages are silent, the rule is what Git 2.43.0 and 2.56.1 do, which agree in all of them (#1166, #1187, #1188):

| Variable | Normative meaning |
|----------|-------------------|
| `GIT_DIR` | Set when the repository does not follow from the directory of the hook: it was named (`--git-dir`, `GIT_DIR`), `.git` is a file (a linked work tree, a submodule), the work tree was named or configured, or there is none. Otherwise it is not set, so that a hook can go into another repository and work there. A name given at the top of the work tree is handed on as it was given; below the top it becomes the whole path. When the caller is outside of the work tree, an absolute name is handed on as it was given, and another one with the directory of the caller before it (`/c/../r/.git`); only when that path as written leads straight into the work tree, the hook gets what follows the top (`.git`). |
| `GIT_WORK_TREE` | `.` when `--work-tree` or `GIT_WORK_TREE` names one, else not set. |
| `GIT_PREFIX` | From the top of the work tree to the directory of the caller, with `/` at the end; empty at the top. |
| `GIT_INDEX_FILE` | For `pre-commit`, `pre-merge-commit`, `prepare-commit-msg`, `commit-msg` and `post-commit`: the index of the commit. With `-a` or paths it is a whole path until the commit is made; with paths alone it is an index of its own that goes away afterwards. |
| `rev-parse --local-env-vars` | Lists the variables that a hook unsets before it works in another repository; needs no repository itself ([git-rev-parse(1)](https://git-scm.com/docs/git-rev-parse)). |
| `rev-parse --show-object-format[=(storage\|input\|output\|compat)]` | Prints `sha1` or `sha256` for the storage of the repository, for its input and for its output; for `compat` that of `extensions.compatObjectFormat`, or an empty line without it. Any other value is refused with 128 ([git-rev-parse(1)](https://git-scm.com/docs/git-rev-parse)) |
| Refusal of a hook | The command adds no message: the hook has said why. A signal is reported, and a hook that cannot be started. |
| `GIT_DIR` or `GIT_WORK_TREE` is empty for the command itself | An empty name is no repository, and no path of a work tree: 128. |

`post-merge` runs after every `merge` and `pull` that brings something in, a fast-forward and `--squash` (argument `1`, also when it stops at a conflict) included; its exit status changes nothing. `post-checkout` runs after `checkout`, `switch`, `restore` (argument `0`) and `worktree add` unless `--no-checkout`; after `restore`, `worktree add` and a `checkout` of files its exit status is that of the command. In `worktree add` it starts in the new work tree, without `GIT_DIR`, and the old commit is all zeros. `pull --no-verify` leaves out `pre-merge-commit` and `commit-msg`, as `merge --no-verify` does. The pages do not name the hook after `restore`; the rule is what Git 2.43.0 and 2.56.1 do (#1940).

The hooks that lanes run have an environment of their own and are not part of this table.

### Layers (CLI vs format)

| Layer | Owner | Role |
|-------|-------|------|
| Bytes / wire / **same `.git` layout** | [[sot:root/git-compat-surface]] | What repositories and sessions mean on disk |
| Command/flag UX + parity inventory + **alias drop-in** | **This SoT** | How humans/agents invoke that fidelity (including `alias git=arks`) |
| Production exit | [[sot:root/program-roadmap]] | When parity + alias-ready + remotes + clean-room close |

Implementing a CLI command does **not** authorize inventing formats; claiming a format does **not** by itself ship CLI parity.

### Delivery waves (phased; end-state is full inventory)

Delivery phases below are **program waves**, not a lowered end-state. Old “MVP subset = enough for production” is **revoked**. Mapping to milestones: [[sot:root/program-roadmap]].

#### Wave L — Local foundation (post-engine; milestone M5)

Minimum local daily-driver surface (still a **subset claim** until later waves close):

| Command | Intent | Compat note |
|---------|--------|-------------|
| `arks init` | Create repository layout stock Git can open | gitrepository-layout; `init`, `clone` and `submodule add` try the disk and write `core.filemode` always, `core.symlinks=false`, `core.ignorecase=true` and (macOS) `core.precomposeunicode=true` only where the disk needs them (git-config `core.fileMode`, `core.ignoreCase`, `core.symlinks`) |
| `arks hash-object` | Write/read blob OID from content | Loose object format |
| `arks cat-file` | Type/size/content by OID | Object header + inflate |
| `arks update-ref` | Create/update/delete a ref | Refs + locking as documented |
| `arks rev-parse` | Resolve revisions / symbolic names (expand toward pin); **`--abbrev-ref`** short branch/tag name | Ref + object lookup; [[sot:root/cli-flag-parity-complete]] |
| `arks add` | Stage paths into the index | Index as claimed |
| `arks status` | Worktree vs index vs HEAD | Index + refs |
| `arks commit` | Write tree + commit; advance branch; optional `-S` SSH sign | Objects + refs + index; FW-GPGSIG SSH ([[sot:root/arks-object]]) |
| `arks log` | Commit history from HEAD | Commit objects |
| `arks show` | Show object / commit summary | Object read |

#### Wave H — Remote client (milestone M6)

Generic Git remote **client** for claimed protocols; GitHub-class hosts are the **representative verify peer** ([[sot:root/remote-host-compatibility-surface]]) — not GitHub-exclusive product scope.

| Command | Intent | Compat note |
|---------|--------|-------------|
| `arks remote` | Add/list/remove remotes | Config as Git documents |
| `arks fetch` | Download objects/refs | Pack protocol / HTTP smart / v2 as negotiated |
| `arks push` | Upload refs/objects; **`-u`/`--set-upstream`**; short tag name DWIM | receive-pack / dumb WebDAV path; `:<ref>` delete claimed (S3); branch upstream config; heads-then-tags DWIM; refuse other `src:dst` refspecs / unimplemented caps |
| `arks clone` | Init + fetch/copy + checkout baseline | HTTP smart + local path / same-host `file://` hardlink-or-copy ([[sot:root/arks-remote]]); not `--shared` |
| `arks pull` | Fetch + integrate (may land with Wave Pa/Pb if merge/rebase not yet claimed — if so, refuse incomplete pull forms) | Must not imply unimplemented merge/rebase |

#### Wave Pa — Porcelain parity A (milestone M7)

Main local branching / worktree / diff / integrate foundations from git(1) main porcelain, including at least: `branch`, `checkout`, `switch`, `restore`, `reset`, `diff`, `merge`, `rm`, `mv`, `tag`, `clean`, `config` (claimed subset→parity), `describe`, `shortlog`, `grep`, `stash` (minimal→full per plan), `worktree` (as claimed in plan), plus ancillary needed for those flows (`reflog`, `repack` / pack helpers as required). **Frozen** implement/refuse/exclude checklist: [[plan:root/20261108183810]] (M7); matrix `verify/matrices/matrix-m007-clean-room-porcelain-pa.md`. M7 defers `worktree` / `reflog` / `repack` with refuse; `merge` is FF/`--ff-only` only; annotated tags refuse to Pb/Pc.

#### Wave Pb — Porcelain parity B (milestone M8)

History-editing and patch workflows from git(1). **Frozen** implement/refuse/exclude checklist: [[plan:root/20261108183811]] (M8); matrix `verify/matrices/matrix-m008-clean-room-porcelain-pb.md`. Implement (claimed subset): `rebase` (non-interactive), `cherry-pick`, `revert`, `bisect` (start/bad/good/reset), `am`, `format-patch`, `bundle`, `pull --rebase`. **Refuse** to Pc (omit from help): `range-diff`, `notes`, `filter-branch`, interactive rebase. Conflicted applies refuse non-zero (no 3-way merge engine in M8).

**`format-patch` binary files.** The patch `format-patch` writes for a binary file carries the full (unabbreviated) blob ids on its `index` line and a `GIT binary patch` section, as `diff --binary` does, so that the patch applies with `git am` / `git apply`; `--no-binary` writes the `Binary files ... differ` line instead. Primary: <https://git-scm.com/docs/git-format-patch> (`--no-binary`, the option that turns the binary contents off), <https://git-scm.com/docs/git-diff> (`--binary`, `--full-index`). Partial: each side is written as a `literal`; stock Git may choose a smaller `delta` for a modified file (both forms apply).

#### Wave Pc — Porcelain parity C + inventory closure (milestone M9) — **production**

1. Close remaining main-porcelain and required ancillary/plumbing inventory rows against the pin (including sparse-checkout / maintenance / archive / backfill / etc. **unless** moved to exclusions by SoT amendment). **Post-M9 residual:** `worktree` + `submodule` claimed implement matrix in [[plan:root/20261109022956]] (does not reopen the M9 exit bar).
2. **Flag-parity audit** green in clean-room for every inventory command (implement or refuse classification recorded).
3. **Alias-ready audit** green: representative muscle-memory workflows succeed when the clean-room invokes the `arks` binary under a `git`→`arks` alias (or argv-equivalent shim); refuse paths remain non-zero under alias.
4. Satisfy [[sot:root/program-roadmap]] CLI-parity production checklist (same `.git` + remotes + engine + honesty + gates).

**Frozen** implement/refuse/exclude checklist: [[plan:root/20261108183812]] (M9); matrix `verify/matrices/matrix-m009-clean-room-cli-parity.md`; flag-parity ledger [[sot:root/cli-flag-parity-m9]]; alias how-to `docs/alias-git-arks.md`. Unit SoT: [[sot:root/arks]] Wave Pc.

#### Wave Fs — Full CLI symmetric residual (milestone M15) — **historical inventory close**

Post-M9 residual that raised claimed inventory from implement/**refuse** closure to **inventory-level** full symmetric replacement (− exclusions). Does **not** rewrite the M9 historical exit. Flag ledger (historical): [[sot:root/cli-flag-parity-full]]. Plan: [[plan:root/20261109035335]]. Gate: **G20**. Carrying: [[evidence:root/20261109203000]]. Per-flag refuse leftovers at M15 exit are **not** lasting production honesty — see Wave Sy.

#### Wave Sy — Complete CLI flag symmetry (milestone M16) — **active alias bar**

Raises active honesty from M15 inventory close to **complete flag/command symmetry**: every pin option is **implement** or **N/A exclusion**; **no production refuse/partial leftovers**. Ledger: [[sot:root/cli-flag-parity-complete]]. Plan: [[plan:root/20261109043910]]. Gate: **G21**. Functional Sy waves have priority over finishing M17/G19 expansion on those units.

| Wave | Focus |
|------|-------|
| Sy-1 | Everyday porcelain flags (`status -b`, `log --graph`, `branch -a/-r`, `add --chmod`, …) |
| Sy-2 | Worktree porcelain + submodule `--recursive`/`--remote` |
| Sy-3 | Plumbing breadth |
| Sy-4 | Client SSH transport (as claimed) |
| Sy-5 | Remaining depth (stash/sequencer/bisect/notes/blame/fsck/…) |

#### Wave Sv — Git server plumbing (milestone M11) — **production-server** (not M9)

Server plumbing is an **in-scope product goal** under [[sot:root/remote-host-compatibility-surface]] / [[sot:root/program-roadmap]] **M11**. It is **excluded from the M9 CLI-parity inventory closure** (users aliasing `git=arks` need client porcelain first; server binaries are invoked by transports / hooks / CGI). Primary man pages: [git-upload-pack](https://git-scm.com/docs/git-upload-pack), [git-receive-pack](https://git-scm.com/docs/git-receive-pack), [git-http-backend](https://git-scm.com/docs/git-http-backend), [git-daemon](https://git-scm.com/docs/git-daemon).

| Command | Intent | Compat note |
|---------|--------|-------------|
| `arks upload-pack` | Serve fetch/clone (upload-pack) | gitprotocol-pack duplex stdio (SSH command-mode / local); HTTP ads via serve-http; v2 when G31 Claimed |
| `arks receive-pack` | Serve push (receive-pack) | report-status (v1); githooks honor list `pre-receive` / `update` / `post-receive` — [[sot:root/arks-server]] |
| `arks http-backend` | Smart (+ dumb) HTTP CGI/service adapter | gitprotocol-http; git-http-backend |
| `arks serve` | Independent self-hosted forge umbrella (default HTTP+SSH+forge API) | Prefer `--no-http`/`--no-ssh`/`--no-forge` opt-outs; `serve config` nested; SSH + forge-in-serve Partial/fail-closed until Claimed ([[sot:root/arks-self-host-server]]); HTTP smart+dumb + Basic (G36) |
| `arks serve-http` | Transitional HTTP-git spelling | Prefer ≡ `arks serve --no-ssh --no-forge`; not a permanent MUST alias |
| `arks update-server-info` | Refresh dumb HTTP advertisements | [git-update-server-info](https://git-scm.com/docs/git-update-server-info); G29 |
| `arks daemon` | `git://` TCP daemon | [git-daemon](https://git-scm.com/docs/git-daemon); internal crate `arks-daemon` ([[sot:root/arks-daemon-product-intent]]); Claimed on G32; **not** a separate release bin |

Refuse unimplemented server transports/options; never advertise unimplemented capabilities on the wire.

### Names and refs of a `fast-import` stream (git-fast-import)

Primary: [git-fast-import(1)](https://git-scm.com/docs/git-fast-import). Where the page is silent, the rule is what Git 2.43.0 and 2.56.1 do, which agree in all of them but for capital letters in the messages (#1818); where a row differs from Git 2.43.0, it is what Git 2.56.1 does:

| Case | Normative meaning |
|------|-------------------|
| When refs are written | At `checkpoint` and at the end of the stream, all branches first and then the tags. The tags are written together: when one of them cannot be, because of its name or of a tag above or below it, none is. An error in the stream ends with 128 and writes no ref but those of an earlier `checkpoint`. With `--done` or `feature done`, a stream without `done` is such an error. |
| `commit HEAD`, `reset HEAD` | Written through `HEAD`: the branch it is on gets the commit, also when that branch does not exist yet, and `HEAD` stays on it. Only a detached `HEAD` is moved itself. |
| First `commit` for a name, without `from` | The commit has no ancestor, also when a ref of that name exists. `merge` gives it parents and no files. |
| `from`, `merge` and the `from` of a tag | A name that the stream has used stands for its commit in the stream. Everything else is a revision as in [gitrevisions(7)](https://git-scm.com/docs/gitrevisions), so `refs/heads/x^0` is the value of the ref. A branch that starts from itself, an unknown name and an object that is no commit are refused with 128. |
| New value does not contain the old one | The ref stays, a warning names it, the other refs are written, and the exit status is 1. `--force` and `feature force` write it. This holds for every ref that `commit` and `reset` name; a tag of the `tag` command replaces the one before. |
| Reflog | The message is `fast-import`. `core.logAllRefUpdates` says which refs are noted; unset, a bare repository notes none. Without a name or an address for the committer the entry has the ones of the account and the host, as with every command that writes a reflog and makes no commit or tag; `user.useConfigOnly` does not count there. An invalid `GIT_COMMITTER_DATE` ends with 128 before a ref that would be noted is written. When only `HEAD` would be noted, because it is on the branch, every branch is written and no tag. |
| `feature` | Known are `done`, `force`, `date-format=<format>`, `relative-marks`, `no-relative-marks`, `get-mark`, `cat-blob`, `ls` and `notes`. `export-marks=`, `import-marks=`, `import-marks-if-exists=`, `rewrite-submodules-from=` and `rewrite-submodules-to=` are refused in a stream, because they name files. Every other name, and a known one with a value too many or too few, ends with 128. `--date-format` on the command line counts more than the feature. |
| `option git` | Known are `quiet`, `stats`, `allow-unsafe-features`, `depth=`, `active-branches=`, `max-pack-size=`, `big-file-threshold=`, `signed-commits=` and `signed-tags=`; every other one and a value that is no number end with 128. A line `option` for another program is skipped. |
| Signatures | `gpgsig <sha1 or sha256> <openpgp, x509, ssh or unknown>` with its `data` stands after `committer`; the commit gets one signature for each object format, and a second one is left out with a warning. The signature of a tag begins at the last line that opens one. `--signed-commits` and `--signed-tags` take `verbatim`, also when they are not given, `warn-verbatim`, `strip`, `warn-strip` and `abort`, which ends with 128 at the first signature; another value ends with 129. The command line counts more than `option git`. Git 2.43.0 does not know them. The modes that check a signature (`strip-if-invalid`, `sign-if-invalid`, `abort-if-invalid`) are not there yet and end with 128 before anything is imported. |
| Marks | Numbers of 64 bits; a larger one counts as the largest. Nothing is kept under the mark 0, so that `:0` is never declared. |
| Place of `feature` and `option git` | Before everything else, comments too. After it they end with 128, also when they are known. |
| Dates | `raw`: seconds, one space and an offset of at most 1400 in either direction. `raw-permissive`: any offset. `rfc2822`: what `GIT_COMMITTER_DATE` takes, so a date without an offset is in the zone of the system. `now`: only the word `now`. Every other date ends with 128. |
| Empty lines | One line end after the contents of `data` belongs to `data`, and one empty line may follow `commit`, `reset`, `checkpoint` and `progress`. Every other empty line, and a line of blanks, is an unknown command. Comments may stand between all lines. A line ends with a line feed; a carriage return before it belongs to the line, also in contents that come as `data <<`. |
| Path in `M`, `D`, `R` and `C` | The path goes to the end of the line, with every space in it; only the source of `R` and `C` ends at a space. A path in quotes ends at the second quote, and nothing may follow it. Wrong quotes, an empty part (`a//b`) in a new path and a source that is not in the commit end with 128. The empty path is the whole tree. |
| Path that is in use | A new path takes the place of the file or directory of that name, and of a file that one of its directories is named after. |
| Object of `M` | A blob for a file or link, a tree for `040000`, a commit for `160000`. Another kind, and a blob or tree that is missing, end with 128. |

### Packs that `pack-redundant` names (git-pack-redundant)

Primary: [git-pack-redundant(1)](https://git-scm.com/docs/git-pack-redundant). Its output goes to `xargs rm`, so a wrong name loses objects. Where the page is silent, the rule is what Git 2.43.0 and 2.56.1 do (#1965):

| Case | Normative meaning |
|------|-------------------|
| Without `--i-still-use-this` | Refused with 128; nothing is named. |
| Which packs are named | A pack is named, with its `.idx` before it, only when each of its objects is in a pack that is not named. Loose objects do not count. `--alt-odb` lets the packs of alternates count; they are not named themselves. An object that standard input gives need not be in any pack. A `.keep`, a `.promisor` and a `multi-pack-index` change nothing. |
| Which packs stay | Each pack with an object that no other has, then the one with the most of what is still missing, until nothing is. Of several, the one with the most objects is taken, then the one that was ahead in the step before, then the newest by the second. In the same second it is the order of the directory, where the two versions of Git differ; the rule is that of 2.56.1. |
| Pack names as arguments | Any part of the path of a `.pack` with 40 characters or more. Only the packs that are given are looked at, and only they can stand in for each other; of equal ones the one that is given first is taken. This holds for packs of alternates too. |
| A `.pack` without `.idx`, or the reverse | It is not named, and its objects do not count. |
| `--verbose` | Statistics on standard error. With alternates it also changes the choice: when everything that is still missing is in their packs, no further pack stays, also without `--alt-odb`. |
| Damaged files | Only the `.idx` files are read, and only those of packs that are looked at. One with a wrong size or fanout table gives an error on standard error, and its pack is left out. A damaged `.pack` is not noticed. |

### Linked worktrees in `prune`, `gc` and `--all` (git-worktree)

Primary: [git-worktree(1)](https://git-scm.com/docs/git-worktree), [git-gc(1)](https://git-scm.com/docs/git-gc), [git-rev-list(1)](https://git-scm.com/docs/git-rev-list). Where the pages are silent, the rule is what Git 2.43.0 and 2.56.1 do; where these two differ, Git 2.56.1:

| Case | Normative meaning |
|------|-------------------|
| `worktree prune` | Deletes the record of a worktree that is missing when the `index` in the record is not newer than `--expire`; a record without an index is old. `never`, `false` and `--no-expire` keep it, and without the option every such record goes. The last `--expire` counts. A text that is no time ends with 128 and deletes nothing. |
| Other records | Without `gitdir`, with an empty one, or no directory at all: they go at any age. Of two records for one worktree the first by name stays, and the main worktree needs none. A record with a file `locked` always stays; `worktree add` locks the record that it is making, with the reason `initializing`. |
| Messages of `prune` | On standard error, with `-v` or `-n`. A record that cannot be deleted is named, the others go, and the exit status is 0. The directory `worktrees` goes with its last record. |
| `worktree list` | Calls a record `prunable` that `prune` with the same `--expire` would delete because its worktree is missing. |
| `<worktree>` of `lock`, `move`, `remove`, `unlock` | The one whose path ends in these parts, when no other one does, the main worktree included; else the one at this path, seen from the current directory. The name of the record means nothing. When neither fits, 128 and nothing is done (#2057). |
| `worktree remove` | Without `--force` it deletes only a worktree in which `status` finds nothing: no difference between `HEAD` and the index or between the index and the files, no conflict, no untracked file. Ignored files do not count, nor files marked with `--assume-unchanged` or `--skip-worktree`, nor untracked ones under `status.showUntrackedFiles=no`. A state that cannot be read keeps the worktree. A locked one needs `--force` twice (#2056). |
| The `.git` file of a linked worktree | When it is missing or does not lead to the record, `worktree remove` and `worktree move` end with 128 and change nothing, also with `--force`; `remove` goes on when the whole directory is gone. |
| A worktree without a commit, or with a `HEAD` that cannot be read | `worktree list` shows it with an id of zeros, and in the second case `(error)`; the other commands find it. |
| `gc`, `maintenance run` | Delete these records before they pack, by `gc.worktreePruneExpire`, or after three months. The value is `now` or a time before the present; another one ends with 128 before anything is done. |
| `--all` | Also the `HEAD` of every other worktree, in `rev-list`, `log`, `pack-objects` and `fsck`, under the names `main-worktree/HEAD` and `worktrees/<id>/HEAD`. One that cannot be read or has no commit yet is left out; one whose commit is missing ends with 128. `--single-worktree` turns this off for each `--all` after it. |

### Header of a bundle (git-bundle)

Primary: [gitformat-bundle(5)](https://git-scm.com/docs/gitformat-bundle), [git-bundle(1)](https://git-scm.com/docs/git-bundle).

| Case | Normative meaning |
|------|-------------------|
| Version that `create` writes | 2 for SHA-1 and 3 for SHA-256, also with `--version=-1`. Version 3 names the object format. Version 2 for SHA-256 ends with 128. |
| Reading | An object format or a capability that is not known is refused. `clone` makes a repository of the object format of the bundle. |
| Bundle of a SHA-256 repository with the header of SHA-1 | Versions of arks up to 1.3.16 and 2.2.5 wrote it, and Git cannot read it. arks reads it by the length of its ids. |

### UX principles (arks-specific, non-semantic)

11. **Git muscle memory without lying.** Same subcommand names as Git for inventory commands; never advertise full parity before Wave Pc exit.
12. **Agent-friendly + human parity.** Stable non-interactive / scripted defaults remain; **TTY interactive prompts and editor-driven flows that stock git exposes MUST be Claimed or impossible+slice** under [[research:root/20261110212414]] (FS1+) — “agent bar” convenience MUST NOT forever N/A real git features.
13. **Crate placement.** CLI crate is outer: depends inward; libraries MUST NOT depend on the CLI bin ([[sot:root/crate-architecture]]).

## Why

arks is a Git-compatible **replacement CLI** on the **same `.git`**. Formats alone are not enough: users who already type `git …` must be able to **alias to `arks`** and keep muscle memory. Raising the end-state to **symmetric CLI parity + alias drop-in** (pinned Git man pages + clean-room oracle) prevents “subset MVP forever” while still allowing bottom-up engine delivery and phased porcelain waves. Server plumbing (**Wave Sv / M11**) is a separate production-server bar so M9 stays an honest client alias target. Refuse-closed behavior avoids silent incompatibility under alias. Exclusions keep GUI/`scalar` from blocking the CLI-parity production bar. Non-git product CLI (`forge`, `host-env`, in-process `lfs`, CELIR Claimed path) is **trimmed** ([[research:root/20261111035700]]); `lease`/`lock` remain intentional asymmetry.

## Verification

Manual until harness exists. Authoritative product claims use [[sot:root/product-verification-clean-room]] and Gate IDs in [[sot:root/interop-test-matrix]].

1. `spec check` clean for this SoT.
2. Every claimed command maps to git-compat / research (no orphan UX).
3. Clean-room gates: foundation (G6), remotes (G7+), porcelain waves (G12–G14 including alias-ready), production closure (roadmap).
4. `--help` matches the claimed tier; production help matches inventory minus exclusions; alias docs honest.
5. Dependency direction: CLI → libs only.
6. Alias-ready: at least one clean-room recipe runs claimed workflows with `git` aliased to `arks` before M9 exit.

## Open decisions

| Decision | Status | Notes |
|----------|--------|-------|
| Exact Wave Pa/Pb/Pc command partition tables | **Pa frozen** in [[plan:root/20261108183810]]; **Pb frozen** in [[plan:root/20261108183811]]; Pc plan-owned | Amend plans without lowering production bar |
| Whether `pull` fully closes in M6 vs M7/M8 | **M7:** FF-only `pull`; **M8:** `pull --rebase` claimed; other strategies → Pc | Refuse incomplete forms until claimed |
| Plumbing inventory minimum beyond everyday scripting set | **Claimed under M15 / Fs-1+** | [[sot:root/cli-flag-parity-full]]; expand until porcelain does not depend on missing plumbing |
| Advancing clean-room Git pin | **Closed (process)** | MUST follow [[sot:root/clean-room-git-pin-advance]]; prior evidence does not carry silently |
| Credential helper / askpass parity depth | **Claimed (TTY + OS wallets)** | HTTPS Basic via `arks credential fill` + `credential.helper` + `GIT_ASKPASS`/`core.askPass` + TTY when `GIT_TERMINAL_PROMPT`≠`0` + first-party `wincred`/`libsecret`/`osxkeychain` — [[sot:root/credential-helper-askpass]]; Gate **G33** [[evidence:root/20261110224000]] [[evidence:root/20261110233000]]; forge OAuth out |
| Full inventory vs M9 refuse ledger | **M15 historical; M16 active** | M9/M15 receipts frozen; complete symmetry = M16 exit + G21 ([[sot:root/cli-flag-parity-complete]]) |
| Per-flag refuse leftovers after M15 | **Scheduled M16 Sy** | Must become implement or N/A — not lasting refuse |
