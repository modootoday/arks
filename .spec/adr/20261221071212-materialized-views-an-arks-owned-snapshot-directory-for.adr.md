---
id: adr:root/20261221071212
title: "Materialized views: an arks-owned snapshot directory for running tools on a base plus a lane delta"
status: active
created: 2026-12-21T07:12:12Z
updated: 2026-12-21T07:40:47Z
tags: [adr, v2, kinetic, workspace, view, materialize, sandbox, confinement]
rel:
  depends_on: [adr:root/20261208090000, adr:root/20261129153000, sot:root/arks-v2-frontier-scale-vfs-agent-forge]
---

# Materialized views: an arks-owned snapshot directory for running tools on a base plus a lane delta

Date: **2026-12-21 UTC**. Everything below is **Design**. Nothing here is Claimed or Verified.

## Context

[[adr:root/20261208090000]] accepted one trade-off for virtual lanes: all lanes share one build and test tree, so a lane that needs its own compiler or test run still falls back to `arks ws spawn --cow`. That fallback is the expensive path this ADR removes. The goal is a directory that holds one tree (a commit, or a base plus one lane's delta), appears in seconds or less, runs ordinary tools (`cargo`, `node`, `bun`, `tsc`, test runners, git hooks), and is thrown away afterwards.

No current surface provides that. The state on `v2.0` at `514f6ea` (the files cited are identical on `main` at `b0a5b97`):

- **`ws spawn --in-memory`** is a map in memory (`spawn_in_memory_workspace`). `ws exec` reads, writes, deletes, diffs and commits. It runs no command of the caller's choosing. Its `--commit` does run the commit hooks, and for an in-memory workspace it runs them in the primary worktree with a temporary index (`run_ws_commit_hooks`).
- **`ws spawn --cow`** and **`--physical`** call `materialize_sparse_cone` and register a stock linked worktree. `--physical` always writes from the object store. `--cow` clones a file only when the primary's copy still hashes to the blob, which costs a read and a hash whenever the stat check misses, and it writes the file in full on a filesystem without reflink (ext4, NTFS).
- **`ws spawn --cow --share-cache`** already binds dependency directories with care: `bind_shared_cache` splits a cache directory and recreates workspace package links (`collect_workspace_package_links`, `bind_split_cache_dir`). `link_cache_entry` hardlinks cache files, so an in-place write through one reaches the shared copy.
- **`sandbox eval`** on an in-memory fork with no profile calls `materialize_commit_to_dir` on every invocation: a full materialization per run. `bind_worktree_ignored_overlay` then symlinks ignored dependency directories from the primary worktree. Under `bwrap`, Landlock or Seatbelt those targets are read-only; with confinement off, a tool that writes into them writes into the primary checkout.
- **Lanes keep no content.** An uncommitted lane hunk is a range and a hash (`HunkOwnership`); the bytes are only in the shared working directory. The one public builder of a base-plus-lane tree, `preview_lane_commit_tree_with_converter`, refuses unapplied lanes, walks the whole worktree, and takes no lock.
- **`arks-vfs`** is linked into every build. It holds the reflink primitive (`clone_file_cow`) and the capability probe; only its mount tier sits behind the `vfs` feature. That tier serves tracked paths from a memory overlay with a 64 MiB file cap, and is the wrong base for a directory a build tool writes into.
- **Confinement** lives in the `arks` binary crate (`sandbox_confinement`): `bwrap` on Linux, Landlock as fallback, a Seatbelt profile on macOS, nothing on Windows. It binds `$GIT_COMMON_DIR` read-only, so a hook that writes an object fails inside it. Under Landlock a strict run that disallows networking still proceeds with the network open; the attestation records `network_isolated: false`.
- **Checkout conversion** (end-of-line, filters) is applied only by `arks-remote`. `materialize_sparse_cone` writes blob bytes as they are.

Two defects surfaced while reading this code:

1. `probe_platform_vfs_capabilities` sets `cow_reflink_supported` to `true` for Linux, macOS and Windows without testing the volume. `arks ws vfs-probe` therefore reports reflink support on ext4.
2. `REFLINK_UNSUPPORTED` in `ws.rs` is a process-wide flag. It is set on a failed clone and also on paths with no clone attempt (same source and destination), and it is never keyed by device. The cost is bounded where the fallback `std::fs::copy` can itself share extents, and is a full copy elsewhere, ReFS in particular.

### Host observations

From one downstream monorepo: 60,495 tracked files (609 MiB) across a root and 45 gitlinks, ext4, Linux 6.8, 8 vCPU. These are host observations, not clean-room evidence.

| What | Result |
| --- | --- |
| Linked worktree plus dependency install, to commit a one-line change | 871 s, most of it waiting on a host-wide install lock |
| Full copy of every tracked file | 126.5 s |
| Hardlink of every tracked file, no data copied | 9.5 s cold, 6.2 s warm; removal 1.8 s |
| overlayfs mount alone, in an unprivileged user and mount namespace | 0.21 s, 4 KiB written |

The overlay figure is the mount only, with no tree, index or gitlink work, on a host where `kernel.apparmor_restrict_unprivileged_userns` is 0. Ubuntu 23.10 and later default it to 1, default Docker seccomp denies the namespace, and overlayfs cannot take another overlayfs as its upper layer.

The same repository showed three hazards:

- **The working tree is not a base.** It holds every applied lane at once and changes while other work runs. overlayfs does not define what a mount shows when its lower layer changes underneath it.
- **Dependency directories link back into the tree.** An isolated-layout `node_modules` holds a package store, tool caches written at its top level, and workspace links such as `node_modules/@scope/pkg -> ../../tools/pkg`. Linked as one unit from a shared copy, it resolves workspace packages to the shared copy's sources.
- **Submodule git directories point at one worktree.** A module's config holds a `core.worktree` that names the primary checkout. A second directory that reuses the module git directory makes git compare its index against the primary checkout's files.

Prior art: VFS for Git shipped its own Windows filter driver and a macOS kernel extension, dropped both, and was succeeded by sparse checkout plus a file monitor (Scalar). Bazel removed sandboxfs after the platform support under it changed. EdenFS carries a different kernel interface per operating system.

## Decision

1. **No new crate.** Every part of a view already has an owner, and a new crate would either duplicate `cow_ws` or force published API out of `arks-kinetic`.
   - `arks-kinetic` gains a `view` module beside `cow_ws`: lifecycle, the choice of form, the registry record, generated directories. It keeps `#![forbid(unsafe_code)]`; operating-system calls are passed in, as `materialize_sparse_cone` already takes its clone function.
   - `arks-vfs`, in its default build, gains the operating-system primitives next to `clone_file_cow`: real probes, the per-device fallback record, hardlink, directory junction and overlay mount helpers. Its mount tier is not touched.
   - The `arks` binary gains `cmd/kinetic/view.rs` beside `sandbox.rs` and keeps confinement. Confinement moves to a library only when a second consumer needs it.
   - The lanes module gains a public lane snapshot (Decision 2).

2. **A view is a read-only snapshot of one tree, and it is discarded.**
   - `--rev <commit>` uses the commit's tree and needs nothing from lanes.
   - `--lane <name>` first takes a lane snapshot: under the lane lock, arks reads only the paths the lane owns, writes a tree whose base is the lane's head commit, and records it. Other lanes' edits and unassigned edits are not part of it. This is new work; the existing preview builder is not used.
   - Tracked files in a view are read-only. Nothing edited in a view returns to a lane. `--writable` is an explicit exception that costs a copy.

3. **Blob cache.** Checked-out file content is cached under `$GIT_COMMON_DIR/arks/`, keyed by object id, executable bit and a fingerprint of the checkout conversion for the path. Views apply the same conversion as a checkout, which means cone materialization gains it. Cache files are read-only, a file whose size or timestamps no longer match its record is rebuilt, and entries no view or base directory links are evicted by age.

4. **Three forms of a view, chosen by probe.**
   - **Link form**, required on every operating system: each tracked file is a hardlink to its cache file. No file data is written. It needs the view and the cache on one volume.
   - **Overlay form**, Linux only and host-gated: a base directory for the tree (hardlinks to the cache, built once per tree, never modified) is the lower layer of an overlayfs mount inside an unprivileged user and mount namespace, with a per-view upper directory held by one process. The view exists only inside that namespace, so the run step enters it. The live working tree is never a lower layer.
   - **Copy form**: the fallback when links are not possible, and the form `--writable` uses. It clones where a real probe of source and destination succeeds and copies otherwise.

5. **Generated directories are declared, and build on `bind_shared_cache`.**
   - The declaration is read from the view's own tree, not from the working directory, so a lane cannot loosen its own isolation. It lives in a new versioned file, because the current policy parser rejects unknown keys and older binaries would fail on a new section.
   - Each ignored directory a view needs is `shared` or `fresh`. An undeclared ignored path is absent from the view.
   - A `shared` directory is keyed by the tracked files that determine it (a lockfile) and frozen read-only in a store. A view binds it split, as `bind_split_cache_dir` does: workspace package links are recreated to resolve inside the view, the top level is a real directory so tool caches written there stay in the view, and no file is hardlinked into a writable position.
   - A `fresh` directory is created empty and writable in each view.

6. **Git state is private to a view.**
   - A view has its own `HEAD`, index and objects directory under `$GIT_COMMON_DIR/arks/views/<id>/`, with the common object store as a read-only alternate. Hooks that write objects work under confinement, and nothing they write reaches the common store.
   - The view is recorded as a workspace and its tree is kept under `refs/arks/views/<id>`, so collection keeps it and primary scans skip it. A view directory is never placed inside the primary worktree.
   - `view run` removes repository-locating `GIT_*` variables before it sets its own.
   - Gitlink content is materialized as plain files from the module's object store, inside the same sparse cone. Git operations on a gitlink's own repository from inside a view are refused; they never resolve to the primary checkout.

7. **`view run` reuses confinement, and strict is defined per property.** The properties are filesystem writes, network, git state and credential files. `--confinement strict` fails closed on each property the host cannot enforce. A Windows Job Object contains the process tree and nothing else, so strict fails closed on Windows for filesystem writes until a restricted token or AppContainer backend exists. The Landlock network gap is fixed as part of this work. A microVM or gVisor backend needs its own ADR.

8. **No arks-owned kernel code.** arks does not ship a Linux kernel module, a macOS kernel or system extension, or a Windows minifilter driver. The isolation this design needs comes from facilities the operating systems already provide. Owning kernel code would add out-of-tree module rebuilds and Secure Boot signing on Linux, entitlement and notarization gates on macOS, and EV signing with HVCI compatibility on Windows.

9. **Rust only.** No C++ and no embedded Lua; the feature needs neither, and the workspace's only C toolchain need today is the `ring` dependency. An embedded scripting runtime is reconsidered only if the declaration in Decision 5 outgrows configuration.

10. **Order of work.** (a) The two defects: a real probe that takes source and destination, and a fallback record keyed by device pair. (b) Link form for `--rev`, with private git state, on Linux and Windows. (c) Generated directories. (d) `view run` with per-property strict. (e) Lane snapshot and `--lane`. (f) Overlay form. (g) `sandbox eval` moves onto views, and the in-memory commit hooks stop running in the primary worktree. Each step ships with its receipts.

11. **CLI surface.** `arks view create|run|list|discard`, `Personality::Arks` only, each with `--json`. `ws spawn` keeps its current meaning. Built-in skills, rules and plugin manifests are updated in the final phase, as [[adr:root/20261208090000]] required for lanes. This ADR adds a fourth use to the three workspace tiers of [[adr:root/20261129153000]] and does not change them.

## Consequences

- **Positive.** A commit or a lane can be built and tested in its own directory without a linked worktree or a dependency reinstall. The required form copies no file data on any operating system. Tool writes stop reaching the primary checkout.
- **Trade-off.** The link form costs one link per tracked file: 6 to 10 seconds for 60,000 files in the observation above. A sparse cone or the overlay form is what brings a large repository near a second, and the overlay form is unavailable on many hosts. A formatter or any fix-in-place command fails inside a view and has to run in the lane. NTFS allows 1,023 links to one file. A new index has no stat data, so the first status in a view rehashes the cone unless the index is written with it.
- **Not decided here.** Whether the blob cache is shared across clones of one repository. The schema of the declaration file. Whether base directories are rebuilt per tree or advanced by diff when no view holds them. How view lifecycle is journaled and where its lock ranks.
- **Verification.** Clean-room receipts are Linux Docker only, where the overlay form and `bwrap` will be skipped as host-gated; Windows and macOS receipts are advisory and are labelled so. Acceptance needs, per form: creation time on a repository with gitlinks; `git fsck --full --strict` on the primary repository after create, run and discard; proof that a run changes no file, index, object or cache entry outside the view, including after an attempted in-place write, an attempted dependency install and a commit hook; workspace packages resolving to the view's sources under `node`, `bun` and `tsc`, with watch mode; `cargo` with a fresh and with a shared `target`; and strict failing closed per property.

## Alternatives considered

- **A new `arks-materialize` crate.** Rejected: materialization and cache binding live in `arks_kinetic::cow_ws`, the reflink primitive and probe live in `arks-vfs`, and confinement lives in the binary. A new crate would duplicate one of them or move published API, and would add a name to the publish chain.
- **Extend the `arks-vfs` mount tier.** Rejected: it projects tracked paths into a memory overlay behind an optional kernel mount. A build needs ignored directories and a disk-backed writable layer.
- **An arks-owned kernel component for full isolation.** Rejected for the cost named in Decision 8, and because VFS for Git shipped exactly that and withdrew it.
- **Writable views by default.** Rejected: a copy of every tracked file took about two minutes in the observation above, against seconds for links. Edits already have a home in lanes.
- **The live working tree as the overlay lower layer.** Rejected: it contains every applied lane, and it changes under the mount.
- **Link a dependency directory as one unit.** Rejected: workspace links inside it resolve to the shared copy's sources, and tool caches land in the shared copy.
- **Require a reflink filesystem.** Rejected: ext4 and NTFS are the common case for the users this serves.
