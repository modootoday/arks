# Changelog

All notable changes to `arks` are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases adhere to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- `lane(<name>)` now resolves to the lane head in Git-shaped verbs that take a revision, such as `arks show`, positional `arks log`, `arks diff`, and `arks rev-parse`, when Kinetic Mode is enabled; a ref or path of that literal name still wins and repositories without Kinetic Mode are unchanged (`#953`).

### Fixed

- **Workspace VFS probe (`crates/arks-vfs/`, `crates/arks/`):**
  - `arks ws vfs-probe` now derives `cow_reflink_supported` from a real clone of a temporary file from the current worktree into the default `ws spawn --cow` parent directory (or `--path <dir>`) instead of reporting `true` on every Linux, macOS, and Windows volume; the probe uses one temporary file per directory: unnamed `O_TMPFILE` files on Linux (named files only where the filesystem rejects `O_TMPFILE`; those can be left behind if the process is killed mid-probe), delete-on-close files on Windows, and named files on macOS that can be left behind if the process is killed mid-probe (issue `#1149`).
  - Text mode names a supported clone method with the JSON spelling (for example `linux-ficlone`).
  - When the probe cannot run (for example an unwritable or missing directory), `arks ws vfs-probe` reports `false`, prints the status and reason in text mode, and writes one `warning:` line to stderr in both text and `--json` modes; the exit code stays `0`.
  - Unknown arguments to `arks ws vfs-probe` are now a usage error instead of being ignored.
  - `arks_vfs::probe_platform_vfs_capabilities()`, and therefore the `cow_reflink_supported` reported by `arks ws mount`, now reflect a real probe of the current directory, using the same temporary files there.
- **Reflink fallback per device pair (`crates/arks-vfs/`, `crates/arks/`):**
  - `ws spawn --cow`, sandbox materialization, and submodule workspaces no longer stop attempting reflink clones for the rest of the process after one plain copy; the fallback is remembered per (source device, destination device) pair and only after the OS refused a real clone for a reason that describes the volume or the pair, so a same-file early return or a per-file refusal no longer disables cloning (issue `#1150`).
  - New `arks_vfs::clone_file_cow_recorded` with `ReflinkFallbackRecord` and `reflink_device_pair`; `clone_file_cow` is unchanged.
  - Known limit: the record lives for the process, and a device identity can be reused after a volume is remounted, so a long-lived process (daemon, MCP server) can keep copying on a pair that became clonable until it restarts.
- **`arks lock` skips arks-owned state (`crates/arks/`, `crates/arks-kinetic/`):**
  - `arks lock inspect` and `arks lock clear --stale` no longer walk `.git/arks/views/` (materialized views) or the `ws spawn --share-cache` store `.git/arks/cache/`, and never list or clear `view-*.lock` / `view-*.meta` in the lanes lock directory. Before, `lock clear --stale --force-stale` deleted a held view lock, which holds no pid, so a second process could take it, and deleted package `Cargo.lock` / `yarn.lock` files in the share-cache store.
  - `arks lock clear <path>` refuses a path under those directories or a view lock file, including a `view-*.lock` that is a symlink.
  - Each refusal over a view path names the path and says that this arks has no `view` command, so no view can be running from it, and that the path is removed by hand. A later arks will name `arks view discard <id>`.
  - `arks kinetic disable --purge` refuses while a view exists or may be in progress: while `.git/arks/views/` holds a view record or an id-named directory without one, or the lanes lock directory holds a `view-*.lock`. The message says which it found and names the path. With none of them it behaves as before (issue `#1163`).
  - New `arks_kinetic::views` layout names and helpers (`views_root`, `is_view_id`, `list_view_record_dirs`, `list_view_dirs_without_record`, `list_view_lock_files`, `refuse_purge_while_views_exist`, `view_path_refusal_note`, ...), `lane_locks_dir` and `share_cache_store_parent`; `purge_kinetic_sidecar` performs the same refusal.
- **`core.trustctime` (`crates/arks/`, #1161):**
  - The stat comparisons that include ctime now honour `core.trustctime` as git-config(1) describes it: with `false`, a difference in ctime alone no longer makes an entry stat-dirty. They are `diff`, `diff-index` and `diff-files` (work-tree side), `difftool`, the clean-tree check of `filter-branch`, `read-tree -m -u` and `checkout-index` (`verify_uptodate`), `reset --merge` and `--keep`, and the Kinetic colocated index sync. The default stays `true`.
  - The value is read through the usual config resolution (system, global, repository, `GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`, `-c`) and, only under `extensions.worktreeConfig` set in the repository's own config (not the global file, `-c` or `GIT_CONFIG_*`, which git ignores for extensions), the worktree's own `config.worktree`, as git-config(1) says; in a linked worktree that is that worktree's file, not the main worktree's. A value git does not accept as a boolean is `fatal: bad boolean config value '<v>' for 'core.trustctime'` (status 128) in those commands, as in git.
  - Measured against stock git 2.43.0 (host, advisory), with an entry whose only change is its ctime: under `false`, `read-tree -m -u`, `checkout-index` and `reset --merge` now proceed as git does instead of refusing; under `true` or unset both refuse.
  - The work-tree side of `diff` reads `core.trustctime` as above, and `core.filemode`, `core.symlinks`, the end-of-line settings and the submodule ignore settings from the common directory as before. That is two config loads per command, as on `v2.0`: one for those settings (the end-of-line settings used to have a load of their own) and one for `core.trustctime`.
  - The boolean parser differs from git's for some integers: `0x0` and `0x1` are fatal in arks and read as false and true by git; `08`, `3000000000` and a quoted `"0 "` are fatal in git and read as true, true and false by arks. A git-exact parser (`arks_repo::parse_config_bool`) arrives with #1171; this change does not depend on it.
  - Known limits, unchanged here: stock git rejects an invalid `core.trustctime` in every command, and arks only where it compares ctime; `status`, `add`, `update-index --refresh` and `stash` compare size and mtime only and do not refresh a ctime-only change into the index (#1164); `diff-files` does not list a ctime-only change under `true`, where git does; arks compares mtime and ctime nanoseconds, which stock git built without `USE_NSEC` does not; `core.checkStat` is not read; and in a linked worktree under `extensions.worktreeConfig`, `diff` takes `core.filemode` and the end-of-line settings from the main worktree's `config.worktree` instead of its own, as on `v2.0` (a separate issue).
- **Work tree of a git directory reached through `GIT_DIR` (`crates/arks-repo/`, `crates/arks/`, `crates/arks-kinetic/`):**
  - With `GIT_DIR` or `--git-dir`, the work tree is now `GIT_WORK_TREE` or `--work-tree`, else `core.worktree` (absolute or relative to the git directory), else the current directory, unless `core.bare` is true, as git(1) and git-config(1) describe. A git directory not named `.git` was treated as bare and every work-tree command failed, including arks commands in a hook that stock `git commit` starts (issue `#1160`).
  - `core.bare` is read when bareness is decided: a repository is bare when `core.bare` is not `false` and it has no work tree. `rev-parse --is-bare-repository` and the index sync of Kinetic operations use that.
  - `core.worktree` is honoured for a discovered `.git` directory or `.git` file too, and `core.bare = true` leaves a discovered `.git` directory without a work tree. Without `extensions.worktreeConfig` a linked worktree ignores `core.worktree` and `core.bare` in the shared config; with it they apply in the main and in linked worktrees, and each worktree's `config.worktree` overrides them. Measured with stock git 2.43.0 (host, advisory) over the 96 combinations of the extension, the shared `core.bare` and `core.worktree`, and `config.worktree`, in the main and in a linked worktree.
  - A relative `core.worktree` is resolved as stock git resolves it, from the git directory's real location (a `GIT_DIR` reached through a symlink resolves `..` against its target), and a missing directory is fatal (`fatal: cannot chdir to '<value>'`, status 128). Any other work tree may lack its last component only (`fatal: Invalid path '<prefix>'`).
  - An invalid boolean in `core.bare` or in `GIT_IMPLICIT_WORK_TREE` is fatal with stock git's message. Both accept the integers stock git accepts, read as `git_parse_int` reads them: decimal, `0x` hex or leading-`0` octal, an optional `k`, `m` or `g` unit, and a scaled value within `-2147483647..=2147483647` (`0x10` and `1k` are true, `08` and `3000000000` are fatal).
  - A `GIT_DIR` or `--git-dir` that names a `.git` file is followed to the git directory it names, read as stock git reads it: the file must start with exactly `gitdir: ` (else, or when unreadable, `fatal: invalid gitfile format`), nothing after it is `fatal: no path in gitfile`, and the rest of the line, spaces included, is the path (`fatal: not a git repository` when it names none).
  - Under `--bare`, hooks and `!` aliases are started with `GIT_IMPLICIT_WORK_TREE=0`, as stock git exports it, so a git or arks command they run with `GIT_DIR` does not take its current directory as the work tree.
  - `rev-parse --show-toplevel`, `--is-inside-work-tree`, `--show-prefix` and `--show-cdup` use the same work tree; outside it `--show-cdup` prints the work tree's path, and nothing when there is none. On Windows these paths drop the `\\?\` prefix and use forward slashes, as Git for Windows prints them; a UNC path (`\\?\UNC\server\share\...`) prints as `//server/share/...`.
  - `--bare` with a git directory leaves it without an implicit work tree, and `core.bare = true` with `core.worktree` prints `warning: core.bare and core.worktree do not make sense` and stays bare, as stock git does.
  - Behaviour change for existing hooks and scripts: with `GIT_DIR=/r/.git` and the current directory `/r/sub`, the work tree is now `/r/sub` (the current directory, as stock git takes it), not `/r`; and a linked worktree's administrative directory reached through `GIT_DIR` now takes the current directory as its work tree instead of the checkout its `gitdir` file names.
  - Stock git exports `GIT_IMPLICIT_WORK_TREE=0` to hooks and `!` aliases when it found the repository as a git directory by discovery (a bare repository, or the inside of a `.git` directory), also when `GIT_WORK_TREE` or `--work-tree` gives a work tree; arks now does the same.
  - `core.bare`, `core.worktree`, `core.repositoryformatversion` and `extensions.*` are read with git's config syntax: quotes, the escapes `\\`, `\"`, `\t`, `\n` and `\b`, `#` and `;` comments, continuation lines, and keys on the line of their section header, so a `core.worktree = C:\\a\\b` that stock git writes reads as `C:\a\b`. A line git cannot parse is `fatal: bad config line <n> in file <path>`, and a `core.worktree` with no value is `error: missing value for 'core.worktree'` before it. The file is read as bytes, as stock git reads it: a value that is not UTF-8 is decoded lossily and no longer makes the whole file read as empty (which dropped `core.bare` and let a repository with unknown extensions open), a UTF-8 byte order mark at the start is skipped (it failed every command with `fatal: bad config line 1`) while a partial one is a bad line 1, and white space is git's (space, tab, LF, CR), so a line starting with a form feed is a bad line and a vertical tab stays in the value. A key before any section is reported as `error: key does not contain a section: <key>` and skipped, once per file and process. `include.path` is still not followed by this reader (known limit).
  - `core.repositoryformatversion` is read as git reads an integer (`0x1`, `010` and `1k` are 1, 8 and 1024); a value above 1 is `fatal: Expected git repo version <= 1, found <n>`, and one that is not a number is `fatal: bad numeric config value '<v>' for 'core.repositoryformatversion' in file <path>: invalid unit` (or `out of range`). Without the key, or with `-1`, stock git's setup ignores `core.bare` and `core.worktree` (`read_repository_format` clears the format) and arks now does the same on the command path; `core.bare` still decides bareness afterwards, so `GIT_DIR` naming such a repository with `core.bare = true` takes the current directory as the work tree and answers `false` to `--is-bare-repository`, as stock git does (measured: 2.43.0, host, advisory).
  - `diff`, which also runs outside a repository, treats a repository with unknown extensions or a format version above 1 as no repository, after stock git's warning (`warning: unknown repository extension found:` with one tab-indented key per line, plural for several; `warning: Expected git repo version <= 1, found <n>`). When it goes on to compare two paths in a repository it found by discovery, it repeats the reason as stock git does: `warning: ignoring git dir '<dir>': <reason>`, where `<dir>` is `.git`, `.` inside the git directory, or the git directory a `.git` file names; with `GIT_DIR` there is no second warning.
  - On Linux and macOS an absolute work tree (`core.worktree`, `GIT_WORK_TREE`, `--work-tree`) is resolved physically, as stock git resolves it: symlinks and `..` are followed, a missing last component is kept after its resolved parent, and a missing earlier component is `fatal: Invalid path '<resolved prefix>/<component>'`. A work-tree command in a work tree whose directory is missing is `fatal: this operation must be run in a work tree`. On Windows the path is kept as given.
  - A `core.worktree` whose value is not UTF-8 names the directory with those bytes on Linux and macOS, as stock git uses them (before, the value was decoded lossily, so a `\xff` byte became U+FFFD and arks failed or used a directory of that name); `rev-parse --show-toplevel` prints the path's bytes. `GIT_WORK_TREE` was already read as bytes. On Windows such a value is still replaced with U+FFFD (not measured against git for Windows).
  - A `.git` file found by discovery is read with the same rules as one named by `GIT_DIR`; a malformed one is now fatal with stock git's message (status 128) instead of `error: invalid .git file` (status 1).
  - A fatal error while setting up the repository is no longer hidden by a fallback: `diff` dies with it (status 128) instead of falling back to `--no-index` usage, and `init --kinetic <dir>` and the MCP server's repository lookup report it instead of retrying the path as a git directory.
  - A push into, or a fetch into, the branch checked out in a non-bare repository whose git directory is not named `.git` (an absorbed module's git directory, or a git directory with `core.bare = false`) is refused as stock git refuses it (`receive.denyCurrentBranch`; `refusing to fetch into branch ... checked out at '<path>'`, where the path is the git directory, as stock git names it).
  - `Repository::open`, which servers, the daemon, LFS and backups use, is unchanged in where it looks for the work tree. It now reads `core.bare` with the config syntax above, and an invalid `core.bare` fails the open, as it fails stock `git upload-pack`, `git receive-pack` and `git-http-backend` (measured: stock git 2.43.0, host, advisory). It does not read `config.worktree`, and the `GIT_COMMON_DIR` variable does not change its `core.bare` (both apply on the command path only). It still takes `GIT_COMMON_DIR` from the environment to find the common directory, as before this change.
  - So a repository whose config has a line git cannot parse, an invalid `core.bare`, or a `core.repositoryformatversion` that is not a number or is above 1 no longer opens; each server refuses the request for that repository and serves the others: smart HTTP answers 500 with the message, the daemon logs `fatal: <message>` and answers `no such repository`, fabric sync and recovery and push-onto answer 500 (`repository unavailable`, `repository could not be opened`), and LFS streaming leaves the request to the ordinary handler, which answers 500. Forge push rules now read the commit history from the repository receive-pack already holds open (`arks_hub::push_verdicts` takes a `&Repository` instead of a git directory); before, they opened it a second time and, when that failed, treated the history as empty, so a `required_linear_history` rule let a merge through.
  - Public API of `arks-repo`: new `Repository::open_for_command`, `Repository::is_bare`, `Repository::bare_and_worktree_conflict`, `NEWER_FORMAT_VERSION`, and in the new `work_tree` module `CoreLayout`, `GitDirReached`, `ResolvedWorkTree`, `WorkTreeRequest`, `resolve_work_tree`, `realize_work_tree`, `is_bare`, `parse_config_bool` and `without_verbatim_prefix`. `CoreLayout.worktree` is an `Option<PathBuf>`, not a `String`, so a `core.worktree` that is not UTF-8 keeps its bytes.
- **Clone onto a hard link of the source (`crates/arks-vfs/`):**
  - `arks_vfs::clone_file_cow` and `clone_file_cow_recorded` no longer empty the source when the destination is a hard link to it (#1156). The same-file check now compares file identity (device and inode on Unix, volume serial number and 128-bit file id on Windows) instead of only canonical paths, so such a call returns the same-file outcome without opening either name for writing and records nothing. Canonical paths are still compared when identity cannot be read. On macOS this changes the result: such a destination used to be unlinked and replaced by an independent clone of the source; it is now left as a hard link to the source, as on the other platforms.
  - The clone step on Linux and Windows now opens the destination without truncation and compares the two open files before truncating it, so a destination that becomes a hard link to the source after the check is left intact as well. Identity reported as unknown (inode number 0 on Unix, an all-zero file id on Windows) falls back to the canonical-path comparison. Known limit: the plain-copy fallback still opens the destination by path.

## [2.2.5] - 2026-12-18

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override`): adds OS sandbox confinement and confinement attestation, submodule gitlink fidelity across Kinetic operations, MCP policy and lease enforcement with 8 new Kinetic MCP tools and structured error parity, and `help --all/-a` discoverability flags, while hardening Kinetic lane lock ordering, lease reclaim, strict undo, and CAS guarantees.

### Added

- **Sandbox OS Confinement (`crates/arks-kinetic/`, `crates/arks/`):**
  - Enforced OS-level process confinement (`linux-bwrap`), sensitive environment scrubbing, wall-clock command timeouts, and verifiable confinement attestation across `arks sandbox` execution paths (PR `#1133`).
- **Kinetic Submodule Fidelity (`crates/arks-kinetic/`, `crates/arks/`):**
  - Preserved submodule gitlink entries and dirty/staged submodule state fidelity across `sandbox`, `absorb`, `ws`, and `swarm` operations (PR `#1135`).
- **Agent & MCP Parity (`crates/arks/`):**
  - Added policy and lease enforcement, structured error codes, effects parity (`--effects`), and 8 Kinetic MCP tools (`lane_*`, `lease_*`, `sandbox_*`, `swarm_*`) in `arks mcp serve` (PR `#1137`).
- **CLI Help Discoverability (`crates/arks/`):**
  - Added `--all` / `-a`, `--guides` / `-g`, and `--config` / `-c` flags to `arks help` output rendering (PR `#1139`).

### Fixed

- **Kinetic Concurrency, Locks & CAS (`crates/arks-kinetic/`, `crates/arks-lease/`, `crates/arks-refs/`, `crates/arks/`):**
  - Serialized concurrent Kinetic lane operations and hardened lock acquisition across parallel lane and swarm workflows (PR `#1127`).
  - Hardened `RefLock` and lease stale-owner reclaim and symref update handling (PR `#1129`).
  - Enforced deterministic lock acquisition order, strict undo semantics, single-op bookmark atomicity, and compare-and-swap (CAS) precondition checks (PR `#1131`).

## [2.2.4] - 2026-12-14

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV): fixes classic verbs and Kinetic lanes that lost, staged, or committed the user's uncommitted work (`reset`, `stash`, `am`, `bisect`, `rebase`/`cherry-pick` abort, `sandbox promote`, `undo`, `draft`, `amend`), records a lane applied with conflicts so it can be finished or aborted like a Git merge, keeps sparse checkouts and the `skip-worktree` / `assume-unchanged` bits intact, runs the missing commit, merge, checkout, sequencer, and `am` hooks, and honors more Git configuration (aliases, `merge.ff`, merge drivers, `export-ignore`, diff/ident/`safecrlf` conversion, ceiling directories).

### Fixed

- **Kinetic Virtual Lanes & Swarm (`crates/arks-kinetic/`, `crates/arks/`):**
  - Recorded a lane applied with conflicts on the lane, with unmerged index stages, `lane status` / `arks conflict list` reporting, a finish by `arks lane commit` (a merge onto `HEAD`, commit hooks included) or `arks conflict resolve --lane <lane> --ours|--theirs`, and an abort by `arks lane unapply` that keeps the lane's earlier edits; other lanes, `swarm integrate`, and `lane delete` wait for it (PR `#1111`; `#982`).
  - Refused `arks draft` and `arks amend` (CLI and MCP) while an applied lane holds work, instead of sweeping every lane's commits and leased edits into one anonymous commit (PR `#1109`; `#993`).
  - Dropped a staged entry that only holds old `HEAD` content under a path the lane committed, so a staged rename no longer reverts the lane's edit after `arks swarm integrate` (PR `#1107`; `#996`).
  - Kept lanes working after the branch moved on, warned about paths a lane cannot carry, and kept sparse checkouts sparse across lane operations (PR `#1046`, `#1045`, `#1048`; `#986`, `#987`, `#981`).
  - Serialised concurrent `swarm integrate` runs and refused an integration onto a branch checked out in another worktree (PR `#1055`, `#1050`; `#1018`, `#979`).
  - Refused `arks bookmark move` of the checked-out branch (PR `#1052`; `#996`).
  - Gave each new lane commit its own change id, committed hook-staged new files with the lane, and refused a lane commit of content reverted to `HEAD` (PR `#968`, `#967`, `#961`; `#952`, `#954`, `#950`).
  - Resolved `lane(<name>)` in `arks show`, `log`, `diff`, and `rev-parse` when Kinetic Mode is enabled; a ref or path of that literal name still wins (PR `#963`; `#953`).
- **Kinetic Undo, Workspaces & Sandboxes (`crates/arks-kinetic/`, `crates/arks/`):**
  - Kept uncommitted work and external Git work across `arks undo` / `redo`, listed undo operations, swept stale hook indexes, and explained an undo past a garbage collection (PR `#1033`, `#1025`, `#1041`; `#975`, `#976`, `#980`).
  - Kept uncommitted and lane work across `arks sandbox promote` (PR `#1053`; `#995`).
  - Made a workspace spawned from a sparse checkout follow its sparse patterns, as `git worktree add` does; refused `ws spawn` into a non-empty directory; ran commit hooks on `ws exec --commit`; and marked workspaces whose worktree is missing in `ws list` (PR `#1113`, `#1023`, `#1028`, `#962`; `#981`, `#984`, `#989`, `#951`).
  - Ignored a stale `REBASE_HEAD` in the modal guard, reported broken lane state in `arks doctor`, rejected undeclared arguments on five Kinetic verbs, documented `--preserve` as the linear integrate mode, and named a working command in the `push --onto` hint (PR `#1035`, `#1039`, `#1034`, `#1026`, `#1024`; `#1020`, `#998`, `#983`, `#985`, `#988`).
- **Classic Git Parity (`crates/arks/`, `crates/arks-index/`, `crates/arks-repo/`, `crates/arks-store/`):**
  - Kept edits to paths marked `skip-worktree` or `assume-unchanged` out of `status`, `diff`, `add`, `commit -a`, and `stash`, kept both bits across `reset`, and refused a `reset --hard` that would change such a path, as Git (PR `#1115`; `#1013`).
  - Kept a sparse checkout sparse across `stash`, `reset`, `merge`, `pull`, `cherry-pick`, `revert`, `rebase`, `am`, `checkout`, and `switch` (PR `#1105`; `#981`).
  - Kept unrelated uncommitted edits across `am`, `bisect` checkouts, and sequencer `--abort` / `--skip`; left no bisect state after a failed `bisect start`; restored `--autostash` and merged `stash apply` three-way (PR `#1066`, `#1062`, `#1102`, `#1060`, `#1084`; `#1000`, `#997`, `#1002`, `#1001`).
  - Refused `commit` while paths are unmerged, ended a merge on `reset`, kept `merge -m`, recreated conflicts, and fixed modify/delete merges (PR `#1064`, `#1100`; `#1003`).
  - Ran the missing commit, merge, checkout, sequencer, `am`, and dry-run push hooks (PR `#1082`, `#1094`; `#1004`).
  - Honored merge drivers, `export-ignore`, diff and ident conversion, `core.safecrlf`, and conversion on clone and `checkout-index` (PR `#1088`, `#1091`, `#1097`; `#1016`).
  - Expanded aliases, honored `merge.ff` and `GIT_CEILING_DIRECTORIES`, and unstaged after a failed `commit -a` (PR `#1074`, `#1076`; `#1017`).
  - Expanded glob pathspecs and pathspec magic in `add`, pruned directories on an orphan `switch`, coloured short `status`, and implemented `reflog expire`, `delete`, and `exists` with reflog expiry in `gc` (PR `#1078`, `#1080`, `#1092`; `#1014`).
  - Kept submodule gitlinks intact across classic verbs, and refused checkout or deletion of a branch checked out in another worktree (PR `#1086`, `#1057`; `#1005`, `#1006`).
  - Took `add` and `config` locks before reading (PR `#1070`; `#1015`).
  - Trusted content over racy stat data in `diff-files` / `diff-index`, and detected renames from the merge base in `request-pull` (PR `#1068`, `#1098`; `#1007`).
  - Resolved `:/text`, `^{/text}`, `@{date}`, and partial refs; reset to the new base when a `rebase --onto` range is empty; wrote the binary section of `format-patch` for binary files; and re-scanned `objects/pack` after an object lookup miss (PR `#1021`, `#1010`, `#999`, `#992`; `#973`, `#974`, `#972`, `#957`).
- **Agent & MCP (`crates/arks/`):**
  - Refused undeclared tool arguments in `arks mcp serve` (PR `#1071`; `#994`).

### Changed

- Bumped the `cargo-minor-patch` dependency group (PR `#1120`).

## [2.2.3] - 2026-12-10

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override`): fixes the virtual-lane life cycle after a lane lands (base advancement, checkout-behind guard, `arks lane retire`, landed marker), keeps the user's staging across lane commits and integrations, stops `swarm integrate` from re-landing changes the target already holds, honors `GIT_INDEX_FILE` and `arks.history.trailer off`, and adds `lane(<name>)` / `lanes()` revisions.

### Added

- **Kinetic Virtual Lanes (`crates/arks-kinetic/`, `crates/arks-revset/`, `crates/arks/`):**
  - `arks lane retire <name>` removes a lane whose work is already in `HEAD`, by ancestry or by content after an upstream squash merge, and `arks lane status` / `arks sl` mark such lanes as landed (PR `#921`, `#933`; `#904`, `#929`).
  - `lane(<name>)` and `lanes()` name lane heads wherever a revset is accepted, such as `arks sl -r`, `arks revset`, and `arks ws spawn --from` (PR `#915`; `#906`).
  - `ARKS_TEST_FSYNC=0` skips `fsync` in durable Kinetic writes for test runs on storage where `fsync` is slow; default behavior is unchanged (PR `#946`; `#945`).

### Fixed

- **Kinetic Virtual Lanes & Swarm (`crates/arks-kinetic/`, `crates/arks/`):**
  - Advanced a lane's base onto its landed commits so `arks lane commit` no longer reports a conflict with a single lane, re-pointed lanes that an integration landed, and refused `arks lane commit` when the checkout moved behind a landed lane base instead of committing a revert (PR `#911`, `#918`; `#899`, `#902`).
  - Kept index entries the user staged with `git add`, `git add -p`, or `git rm --cached` across `arks lane commit`, `lane apply`, `lane unapply`, and `arks swarm integrate`, with a warning when an integration also changes a staged path (PR `#938`; `#907`).
  - Skipped changes the target already holds in `arks swarm integrate --linear` instead of landing duplicate empty commits, and deleted lanes re-pointed by the same integration under `--delete-lane` (PR `#918`; `#905`).
  - Committed the content a `pre-commit` hook re-stages during `arks lane commit`, and passed `GIT_DIR`, `GIT_WORK_TREE`, and `GIT_INDEX_FILE` to hooks without the Windows verbatim prefix (PR `#923`; `#900`).
  - Marked lane-owned new files that no longer exist, refused the resulting empty lane commit, and restored a deleted `refs/arks/lanes/<name>` in `arks lane repair` (PR `#937`; `#908`).
  - Accepted `off`, `false`, and `no` for `arks.history.trailer` so lane and integrated commits carry no `Arks-Change-Id` trailer (PR `#922`; `#901`).
  - Kept workspace-package links in `node_modules` under `arks ws spawn --share-cache` (PR `#910`; `#903`).
  - Removed the `invalid conflict expression:` prefix from `arks lane assign` refusals and printed `--json` errors once, on stdout (PR `#909`; `#898`).
- **Classic Git Parity (`crates/arks-repo/`, `crates/arks/`):**
  - Honored `GIT_INDEX_FILE` as the index file for every command (PR `#932`; `#928`).
  - Resolved the base of `<refname>@{<n>}` by the gitrevisions lookup order so `stash@{0}` works as a revision (PR `#931`; `#927`).

## [2.2.2] - 2026-12-10

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override`): hardens concurrent virtual-lane locking and lease takeover, `share-cache` symlink/checkout protection, `swarm integrate` dirty working-tree preservation, `ws remove` / `bookmark delete` / `op restore` safety, `lane assign` / `lane commit` / `split` / `history reword` / `compose` ergonomics, MCP read-only tool filtering, Git revision syntax across Kinetic commands, classic `status`/`show`/submodule parity, `--json` error consistency, and safe pipe handling without aborting hook stdin writes.

### Fixed

- **Kinetic Virtual Lanes, Swarm, Workspaces & Recovery (`crates/arks-kinetic/`, `crates/arks/`):**
  - Scoped OS-level lane locks per lane/repo so long `pre-commit` hooks do not block disjoint lanes or status queries, added crashed-holder lock recovery, isolated parallel disjoint lane commits across separate worktrees, hardened `--share-cache` against symlinks and main-checkout directory clobbering, and kept `HEAD` attached by default in `arks sandbox promote` with `--detach` opt-out (PR `#874`, `#881`; `#851`, `#852`, `#855`).
  - Guarded `arks swarm integrate` against uncommitted/untracked working-tree collisions and switched worktree materialization to diff-based updates so unrelated dirty files stay intact, added `--force`/`-f` dirty/untracked guards to `arks ws remove` and `not_found` errors to `arks ws exec --delete`, protected checked-out branches in `arks bookmark delete`/`move`/`rename`, and reconciled lanes, `refs/arks/lanes/*`, and `IntentLeaseStore` state during `arks op restore` / `undo` (PR `#889`; `#859`, `#868`, `#869`, `#870`).
  - Added cross-lane and active-lease guards plus hunk-assignment safety to `arks lane assign`, added repeatable `-m`, `-F`/`--file`, `--author`, `--allow-empty-message`, and `GIT_AUTHOR_*`/`GIT_COMMITTER_*` parity to `arks lane commit` and `swarm integrate`, validated non-matching paths in `arks split`, rejected empty messages in `arks history reword`, added `--` separators across Kinetic commands, warned when `arks compose` detaches `HEAD`, and resolved Git revision syntax (`HEAD~1`, `HEAD^`, `HEAD@{0}`) across Kinetic commands (PR `#884`, `#890`; `#860`, `#862`, `#871`, `#877`, `#879`).
- **Leases, MCP, Classic Parity, Hooks & Pipe Handling (`crates/arks-lease/`, `crates/arks/`):**
  - Transferred target hunks cleanly on lease takeover and fenced expired holders even when `require_lease` is off, rejected `--ttl 0` and standardized `--ttl` across `lease acquire`/`grant`, clarified requester vs holder in `NotHeld` and non-holder `renew` errors, enforced durable resource ID validation and cross-store intent-lease checks in `lease grant`, and unified `lease inspect` / `lease list` flag handling (PR `#881`, `#885`; `#857`, `#864`, `#872`, `#878`).
  - Filtered write tools from `tools/list` and added read-only lane tools in `arks mcp --read-only`, aligned submodule `diff`/`status`/`merge`/`describe` parity and prevented pushing/enabling internal Kinetic refs cleanly, C-quoted special paths in `status --short`/`--porcelain`, removed the leading blank line in `show --name-only --format=`, standardized `--json` error codes and `status --json` stdout purity, rejected unknown flags strictly across `kinetic enable`/`--version`/list commands, bumped the Gemini CLI hook timeout to `5000 ms`, and preserved clean exit on closed stdout pipes without restoring `SIGPIPE = SIG_DFL` globally over hook stdin writes (PR `#866`, `#867`, `#883`, `#884`, `#892`; `#853`, `#854`, `#856`, `#858`, `#861`, `#862`, `#863`, `#865`, `#880`).

## [2.2.1] - 2026-12-10

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override`): hardens Kinetic virtual-lane isolation, policy enforcement, classic `git` parity, monorepo/submodule scalability, `sandbox fork`/`eval`, and runtime-neutral plugin distribution across all adoption fixes landed since `v2.2.0`.

### Fixed

- **Kinetic Lanes, Leases, Swarm & Compaction (`crates/arks-kinetic/`, `crates/arks/`):**
  - Scoped applied virtual lanes and hunk ownership per worktree, serialized concurrent lane commits, added `arks lane repair` and `arks lane delete [--force]`, pruned orphan snapshots/compacted held-lease journals in `arks gc`/`arks maintenance run`, pinned active lane/lease keep-refs, and prevented nested linked worktrees from being swallowed during lane detection or commits (PR `#811`, `#825`, `#838`, `#842`; `#794`, `#801`, `#806`, `#834`).
  - Added submodule gitlink support in lanes and `ws spawn --submodules`, honored `.gitattributes` EOL/`clean` filters and `commit.gpgsign` in `lane commit` and `swarm integrate`, enforced `[kinetic] require_lease` epoch fencing + `arks lease renew`, returned exit code `3` on unlanded `swarm integrate` conflicts and rejected unknown `--lane` leases, and preserved `HEAD` and working tree on non-checked-out `swarm integrate --onto` (PR `#815`, `#827`, `#829`, `#831`, `#840`; `#797`, `#802`, `#803`, `#804`, `#805`).
  - Added `arks sandbox fork --profile/--dir/--share-cache/--overlay-ignored` and bounded `sandbox eval` log persistence (`--log`, `log_ref`, `--json` output fields, safe symlink unlink) (PR `#844`; `#832`).
- **Policy Enforcement, Hooks, Performance & Classic Parity (`crates/arks-config/`, `crates/arks-kinetic/`, `crates/arks/`):**
  - Completed `[kinetic.main_checkout]` / `[kinetic.workspace]` policy scopes, `forbid_discard`/`forbid_stage_all`/`forbid_no_verify` guards, audited `ARKS_POLICY_OVERRIDE`, `arks land`, `draft_in_main_checkout`, and `trunk.attach_head`, plus unified `head-move` and Kinetic lifecycle `config`/`reflog` effects (PR `#788`, `#791`, `#793`; `#786`, `#787`, `#789`).
  - Executed commit hooks in `lane commit` and `swarm integrate`, serialized process-local `index.lock` retries, rejected unknown flags in `undo` and `kinetic` subcommands, aligned `status`/`diff`/`log` classic parity, and accelerated monorepo lane scans, initial `sl`, and `ws spawn` (`#795`, `#796`, `#798`, `#807`, `#809`, `#813`, `#817`, `#819`, `#821`).
- **Runtime-Neutral Plugin & Binary Neutrality (`plugin.json`, `.claude-plugin/`, `contrib/runtime-hooks/`, `crates/arks-agent/`):**
  - Shipped runtime-neutral default plugin surfaces only (read-only MCP server, `.agents/skills`, opt-in `rules/AGENTS.md`), relocated optional per-runtime hooks into `contrib/runtime-hooks/` with Gemini `BeforeTool`/`AfterTool` support and rewriting disabled by default everywhere, replaced `.claude/worktrees` example with `.worktrees`, and removed hardcoded stale cloud model defaults from `arks-agent` (PR `#823`, `#846`; `#808`, `#835`, `#836`).

## [2.2.0] - 2026-12-09

`2.x` GA minor feature release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override` to land verified adoption hardening, policy-enforcing multi-CLI hooks, glibc musl fallback, and Kinetic virtual-lane / swarm / workspace ergonomics): introduces `.arks/policy.toml` command-effect gating and cross-CLI hook wiring, hardens immutable snapshot protection and concurrent virtual-lane ref pinning / clean-index separation, adds `arks swarm integrate` linear replay and bookmark lifecycle options (`--linear`, `-m`, `--message-from`, `--delete-bookmarks`, valid blank-line `Arks-Change-Id` trailers), supports nested git-ignored `arks ws spawn --dir` and `workspace.root` config, and improves `scripts/install.sh` Linux glibc compatibility.

### Added

- **Command Effects, `.arks/policy.toml` Enforcement & Multi-CLI Hooks (`crates/arks-config/`, `crates/arks/`, `hooks/`):**
  - Added `--effects` introspection and machine-readable command effects in `arks help --json` (`arks explain-effects`), repository `.arks/policy.toml` (`[kinetic] require_lease`, `[trunk] integrate`, `[workspace] root`, hook rules), and cross-CLI `PreToolUse` / `PostToolUse` hook manifests (PR `#772`, `#762`, `#763`, `#764`).
- **Kinetic Swarm Integration & Bookmark Lifecycle (`crates/arks/src/cmd/kinetic/swarm.rs`, `crates/arks-kinetic/`):**
  - Added `--linear`/`--preserve`, `--squash`, `-m`/`--message`, `--message-from <rev>`, `.arks/policy.toml` `[trunk] integrate = "linear"` support, default squash subject summaries, `"skipped"` reporting for already-ancestor revisions, automatic advancement of integrated non-target local bookmarks inside the same `K-Journal` op (`updated_bookmarks`), and `--delete-bookmarks` cleanup (`deleted_bookmarks`) (PR `#778`, `#771`).
- **Workspace Placement & Installer Compatibility (`crates/arks/src/cmd/kinetic/`, `scripts/install.sh`):**
  - Resolved default `arks ws spawn` placement via `workspace.root` / `arks.workspace.root` Git config and `.arks/policy.toml` `[workspace] root` before sibling `.arks-workspaces`, allowed git-ignored tracked-empty `--dir` inside the main worktree, and explicitly documented linked worktree registration on `--cow` / `--physical` (PR `#778`, `#773`).
  - Added host glibc floor detection against release `manifest.json` `min_glibc` (`2.39` default, `ARKS_MIN_GLIBC` / `ARKS_LIBC` overrides) in `scripts/install.sh` with automatic `*-unknown-linux-musl` fallback (PR `#776`, `#768`).

### Fixed

- **Immutable Snapshot Guard, Concurrent Lanes & Hook Paths (`crates/arks-kinetic/`, `crates/arks/`):**
  - Prevented `snapshot_working_copy` from amending commits not in `Visibility::Draft` or reachable from `refs/remotes/*` / `refs/tags/*`, and pre-validated HTTP remote push-rebase support before snapshotting in `arks push --onto` / `arks lane push --onto` (PR `#778`, `#769`).
  - Pinned committed lane heads under `refs/arks/lanes/<name>` (+ GC keep-ref), synced `.git/index` to `HEAD` so unintegrated lane edits do not remain staged, restricted branch bookmark advancement on `lane commit` to `--amend`, added `[kinetic] require_lease` / `arks.lane.requireLease` gating plus stderr warnings on ambient `ARKS_LANE` unleased claims, and fixed `upsert_change_id_trailer` blank-line separation for `git interpret-trailers --parse` (PR `#778`, `#770`, `#771`).
  - Made `arks ws remove <id>` fail closed with `CliError::NotFound` (`not_found`) on unknown workspace IDs and fixed `core.hooksPath` / `$GIT_COMMON_DIR` path resolution across client hook wrappers (PR `#778`, `#773`, `#765`, `#760`).

## [2.1.0] - 2026-12-09

`2.x` GA minor feature release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `cve-security` and `owner-override` with Linux Docker clean-room VL5 receipt): introduces single-directory Kinetic Virtual Lanes (`arks lane`), `ChangeUid`-tracked `arks bookmark` with bidirectional `refs/heads/*` sync, unified `worktree`/`ws` K-Journal registration and `sl`/`ui` display, opt-in `--share-cache` CoW workspace acceleration, `2.2.0` 5-CLI Agentic Skills and plugin manifests, and the `RUSTSEC-2026-0649` `serde_json` security fix.

### Added

- **Single-Path Kinetic Virtual Lanes (`arks lane`, `crates/arks-kinetic/`, `crates/arks-lease/`, `crates/arks/`):**
  - Added `arks lane <create|list|status|apply|unapply|assign|commit|absorb|push> [--json]` with atomic `.git/arks/kinetic/lanes/<lane>.json` manifests, Myers hunk decomposition, algebraic composite working-tree projection, independent single-lane commits preserving sibling edits, `ARKS_LANE=<name>` and `arks lease acquire --lane <name>` auto-attribution, fail-closed overlap guards / `arks conflict` manifests, and full `K-Journal` / `arks undo` reversibility (PR `#754`).
- **First-Class `arks bookmark` & Unified `worktree` / `ws` (`crates/arks-kinetic/`, `crates/arks/`):**
  - Added `arks bookmark <create|move|rename|delete|track|untrack|list> [--json]` tracking `ChangeUid` evolution across `amend`, `absorb`, `split`, `fold`, `stack sync`, and `lane commit` with bidirectional `refs/heads/<name>` sync and `RefState::Conflicted` divergence recovery (PR `#754`).
  - Unified `arks worktree add|remove|prune` with `WorkspaceRecord` / `WorkspaceView` registration when Kinetic mode is active (strict zero-sidecar no-op when disabled), and unified `arks sl` and `arks ui` concurrency reporting (PR `#754`).
- **Opt-In CoW Shared Build Cache & `2.2.0` Agentic Skills Bundle (`skills/`, `crates/arks-agent/`, `docs/`):**
  - Added `--share-cache` to `arks ws spawn --cow --profile <name>` with strict path-traversal and symlink-escape containment (Windows ProjFS VFS remains deferred to a follow-up track) (PR `#754`).
  - Updated `parallel-lane`, `stacked-pr`, `kinetic-flow`, and `kinetic-workspaces` skills, `rules/AGENTS.md`, cross-CLI `agents/arks-kinetic-operator.md`, all 7 plugin manifests (`2.2.0`), `crates/arks-agent/src/skills.rs`, and user docs (`docs/agent-skills.md`, `docs/kinetic.md`, `docs/kinetic-workspaces.md`) (PR `#754`, `#755`).
- **VL5 Clean-Room Receipt (`.spec/evidence/20261208213534-v210-vl5-kinetic-lanes/receipt.json`):**
  - Verified `244/244` tests, live Linux `arks` binary end-to-end smoke, `git fsck --full --strict`, and `0` `G40` violations inside `arks-verify-m1:0.1.0` (`git version 2.47.3`) (PR `#756`).

### Security & Fixed

- **Dependency Security & Compatibility (`Cargo.lock`, `crates/`):**
  - Bumped `serde_json` to `1.0.157` (`RUSTSEC-2026-0649`, PR `#738`), updated `rustls` and `ring` `default_provider` compatibility (PR `#743`, `#746`), added `arks hub` `pr merge` / `repo create|edit` leaf `--help` (PR `#736`), and standardized cross-CLI YAML frontmatter on `agents/arks-kinetic-operator.md` (PR `#752`).

## [2.0.2] - 2026-12-04

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override` to close Actions CLI dogfooding gaps and add opt-in gap telemetry): decodes ZIP log archives in `arks run view --log` / `--log-failed`, documents all Actions command leaves in `arks hub --help`, exposes `jobs` in `arks run view --json`, adds organization visibility controls to `arks secret set` / `arks variable set`, and introduces fail-open `ARKS_GAP_LOG=1` JSONL error capture.

### Added

- **Opt-In Native Command-Gap Error Capture (`crates/arks/`):**
  - Added fail-open `ARKS_GAP_LOG=1` error observation logging to `~/.local/state/arks/command-gaps.jsonl` with credential scrubbing so unsupported subcommand/flag invocations are captured without impacting normal CLI runs (PR `#726`).

### Fixed

- **Actions Run Logs & Job JSON Inspection (`crates/arks/src/cmd/hub.rs`, `crates/arks-hub/`):**
  - Decoded GitHub Actions Central Directory ZIP log archives natively and implemented job filtering for `arks run view --log` and `--log-failed` (PR `#712`).
  - Added `jobs` step/job payload support to `arks run view --json` for full workflow diagnostics parity (PR `#723`).
- **Hub Help Discoverability & Org Secret/Variable Visibility (`crates/arks/src/cmd/hub.rs`, `crates/arks-hub/`):**
  - Documented Actions command leaves (`workflow`, `run`, `cache`, `variable`, `secret`) in `arks hub --help` (PR `#717`).
  - Added `--org`, `--visibility`, and `--repos` flags to `arks secret set` and `arks variable set` for organization-scoped management (PR `#723`).

## [2.0.1] - 2026-12-04

`2.x` GA maintenance patch release (`21` workspace crates / `20` default members + opt-in `arks-vfs`, Rust `1.89` MSRV; expedited under `owner-override` following full Windows/GitHub CI deep verification): expands the built-in AI agent skills surface and fixes Windows mode/rename handling, Git-grammar config routing, Kinetic workspace traversal guards, three-way rename+modify merges, `arks serve --root` forge wiring, `stash branch`, and `fast-import`.

### Added

- **Expanded Built-In Agent Skills & Embedded Plugin (`crates/arks/src/cmd/agent/`, embedded plugin):**
  - Expanded built-in `arks agent skills` from 4 to 8 skills across Core v1 and Kinetic v2 with `--line v1|v2` filtering, offline installation, and synced `arks` plugin assets (PR `#681`).

### Fixed

- **Windows Core Parity, File Modes & Local Bundle Clone (`crates/arks/src/cmd/`):**
  - Preserved tracked `100755` executable mode across `add`, `add -p`, `update-index --refresh`, and `commit -am` when `core.filemode=false` (PR `#683`).
  - Enabled Windows case-only `arks mv Foo.txt foo.txt` staging updates and unpacked local `.bundle` files cleanly in `arks clone` (PR `#693`).
- **Three-Way Merge, Config Routing & Stash Branch (`crates/arks/src/cmd/`):**
  - Auto-merged rename+modify changes cleanly in the three-way merge engine instead of falsely aborting or dropping paths (PR `#694`).
  - Routed Git-grammar `arks config` invocations cleanly without emitting overlap banners or polluting stdout (PR `#684`).
  - Allowed `stash apply` / `stash branch` to proceed cleanly when index and worktree match the exact `stash push --keep-index` state (PR `#697`).
- **Byte-Exact `fast-import` With Nested Trees & Refs (`crates/arks/src/cmd/matrix_rest.rs`):**
  - Replaced line-based stream scanning with a byte-exact `FastImportReader` (`data <n>` and delimited data blocks), recursive nested tree writes, and real branch/tag ref updates so `arks fast-export --all | arks fast-import` round-trips cleanly with zero dangling objects (PR `#703`).
- **Kinetic Revsets, Security Guards & Serve Forge Root (`crates/arks-revset/`, `crates/arks-kinetic/`, `crates/arks/src/cmd/server/`):**
  - Added the `draft()` revset predicate as an alias for `mutable()` (PR `#685`).
  - Rejected mixed-case `.git` and Windows 8.3 short-name `git~1` path segments in Kinetic in-memory workspaces (PR `#692`).
  - Wired explicit `--root` through to `forge_git_root` in `arks serve` so hosted multi-repo endpoints and `arks pr diff` share bare Git state (PR `#697`).

## [2.0.0] - 2026-12-03

First major general-availability release of `arks` (`2.x` line; `1.x` continues as a feature-frozen LTS maintenance line on `v1.0` with side-by-side `arks@1` / `arks1` installation support).

### Added

- **Opt-In Kinetic Mode (`arks kinetic enable`):**
  - Dual-plane local engine isolating immutable commit envelopes (`ChangeUid`), algebraic conflict manifests (`K-Merge`), lock-free MVCC operation journal (`K-Journal`), binary/mmap segmented interval DAG index (`K-DAG`), Merkle `dirstate-v2` with parallel cache-miss hashing, 2-hex sidecar sharding, and signed verification attestations under `$GIT_COMMON_DIR/arks/kinetic/` while keeping `.git/objects/` and `.git/refs/` 100% `git fsck --full --strict` pure (`0` synthetic conflict trees).
  - Adaptive Two-Tier Hybrid CLI (`arks kinetic <subcmd>` plus Tier 1 shortcuts `sl`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `undo`, `redo`, `op`, `conflict`, `revset`, `stack`, `history`, `ui`, `workspace`/`ws`, `sandbox`, `swarm`, unified `lease`, `arks help --json`) strictly isolated from `ARKS_PERSONALITY=git` and `ARKS_PERSONALITY=gh`.
  - Tiered multi-agent workspaces (`--colocate` linked Git worktrees, Tier 1A in-memory overlay, Tier 1B default-build CoW/reflink on Linux `FICLONE` / macOS `clonefile` / Windows ReFS + `.arks/profiles/*.toml` sparse cones, opt-in `--features vfs` virtual filesystem / loopback NFSv3 / native OS watchers / `arks fsmonitor--daemon` IPC), speculative `arks sandbox` evaluation + `arks swarm integrate`, interactive terminal TUI (`split -i`, `fold -i`, `undo -i`), and `arks push --onto` atomic push-rebase.
- **Zero-Coercion Bidirectional Git Interoperability & Portable History:**
  - Lossless off-ramp and re-entry via `arks kinetic disable [--branch <name> | --detach] [--purge] [--json]`, colocated `.git/HEAD` + `.git/index` atomic sync, read-only `arks sl` default, fail-closed modal Git state guards (`MERGE_HEAD`/unmerged stages), `core.autocrlf` / `core.filemode` / submodule `160000` / `.gitignore` / hook / `commit.gpgsign` / trailer opt-out (`arks.history.trailer = never`) compliance, and plain external Git remote / GitHub / GitLab stacked PR compatibility.
  - Canonical semantic layout under `$GIT_COMMON_DIR/arks/` (`kinetic/`, `leases/`, `forge/`, `locks/ref-gate.lock`, `sync/`, `state/`) with automatic `v1.x` legacy read fallback, 100% `<worktree>/.arks/` → `<worktree>/.github/` lookup precedence, pure-Rust `git-notes(1)` portable history (`refs/notes/arks/meta` with `notes.rewriteRef` registration and `arks history <export|import|sync|status|reword>`), and `Arks-Change-Id` + `git-patch-id` survival across `git rebase`, `git commit --amend`, and Squash & Merge.
- **Monorepo Git Core Scale & Modern Wire Protocols:**
  - Streaming `PackWriter`, `--name-hash-version=2`, `.bitmap` / `MIDX`, `SDIR` index v4, and SHA-256 repository scale improvements.
  - Complete Git Wire Protocol v2 (`filter`, `shallow`, `packfile-uris`, `ref-in-want`, `object-info`, `server-option`, deltified `fetch_v2`, opt-in `arks-kinetic-v1` capability), HTTP/2 + unified IPv6 `[::1]`, pure-Rust Post-Quantum SSH (`mlkem768x25519-sha256`, OpenSSH `aes256-gcm`, SSH CA certificates, FIDO2 `sk-ssh-*` key parsing/verification, session rekeying, bidirectional window flow control, `git-lfs-authenticate`, native `ssh-agent`), `arks backfill`, and `extensions.compatObjectFormat` foundation.
- **AI Agent Native Platform:**
  - Built-in MCP server (`arks mcp serve [--stdio | --http <addr>]`) with JSON-RPC 2.0 tool/resource dispatch, repository path confinement, read-only vs write policies, and bearer-token auth for off-loopback binds.
  - Syntax/AST-aware semantic `K-Merge` (`tree-sitter` permissive grammars) with deterministic algebraic fallback and Semantic Intent Graph symbol-level leases (`$GIT_COMMON_DIR/arks/leases/intent.json`).
  - Modular `arks-agent` supporting Anthropic, Google Gemini, xAI, and OpenAI-compatible wire protocols plus offline-ready agent skills (`arks agent skills install --offline`).
- **Enterprise Self-Hosted Forge (`arks serve`):**
  - Embedded SQLite (`WAL`) unified storage with automatic lossless JSON migration and envelope-encrypted `action_secrets`, streaming Git LFS + optional S3 SigV4 presigned URLs, incremental trigram inverted code search, CI/Actions DAG (`needs:`, `strategy.matrix`, artifacts/cache, pull runners, OIDC JWT), speculative Merge Queue, and real GitHub GraphQL / GitLab `api/v4` `arks stack` / `arks sl --live` drivers.
  - Enterprise identity (OIDC SSO, SAML 2.0, WebAuthn Passkeys, hierarchical Org/Team RBAC) and zero-Node CSP-strict Web UI (SSE live streams, HTML5 Canvas `/graph`, 3-way interactive conflict resolver, pure-Rust ISO/IEC 18004 QR SVG for TOTP 2FA, and 21+ `/api/v1/kinetic/*` endpoints).
- **Cryptographically Verified Self-Updater (`arks update`):**
  - `arks`-only self-updater (`git` personality exits `1`) with embedded two-key Ed25519 release verifying keys (active CI key + offline standby rotation key), `in-toto` DSSE v1 `SHA256SUMS.dsse.json` verification, constant-time SHA-256 checks, automatic Linux glibc-to-musl fallback, atomic swap with post-install `--version` probe and automatic rollback, and Windows `.zip` + stale `.bak` cleanup.

### Security & Integrity

- Signed `in-toto` DSSE / SLSA Provenance v1.0 attestations enforced by `arks serve` branch/merge rulesets (`require_signed_attestation`) and Ed25519 hash-chained `audit.jsonl` verified via `arks serve audit-verify`.
- Built-in streaming secret scanning & push protection on local `draft`/`commit` and server `receive-pack` with bounded memory and audited bypass controls.
- Unified `RefUpdateGate` (`$GIT_COMMON_DIR/arks/locks/ref-gate.lock` with dead-PID lockfile reclamation), atomic `arks-refs` `.lock`-first CAS, complete `refs/arks/*` wire confidentiality, DNS-rebinding-safe Webhook SSRF resolver, strict CSRF/Origin checks, `deny.toml` permissive license enforcement (zero copyleft, zero external Git/GitHub CLI spawns), 8 continuous fuzzing targets, Miri UB checks, Kani formal proofs, and `0/151` live OSV.dev CVEs.

### Compatibility & Packaging

- Preserves 100% `v1.x` drop-in stock-Git parity (including `bundle` shallow boundary handling, racy-git `index_mtime` checks, and Windows `diff --stat` / CRLF parity) with zero regressions verified in Docker clean-room against stock `git 2.47.3` and `OpenSSH 10.0p2`.
- Ships across 8 universal targets (`x86_64`/`aarch64` Linux gnu & static musl, macOS arm64 & x64, Windows x64 & arm64) on GitHub Releases (`manifest.json` + `SHA256SUMS.dsse.json` + CycloneDX 1.5 SBOM + attestations), `crates.io` (21 crates), `PyPI` (`arks-cli`, 8 wheels), `npm` (`@modootoday/arks` + 8 platform packages), `RubyGems` (`arks`, 8 platform gems incl. `arm64-mingw-ucrt`), GHCR multi-arch container, Homebrew (`arks` + `arks@1`), Scoop (`arks` + `arks1`), Nix Flake, and AUR/Deb/RPM/Helm/WinGet templates.

## [1.3.16] - 2026-12-09

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89` MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override`): bumps `rustls` to `0.23.48`, quotes Core skill YAML descriptions, resolves `core.hooksPath` and Git common dir paths cleanly across client hook managers, and adds automatic musl fallback in `scripts/install.sh` when host glibc is below the release floor.

### Fixed

- **Security & Dependency Hardening (`Cargo.toml`, `Cargo.lock`):**
  - Updated `rustls` to `0.23.48` on the `v1.0` maintenance line (PR `#747`, backport of `#732`).
- **Installer glibc Floor & Client Hook Path Resolution (`scripts/install.sh`, `crates/arks/`):**
  - Detected host glibc version against release `manifest.json` `min_glibc` (`2.39` default, `ARKS_MIN_GLIBC` / `ARKS_LIBC` overrides) and automatically fell back to `*-unknown-linux-musl` when needed (PR `#777`, backport of `#768`).
  - Resolved `core.hooksPath` and `$GIT_COMMON_DIR` cleanly across `arks` client hook wrappers (PR `#766`, backport of `#760`).
  - Properly quoted YAML descriptions in bundled Core skills (PR `#750`).

## [1.3.15] - 2026-12-04

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89` MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override` to port verified GitHub Actions forge CLI fixes from `v2.0.2`): decodes ZIP log archives in `arks run view --log` / `--log-failed`, documents all Actions command leaves in `arks hub --help`, exposes `jobs` in `arks run view --json`, and adds organization visibility controls to `arks secret set` / `arks variable set`.

### Fixed

- **Actions Run Logs & Job JSON Inspection (`crates/arks/src/cmd/hub.rs`, `crates/arks-hub/`):**
  - Decoded GitHub Actions Central Directory ZIP log archives natively and implemented job filtering for `arks run view --log` and `--log-failed` (PR `#714`, backport of `#712`).
  - Added `jobs` step/job payload support to `arks run view --json` for full workflow diagnostics parity (PR `#725`, backport of `#723`).
- **Hub Help Discoverability & Org Secret/Variable Visibility (`crates/arks/src/cmd/hub.rs`, `crates/arks-hub/`):**
  - Documented Actions command leaves (`workflow`, `run`, `cache`, `variable`, `secret`) in `arks hub --help` (PR `#719`, backport of `#717`).
  - Added `--org`, `--visibility`, and `--repos` flags to `arks secret set` and `arks variable set` for organization-scoped management (PR `#725`, backport of `#723`).

## [1.3.14] - 2026-12-04

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89` MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override` to port verified core, Windows parity, serve, and plumbing fixes from `v2.0.1`): preserves executable `100755` modes under `core.filemode=false`, cleans Git-grammar `arks config` routing, enables Windows case-only `arks mv` and local bundle clones, auto-merges rename+modify changes, links `arks serve --root` to `forge_git_root`, allows `stash branch` matching `--keep-index`, and delivers byte-exact `arks fast-import` with nested trees and ref updates.

### Fixed

- **Windows Core Parity, File Modes & Local Bundle Clone (`crates/arks/src/cmd/`):**
  - Preserved tracked `100755` executable mode across `add`, `add -p`, `update-index --refresh`, and `commit -am` when `core.filemode=false` (PR `#690`, backport of `#683`).
  - Enabled Windows case-only `arks mv Foo.txt foo.txt` staging updates and unpacked local `.bundle` files cleanly in `arks clone` (PR `#696`, backport of `#693`).
- **Three-Way Merge, Config Routing, Stash & Serve Root (`crates/arks/src/cmd/`):**
  - Auto-merged rename+modify changes cleanly in the three-way merge engine (PR `#699`, backport of `#694`).
  - Routed Git-grammar `arks config` invocations without overlap banners (PR `#689`, backport of `#684`).
  - Linked `arks serve --root` fallback to `forge_git_root` and allowed `stash branch` when matching `--keep-index` (PR `#702`, backport of `#697`).
- **Byte-Exact `fast-import` With Nested Trees & Refs (`crates/arks/src/cmd/matrix_rest.rs`):**
  - Replaced line-based stream scanning with a byte-exact `FastImportReader` (`data <n>` and delimited data blocks), recursive nested tree writes, and real branch/tag ref updates so `arks fast-export --all | arks fast-import` round-trips cleanly with zero dangling objects (PR `#705`, backport of `#703`).

## [1.3.13] - 2026-12-03

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89`
MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override` to ship critical
forge-CLI parity and binary download fixes): fixes `arks release download` HTTPS binary asset
streaming (replacing JSON-only HTTPS exchange), restores `arks repo view --help` / `arks release
view --help`, bare `--json` field discovery, and universal `[HOST/]OWNER/REPO` host routing across
all forge leaves, fixes `arks issue list` PR filtering, `arks issue view --json url`, and
`arks release list --json isLatest`, retries `EINTR` in `arks-server` body reads, and protects
`v2+` latest release channels when cutting superseded `v1.x` LTS tags.

### Fixed

- **Binary-Safe HTTPS Release Asset Downloads & Uploads (`crates/arks-hub/src/http_min.rs`):**
  - Replaced the JSON-only HTTPS helper inside `http_exchange_bytes` with binary-safe `http_exchange_https_bytes` honoring `Accept` and `Content-Type` headers (up to `128 MiB`), fixing `arks release download` saving GitHub JSON asset metadata instead of raw asset bytes (PR `#670`).
- **Forge `repo view` / `release view` Help, Bare `--json`, and Host-Aware Routing (`crates/arks/src/factory/registry.rs`, `crates/arks-hub/src/{lib.rs,leaves/{common.rs,mod.rs,repo.rs,release.rs}}`):**
  - Delegated nested `arks repo <forge-subcmd> --help` (and `gh` personality `repo --help`) to `arks-hub` instead of swallowing it with the 1-line overlap summary, and added subcommand-specific `VIEW_HELP` for `repo view` and `release view` documenting `--json`, `--jq`, `--template`, `-R/--repo`, and JSON fields (PR `#664`).
  - Allowed bare `--json` (without a value or before another flag) in `Args::parse` so `Export::parse` prints the `gh`-compatible available JSON field list instead of failing with `flag needs an argument: --json` (PR `#664`).
  - Preserved explicit `[HOST/]OWNER/REPO` and URL host overrides across `parse_slug_with_host`, `Ctx::repo_with_ctx`, and `leaves::dispatch` for all forge subcommands, and defaulted `api_base()` to `https://api.github.com` when `GH_TOKEN`/`GITHUB_TOKEN` is set without `ARKS_HUB_API` or local hub token env vars (PR `#664`, PR `#670`).
- **GitHub Issue List/URL & Release `isLatest` Parity (`crates/arks-hub/src/leaves/{issue.rs,release.rs}`):**
  - Excluded pull request entries (`pull_request` key) from `arks issue list`, resolved `issue::gh_row` URLs via `html_url` / `repository_url` / `default_repo` instead of emitting `///issues/<n>`, and synthesized deterministic boolean `isLatest` in `arks release list` when GitHub REST omits `is_latest` (PR `#670`).
- **Server `EINTR` Resilience & Multi-Line LTS Channel Guard (`crates/arks-server/src/serve.rs`, `.github/workflows/release.yml`):**
  - Retried `std::io::ErrorKind::Interrupted` (`EINTR`) in `read_http_body_with_deadline` (PR `#670`).
  - Protected `v2+` `latest` release channels from being overwritten when cutting superseded `v1.x` LTS maintenance tags (PR `#662`).

## [1.3.12] - 2026-12-03

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89`
MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override` to ship adversarial
security hardening and worktree/stash/forge-CLI fixes): hardens worktree checkout, switch,
reset, stash, merge, and replay against symlink-ancestor escapes and mode loss; detects mode-only
`chmod` changes on aged files and honors `core.filemode=false` / `core.symlinks=false` in
`arks stash`; paginates GitHub `/check-runs` past 100 entries and blocks slug traversal and HTTP
CRLF/NUL injection in `arks-hub`; and strengthens `fsck` shallow graft checks, same-second
racy-git stat validation, `diff` typechange / `status -vv` CRLF handling, and per-server HTTP
request isolation.

### Security

- **Worktree Symlink-Escape & Path-Traversal Defense (`crates/arks-remote/src/checkout.rs`, `crates/arks/src/cmd/{switch_tree.rs,stash.rs,replay.rs,merge_engine.rs,working_tree.rs}`):**
  - Rejected same-tree case-insensitive symlink/directory prefix collisions, backslash/NUL/`.git` path components, and writes traversing existing symlink ancestors across checkout, switch, reset, stash, merge, and replay (PR `#647`).
  - Removed deleted paths before materializing new writes so replaced symlinks are unlinked first, and prevented `arks reset --hard`/`--keep`/`--merge` from moving `HEAD` when checkout refuses (PR `#647`).
- **Forge HTTP Injection & Slug-Traversal Hardening (`crates/arks-hub/src/http_min.rs`, `crates/arks-hub/src/leaves/{common.rs,pr.rs,pr_checks.rs}`):**
  - Enforced strict `[A-Za-z0-9._-]` owner/repo slug validation (blocking `.`, `..`, query/fragment, whitespace, and control bytes), percent-encoded `/` ref segments in `delete_head` and `base.ref` ruleset lookups, and rejected CRLF/NUL in HTTP method, path, headers, and bearer tokens plus whitespace in loopback request paths without echoing credentials (PR `#648`).

### Fixed

- **Symlink & Executable Mode Fidelity Across Worktree Operations (`crates/arks/src/cmd/{stash.rs,replay.rs,switch_tree.rs,merge_engine.rs,working_tree.rs}`, `crates/arks-remote/src/checkout.rs`):**
  - Preserved `120000` directory/file/dangling symlinks and `100755`/`100644` executable modes across `stash push`/`pop`, `am`, `replay`, `cherry-pick`, `merge`, `revert`, `switch`, and `checkout`, resetting Unix permissions to `0o644` when downgrading `100755 -> 100644` (PR `#631`, PR `#637`, PR `#647`).
  - Checked file mode outside `index_stat_matches()` in `create_stash()` so mode-only `chmod +x/-x` on aged files is never missed, honored `core.filemode=false` and `core.symlinks=false` across `create_stash()`, `checkout_blob()`, and `worktree_differs()`, and forced re-hashing on `120000 -> 100644` symlink-to-file typechanges (PR `#655`).
- **Diff, `fsck`, Racy-Git, `merge-base`, and Server Hardening (`crates/arks/src/cmd/{diff_render.rs,shared.rs,revwalk.rs}`, `crates/arks-server/src/serve.rs`):**
  - Hardened `120000 -> 100644` typechange raw OID emission, `status -vv` CRLF normalization under `core.autocrlf=true`, shallow commit graft verification in `fsck`, same-second/skewed mtime racy-git rejection, and per-server HTTP connection cap isolation (PR `#642`).
  - Made `revwalk::merge_bases` honor shallow commit boundaries and break equal-timestamp criss-cross ties deterministically by OID hex (PR `#647`).
- **GitHub PR Check-Runs Pagination & Web URL Consistency (`crates/arks-hub/src/leaves/{pr.rs,pr_checks.rs}`):**
  - Paginated `GET /commits/{sha}/check-runs?per_page=100` across pages `1..=10` until `total_count` is reached or a short page is returned, modularized `pr_checks`, and used `pr_web_url` consistently in `pr edit` and `pr comment` (PR `#637`, PR `#648`).

## [1.3.11] - 2026-12-03

`1.x` GA maintenance patch release (`18` workspace crates / `17` default members, Rust `1.89`
MSRV, zero `v2.0` Kinetic infrastructure; expedited under `owner-override` to ship live dogfooding
and forge-CLI parity fixes): adds GitHub Actions `check-runs` support to `arks pr checks` and
`pr view --json statusCheckRollup`, fixes `pr create --label` / `html_url` / GraphQL auto-merge
and issue-scoped PR routes, eliminates the `O(N^3)` `revwalk::merge_bases` hang in
`rev-list --left-right --count A...B`, aligns Windows `arks diff` filemode/symlink/EOL/cwd parity,
and fixes OCI cosign digest signing in release CI.

### Fixed

- **GitHub Forge PR & Check-Run Parity (`crates/arks-hub/src/leaves/{common.rs,pr.rs,tests_gh.rs}`):**
  - Added `arks pr create --label`, prioritized `html_url` output, and wired `arks pr merge --auto` to GitHub GraphQL `enablePullRequestAutoMerge` (PR `#595`).
  - Added GitHub `/commits/{sha}/check-runs` polling to `arks pr checks` and `arks pr view --json statusCheckRollup` (`CheckRun` entries) and routed `pr edit`, `pr comment`, `pr close -c`, and `pr reopen -c` through `/issues/{number}/...` endpoints (PR `#624`).
- **Windows `arks diff` Parity (`crates/arks/src/cmd/{diff_cmd.rs,raw_diff.rs,working_tree.rs}`, `crates/arks/src/cmd/diffcore/{mod.rs,sources.rs}`):**
  - Aligned worktree filemode, symlink target normalization, EOL checkin, and relative `cwd` path handling across `arks diff` on Windows (PR `#604`, PR `#609`).
- **CI Release & Port-Conflict Automation (`.github/workflows/{release.yml,oci-sign.yml,close-port-conflicts.yml}`):**
  - Signed published GHCR multi-arch OCI container images by immutable digest with keyless `cosign` and fixed automated closure of resolved `port-conflict` issues (PR `#598`).

### Performance

- **Linear `revwalk::merge_bases` (`crates/arks/src/cmd/revwalk.rs`):**
  - Replaced the `O(N^3)` merge-base walk with an `O(V+E)` linear scan, eliminating hangs in `arks rev-list --left-right --count A...B` on deep commit histories (PR `#626`).

## [1.3.10] - 2026-12-03

`1.x` GA maintenance patch release (`18` workspace crates, zero `v2.0` Kinetic infrastructure):
bridges `arks` forge authentication with HTTPS `git-credential` in-process, syncs active host
tokens from `hub-hosts.json`, normalizes Windows symlink targets to POSIX slashes, hardens
`arks add` against `.git` / Windows dotgit components, and aligns workspace MSRV to Rust `1.89`.

### Fixed

- **In-Process Forge `git-credential` Bridge & `hub-hosts.json` Sync (`crates/arks-remote/src/credential.rs`, `crates/arks-hub/src/lib.rs`, `crates/arks-hub/src/leaves/misc.rs`):**
  - Resolved active host tokens from `hub-hosts.json` (normalizing `api.github.com` -> `github.com`) and added `/user` validation on login so `arks auth login -h github.com` carries through to forge commands (PR `#562`, `v1.0` PR `#565`).
  - Intercepted `!<gh|arks> auth git-credential` helpers in-process without spawning `git`/`gh`, added `CredentialSource::discover()` forge host-store fallback, and implemented `arks auth git-credential <get|store|erase>` so HTTPS `fetch`/`pull`/`push` and `gh`-aliased workflows work seamlessly (PR `#568`, `v1.0` PR `#571`).
- **Windows Symlink Status Normalization (`crates/arks/src/cmd/shared.rs`, `crates/arks/src/cmd/sparse_checkout.rs`):**
  - Normalized Windows `120000` symlink targets (`\` -> `/`, `\\?\` stripped) in `read_link_git_bytes` and symlink-reading call sites so unmodified symlinks no longer report false `M` in `arks status` (PR `#560`, `v1.0` PR `#586`).
- **Security Hardening (`crates/arks/src/cmd/add.rs`):**
  - Refused staging `.git` and Windows dotgit path components in `arks add` (PR `#576`, `v1.0` PR `#580`).

### Changed

- **MSRV Alignment (`Cargo.toml`, `.github/workflows/ci.yml`):**
  - Unified workspace `rust-version` and CI MSRV checks to Rust `1.89` (PR `#574`).

## [1.3.9] - 2026-12-02

`1.x` GA maintenance patch release (`18` workspace crates, zero `v2.0` Kinetic infrastructure):
adds `git-log(1)` `%(trailers[:options])` pretty-format expansion, scopes `arks agent skills install`
to the 4 canonical built-in skills with non-interactive `-y`, and records Cycle 7 Windows convergence receipts.

### Fixed

- **`arks log --format="%(trailers[:options])"` & `arks agent skills install` Scoping (`crates/arks/src/cmd/log_format.rs`, `crates/arks-agent/src/skills.rs`):**
  - Implemented `git-log(1)` `%(trailers[:options])` placeholder expansion (`key=`, `valueonly`, `keyonly`, `separator=` with `%xHH`, `key_value_separator=`, `unfold`, `only`) so `Arks-Change-Id` trailer queries match stock Git (PR `#544`).
  - Updated `arks agent skills install` to pass `-y` for non-interactive shells, accept `-y`/`--yes`, and explicitly scope default `npx --yes skills add modootoday/arks` invocations to the 4 canonical built-in skills (`arks-stacked-pr`, `arks-parallel-lane`, `arks-change-id`, `arks-merge-order`) without pulling internal `.agents/skills/` maintainer skills (PR `#544`).

- **Cycle 7 Windows Core, Hook, EOL, Packaging & Harness Maintenance (`v1.0` PRs `#498`, `#499`, `#501`, `#504`, `#508`, `#516`, `#523`, `#524`, `#529`; `main` ports `#502`, `#509`, `#512`, `#514`, `#528`, `#531`):**
  - Resolved Win32 PID liveness in `pid_is_alive` (`#498`, `#508`), Windows `init`/submodule config/worktree/symlink handling (`#501`), `wasm32` lease dependency gating (`#504`), Git-for-Windows `sh`/shim `PATH` resolution (`#499`), Windows dogfood harness and `run.log` deduplication (`#516`), `.gitmodules` escaped backslash sync test (`#523`), bare-CR and `has_cr_in_index` EOL normalization (`#524`), and POSIX worktree pointers, clean worktree removal, and `check-ignore` quoting (`#529`).

### Verification (Cycle 7 Routine Convergence — `e6aeb2cd` / `arks 1.3.7`)

- **Authoritative Docker clean-room (`arks-stress:local`, `git 2.43.0`, HEAD `e6aeb2cd`):** `R1`–`R17` `244/245` PASS (`R1`–`R5`, `R7`–`R17` 100% PASS; `R6 12/13` intentional G18-compat `P3`), `489` commands, `fallback_used=0`, `git fsck --full --strict` `0/26` failures, `P0=0`, `P1=0`, `P2=0`, `P3=1` (`F-R6-001`), zero `R7` regression (`blame` `15.35 ms / 2.25x -> 13.12 ms / 1.46x`, `status` `0.10x`, `diff --stat` `0.75x`, `grep` `0.40x`); CLI UX & Zero-Kinetic `6/6 PASS`.
- **Advisory Windows Host (`Windows-11`, `git 2.55.0.windows.4`, `authoritative=false`, HEAD `e6aeb2cd`):** `R1`–`R17` `243/244` PASS, `489` commands, `fallback_used=0`, `fsck 0/26`, `P0=0`, `P1=0`, `P2=0`, `P3=2` (resolving all baseline Windows `P0`/`P1`/`P2` defects, including all 14 Windows root-cause P1s).
- **Release-readiness & security (`e6aeb2cd`):** `18` workspace crates / Zero Kinetic / `wasm32` PASS, `public-surface-drift-check.py --strict` `0` errors/`0` warnings, symmetry matrices `Missing=0`/`Partial=0`, live `OSV.dev` `0/140` CVEs, `cargo package --workspace --locked` `18/18` tarballs built (the `arks-agent` unpack-verify finding at `e6aeb2cd` was subsequently resolved on `v1.0` by PR `#533` prior to `#535` `v1.3.8`).

## [1.3.8] - 2026-12-02

`1.x` GA maintenance patch release (`18` workspace crates, zero `v2.0` Kinetic infrastructure):
fixes standalone `crates.io` tarball packaging for `arks-agent` built-in Agent Skills and adds
Windows POSIX worktree pointer, clean worktree removal, and `check-ignore` quoting parity.

### Fixed

- **Standalone `crates.io` Packaging for `arks-agent` Built-in Skills (`crates/arks-agent/{build.rs,skills,src/skills.rs}`):**
  - Replaced out-of-crate `include_str!("../../../skills/...")` paths with a single git symlink (`crates/arks-agent/skills -> ../../skills`) and `build.rs` fallback resolution so `cargo package` / `cargo publish` embeds the 4 canonical `SKILL.md` files into the `.crate` tarball with zero duplicate tracked files while preserving Windows `core.symlinks=false` checkout compatibility (PR `#533`).
- **Windows Worktree Pointers, Clean Removal & `check-ignore` Quoting (`crates/arks/src/cmd/{worktree.rs,ignore.rs}`):**
  - Standardized POSIX-formatted worktree pointer paths, cleaned up worktree removal edge cases, and aligned `check-ignore` path quoting parity (PR `#529`).

## [1.3.6] - 2026-12-01

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): Cycle 5 Pack D (`R14`–`R15`) multi-session concurrency, IDE drop-in `-z`
porcelain, and edge-path dogfooding expansion, cross-worktree shared durable `arks lease` store
(`repo.common_dir()`) + `--json` parity, symlink pathspec & `120000` restore preservation,
`core.fileMode` executable bit status detection, `gitattributes(5)` CRLF/LF/binary EOL
normalization across `add`/`status`/`checkout`/`switch`, and Git `v2.43.0`-compliant `core.abbrev`
automatic OID abbreviation scaling (`0/140` live OSV.dev CVEs).

### Added

- **`v1.0` Dogfooding Routine Pack D (`verify/scripts/run-v1-dogfood-routine.py`, `scripts/arks-maint.sh`, `.agents/skills/v1-arks-dogfooding/SKILL.md`):**
  - Added Pack D multi-session concurrency, IDE drop-in `-z` porcelain, and edge-path suites (`R14`: 4-way parallel linked worktrees under thread barrier, `worktree list --porcelain`/`remove`/`prune`, cross-worktree durable `arks lease` grant/contention/inspect/release/TTL-expiry-reclaim, `arks lock inspect` & `lock clear --stale` dead-PID/live-PID/unknown-liveness safety; `R15`: unborn HEAD, NUL-delimited `-z` IDE porcelain parity with spaces/Unicode/brackets across `ls-files`/`status`/`diff`, `120000` symlinks + non-dereferencing restore, `100755`/`100644` executable bits & filemode diff detection, `.gitattributes` `text`/`text=auto`/`eol=crlf`/`eol=lf`/`binary` checkin & checkout normalization) with `--pack pack-d` selection (`R1`–`R15` total).

### Fixed

- **Cross-Worktree Durable `arks lease` Store & `--json` Parity (`crates/arks/src/cmd/lease.rs`):**
  - Opened `DurableLeaseStore` under `repo.common_dir()` instead of per-worktree `repo.git_dir()` so linked worktrees share one repository coordination domain and cannot bypass sibling leases, and honored `--json` in `lease grant` and `lease release` matching `LEASE_HELP`.
- **Symlink Pathspec Preservation & `120000` Restore (`crates/arks/src/cmd/core.rs`, `crates/arks/src/cmd/branch.rs`):**
  - Updated `pathspec_rel` to resolve relative pathspecs lexically from canonicalized `cwd` and avoid dereferencing symlink leaves on absolute paths, updated `cmd_add` directory check to use `symlink_metadata`, and updated `restore_paths_mode` to restore `0o120000` symlinks without dereferencing and restore Unix executable permissions.
- **Executable Filemode Status Detection (`crates/arks/src/cmd/status_report.rs`):**
  - Added `core.fileMode`-aware worktree executable mode mismatch detection and HEAD tree mode comparison for staged mode-only changes (`update-index --chmod=-x/+x`).
- **`gitattributes(5)` EOL Normalization (`crates/arks/src/cmd/{attr.rs,core.rs,status_report.rs,branch.rs,switch_tree.rs}`):**
  - Implemented cached `EolConfig` checkin (`CRLF -> LF`) and checkout (`LF -> CRLF` for `eol=crlf`, preserving `eol=lf` and `binary`/`-text`/NUL payloads) normalization across `add`, `status`, `restore`/`checkout --`, and `switch_tree`.
- **Automatic OID Abbreviation Scaling & `core.abbrev` (`crates/arks/src/cmd/{shared.rs,core.rs,log_format.rs,log_cmd.rs,rev_list.rs,branch_cmd.rs}`):**
  - Implemented Git `v2.43.0` `core.abbrev` (`auto` | `no` | `<n>`) and packed-object count auto-scaling (`7` -> `8` at `16,384` objects, etc.) across `rev-parse --short`, `log`/`show`, `rev-list`, and `branch -v`.

### Verification (Cycle 5 Pack D Convergence)

- **Authoritative Docker clean-room (`arks-stress:local`, `git 2.43.0`):** `R1`–`R15` `217/218` PASS (`R1`–`R5`, `R7`–`R15` 100% PASS incl. `R14 15/15`, `R15 17/17`; `R6 12/13` intentional G18-compat `P3`), `383` commands, `fallback_used=0`, `git fsck --full --strict` `0/21` failures, `P0=0`, `P1=0`, `P2=0`, `P3=2` (G18 compat + advisory R7 `grep` container latency); CLI UX & Zero-Kinetic `6/6 PASS`.
- **Advisory Host (`git 2.56.1` + live `api.github.com` probe):** `R1`–`R15` `218/219` PASS (`R5 12/12`), `384` commands, `fallback_used=0`, `fsck 0/21`, `P0=0`, `P1=0`, `P2=0`, `P3=1`.
- **Release-readiness & security:** `18/18` crates packaged (`cargo package --workspace --no-verify`), `public-surface-drift-check.py --strict` `0` errors/`0` warnings, symmetry matrices `Missing=0`/`Partial=0`, live `OSV.dev` `0/140` CVEs.

## [1.3.5] - 2026-12-01

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): Cycle 4 Pack C (`R12`–`R13`) SSH signing, in-process SSH transport, `arks daemon`,
self-hosted `arks serve` & `arks hub` E2E dogfooding expansion, and full `--show-signature` /
`--no-show-signature` + `log.showSignature` commit signature verification display across `arks log`
and `arks show` (`0/140` live OSV.dev CVEs).

### Added

- **`v1.0` Dogfooding Routine Pack C (`verify/scripts/run-v1-dogfood-routine.py`, `scripts/arks-maint.sh`, `.agents/skills/v1-arks-dogfooding/SKILL.md`):**
  - Added Pack C signing, SSH transport, `arks daemon`, self-hosted `arks serve`, and `arks hub` E2E suites (`R12`: SSH commit/tag signing & bidirectional stock-Git verification, in-process `arks serve --ssh-listen` clone/push & `ssh-smoke`, read-only `arks daemon` `git://` clone + fail-closed push refusal; `R13`: SSR Web UI strict CSP/XSS escaping/health, live `/api/v1/openapi.json` vs CLI parity, cross-site CSRF rejection, branch rulesets, webhook SSRF metadata-IP block, and `arks hub` issue/PR/release E2E) with `--pack pack-c` selection.

### Fixed

- **Commit Signature Verification Output in `log`/`show --show-signature` (`crates/arks/src/cmd/log_cmd.rs`, `crates/arks/src/cmd/sign.rs`):**
  - Implemented `--show-signature` / `--no-show-signature` and `log.showSignature` config handling across `arks log` and `arks show`, emitting verified signature status right after the `commit <oid>` line (and inline diagnostics for invalid/unconfigured signers without aborting traversal) per `git-log(1)` and `git-show(1)`.

### Verification (Cycle 4 Pack C Convergence)

- **Authoritative Docker clean-room (`arks-stress:local`, `git 2.43.0`):** `R1`–`R13` `185/186` PASS (`R1`–`R5`, `R7`–`R11`, `R12 16/16`, `R13 16/16` 100% PASS; `R6 12/13` intentional G18-compat `P3`), `297` commands, `fallback_used=0`, `git fsck --full --strict` `0/19` failures, `P0=0`, `P1=0`, `P2=0`, `P3=1`; CLI UX & Zero-Kinetic `6/6 PASS`.
- **Advisory Host (`git 2.56.1` + live `api.github.com` probe):** `R1`–`R13` `186/187` PASS (`R5 12/12`), `298` commands, `fallback_used=0`, `fsck 0/19`, `P0=0`, `P1=0`, `P2=0`, `P3=1`.
- **Release-readiness & security:** `18/18` crates packaged (`cargo package --workspace --no-verify`), `public-surface-drift-check.py --strict` `0` errors/`0` warnings, symmetry matrices `Missing=0`/`Partial=0`, live `OSV.dev` `0/140` CVEs.

## [1.3.4] - 2026-12-01

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): Cycle 3 Pack B (`R10`–`R11`) scale/monorepo/storage-format/LFS dogfooding
expansion, immediate worktree/index application on `sparse-checkout init`, Git-standard
`uploadpack.allowFilter` partial-clone filtering (`blob:none`, `tree:<depth>`, `blob:limit=<n>`)
across Protocol v0/v1 and v2 in `arks-server`, and `remote.<name>.promisor` +
`remote.<name>.partialclonefilter` persistence in `arks-remote` (`0/140` live OSV.dev CVEs).

### Added

- **`v1.0` Dogfooding Routine Pack B (`verify/scripts/run-v1-dogfood-routine.py`, `scripts/arks-maint.sh`, `.agents/skills/v1-arks-dogfooding/SKILL.md`):**
  - Added Pack B scale, monorepo, storage format, and LFS suites (`R10`: submodules `add`/`status`/`foreach`/`update --init`, sparse-checkout cone `init`/`set`/`add`/`list`/`disable`, partial clone `--filter=blob:none`/`--filter=tree:0` against loopback `arks serve-http` with `uploadpack.allowFilter=true`, native LFS `track`/`push`/`pull`/`ls-files`; `R11`: reftable `refs migrate`/`refs verify`/round-trip, SHA-256 `init --object-format=sha256` & reverse stock-Git interop, `repack -ad`, `commit-graph write --reachable`/`--split` + stock `git commit-graph verify`, `multi-pack-index write` + stock `git multi-pack-index verify`, `gc`) with `--pack pack-b` selection.

### Fixed

- **Immediate Worktree Application in `sparse-checkout init` (`crates/arks/src/cmd/sparse_checkout.rs`):**
  - Updated `arks sparse-checkout init` to immediately apply sparsity rules to the index (`CE_SKIP_WORKTREE`, index v3) and working tree per `git-sparse-checkout(1)` while preserving existing `info/sparse-checkout` rules on re-init, preserving dirty local edits, and avoiding empty index writes on unborn repositories.
- **Server-Side Partial-Clone Object Filtering (`crates/arks-server/src/{walk.rs,upload.rs,v2.rs}`):**
  - Honored Git-standard `uploadpack.allowFilter` across Protocol v0/v1 (`filter` capability) and Protocol v2 (`fetch=ofs-delta filter`), added `ObjectFilter` (`blob:none`, `tree:<depth>`, `blob:limit=<n>[k|m|g]`) matching `git-rev-list(1)` boundaries while keeping directly wanted tips and bypassing unfiltered pack reuse, and failed closed when disabled or given unrecognized specs.
- **Partial-Clone Remote Config Persistence (`crates/arks-remote/src/{config.rs,fetch.rs}`):**
  - Persisted standard `remote.<name>.promisor = true` and `remote.<name>.partialclonefilter = <spec>` alongside `core.repositoryformatversion = 1` and `extensions.partialClone = <name>` with case-sensitive Git subsection matching.

### Verification (Cycle 3 Pack B Convergence)

- **Authoritative Docker clean-room (`arks-stress:local`, `git 2.43.0`):** `R1`–`R11` `153/154` PASS (`R1`–`R5`, `R7`–`R9`, `R10 17/17`, `R11 16/16` 100% PASS; `R6 12/13` intentional G18-compat `P3`), `235` commands, `fallback_used=0`, `git fsck --full --strict` `0/13` failures, `P0=0`, `P1=0`, `P2=0`, `P3=1`; CLI UX & Zero-Kinetic `6/6 PASS`.
- **Advisory Host (`git 2.56.1` + live `api.github.com` probe):** `R1`–`R11` `154/155` PASS (`R5 12/12`), `236` commands, `fallback_used=0`, `fsck 0/13`, `P0=0`, `P1=0`, `P2=0`, `P3=1`.
- **Release-readiness & security:** `18/18` crates packaged (`cargo package --workspace --no-verify`), `public-surface-drift-check.py --strict` `0` errors/`0` warnings, symmetry matrices `Missing=0`/`Partial=0`, live `OSV.dev` `0/140` CVEs.

## [1.3.3] - 2026-12-01

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): Cycle 2 Pack A (`R8`–`R9`) advanced Git porcelain/patch/history dogfooding
expansion, shallow-clone `bundle create`/`verify`/`unbundle` boundary compliance, true
single-file rename tracking in `log --follow` (exact & similarity renames with per-commit diff
pathspecs), `racy-git` working-tree stat-cache hardening across `status`/`diff`/`add`/`commit -a`,
and Windows NTFS 32-thread `arks-lease` durable lock backoff hardening (`0/140` live OSV.dev CVEs).

### Added

- **`v1.0` Dogfooding Routine Pack A (`verify/scripts/run-v1-dogfood-routine.py`, `scripts/arks-maint.sh`, `.agents/skills/v1-arks-dogfooding/SKILL.md`):**
  - Added Pack A advanced Git porcelain, patch-exchange, and history suites (`R8`: `switch`, 3-way conflict markers, `merge --abort`/`--continue`, `rerere`, `format-patch`/`am`/`apply --3way`, `cherry-pick -x`/`--no-commit`, `restore`; `R9`: `bisect run`, `bundle create`/`verify`/`unbundle`, `archive`, `notes`, `mv` + `log --follow`/`--graph`, `diff --numstat`/`--word-diff`, `clean`) with `--pack core|pack-a|all` selection.

### Fixed

- **Shallow-Clone Bundle Creation (`crates/arks/src/cmd/bundle.rs`):**
  - Stopped `bundle create` reachability walks and prerequisite scans at `.git/shallow` boundary commits so both range (`A..B`) and full (`HEAD`) bundles succeed on shallow clones and pass stock `git bundle verify` and `git fsck --full --strict`.
- **Single-File Rename Following in `log --follow` (`crates/arks/src/cmd/log_cmd.rs`):**
  - Implemented `follow_select()` to track a single file across exact and similarity-based renames (per `git-log`), preserving rename propagation across `--author`/`--grep`/`--since` filters, rewriting simplified parents for `--graph`/`--parents`, and supplying per-commit pathspecs to `-p`/`--stat`/`--name-status`/`--diff-filter` output.
- **Racy-Git Working-Tree Stat Cache Guard (`crates/arks/src/cmd/shared.rs`, `core.rs`, `status_report.rs`, `diffcore/sources.rs`, `diff_cmd.rs`):**
  - Added `index_file_mtime()` and `index_stat_matches_clean()` per `git-scm.com/docs/racy-git` so index entries with `mtime >= index_mtime` are content-verified rather than falsely short-circuited as clean on rapid same-size overwrites.
- **Windows NTFS Lease Lock Contention Hardening (`crates/arks-lease/src/durable.rs`):**
  - Raised bounded `LOCK_TIMEOUT` from `5s` to `30s`, added initial `thread::yield_now()` before backoff sleeps, and added `remove_file_with_retry()` on `FileLockGuard::drop` and stale-lock cleanup to eliminate 32-thread NTFS contention timeouts on Windows CI.

### Verification (Cycle 2 Pack A Convergence)

- **Authoritative Docker clean-room (`arks-stress:local`, `git 2.43.0`):** `R1`–`R9` `120/121` PASS (`R1`–`R5`, `R7`, `R8 15/15`, `R9 17/17` 100% PASS; `R6 12/13` intentional G18-compat `P3`), `166` commands, `fallback_used=0`, `git fsck --full --strict` `0/7` failures, `P0=0`, `P1=0`, `P2=0`, `P3=1`; CLI UX & Zero-Kinetic `6/6 PASS`.
- **Advisory Host (`git 2.56.1` + live `api.github.com` probe):** `R1`–`R9` `121/122` PASS (`R5 12/12`), `167` commands, `fallback_used=0`, `fsck 0/7`, `P0=0`, `P1=0`, `P2=0`, `P3=1`.
- **Release-readiness & security:** `18/18` crates packaged (`cargo package --workspace --no-verify`, 0 yanked warnings), `public-surface-drift-check.py --strict` `0` errors/`0` warnings, symmetry matrices `Missing=0`/`Partial=0`, live `OSV.dev` `0/140` CVEs.

## [1.3.2] - 2026-12-01

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): `v1.0` dogfooding maintenance routine (`scripts/arks-maint.sh`, `R1`–`R7`
harness, engine-injectable `agy-governance-check.py`), shallow-clone boundary graft support,
Smart HTTP explicit refspecs + `url.*.insteadOf` + `http.extraHeader` + URL-scoped credentials
+ cleartext `EINTR` retry hardening, `arks hub`/`gh` parity (`GH_TOKEN`, origin auto-detect,
local forge `/actions/runs`, camelCase `run --json`), `arks shim --only` & `arks doctor --json`
readiness diagnostics, concise `arks lease list`, and un-yanked `sha2 v0.11.3` (`0/140` OSV CVEs).

### Added

- **`v1.0` Dogfooding Maintenance Routine (`verify/scripts/agy-governance-check.py`, `verify/scripts/run-v1-dogfood-routine.py`, `scripts/arks-maint.sh`, `.agents/skills/v1-arks-dogfooding/SKILL.md`):**
  - Added backward-compatible `--vcs-bin`, `--forge-bin`, `--dogfood-log`, and `--dogfood-wave` engine injection flags (`ARKS_MAINT_VCS_BIN` / `ARKS_MAINT_FORGE_BIN`) to `agy-governance-check.py` with zero silent fallbacks.
  - Added isolated 7-scenario real-repository dogfooding harness (`R1`–`R7`, `D1`–`D4`) with stock `git` oracle verification, post-write `git fsck --full --strict` checks, `os.wait4` RSS/latency profiling, and one-line maintenance wrapper `scripts/arks-maint.sh`.
- **CLI Onboarding & Ergonomics (`crates/arks/src/cmd/onboarding.rs`):**
  - Added `--only <git|gh|both>` (and `--dir=` / `--only=`) and `PATH` precedence diagnostics to `arks shim install|uninstall|remove|status`.
  - Extended `arks doctor --json` (and text output) with `shims` (`dir`, `git_installed`, `gh_installed`, `dir_in_path`, `git_precedes_system`, `gh_precedes_system`) and `remote` (credential-redacted `origin_url`, boolean `hub_token_configured`, `hub_api_override`).

### Fixed

- **Shallow-Clone Boundary Traversal (`crates/arks-repo`, `crates/arks`):**
  - Added lazy `.git/shallow` boundary graft support on `arks_repo::Repository` so `rev-list`, 3-dot `diff`, `rebase`, `cherry-pick`, `blame`, `show`, `merge`, and `pull` treat shallow grafts as parentless roots instead of failing with `object not found` on truncated ancestors (raw `cat-file -p` preserved).
- **Smart HTTP Refspecs, `insteadOf`, `extraHeader`, Scoped Credentials & `EINTR` Hardening (`crates/arks-net`, `crates/arks-remote`, `crates/arks`):**
  - Implemented explicit `[+]<src>:<dst>` refspec updates (with fast-forward checks and checked-out branch guards) on Smart HTTP `fetch`.
  - Wired `url.<base>.insteadOf` / `pushInsteadOf`, `http.extraHeader` / `http.<url>.extraHeader` (with empty-value reset), and URL-scoped `[credential "<url>"]` subsection preservation across `ls-remote`, `clone`, `fetch`, and `push` (preventing host-specific credential helpers from firing on unrelated remotes).
  - Retried POSIX `ErrorKind::Interrupted` (`EINTR`, `os error 4`) on cleartext Smart HTTP `TcpStream::connect`, `read`, and `write_vectored` loops in `crates/arks-remote/src/http.rs`.
- **`arks hub` / `gh` Personality Parity (`crates/arks-hub`):**
  - Added `GH_TOKEN` / `GITHUB_TOKEN` environment fallbacks in `read_token()` while preserving `ARKS_HUB_TOKEN` and `ARKS_HUB_TOKEN_FILE` isolation.
  - Added in-process `remote.origin.url` repository slug auto-detection and automatic `github.com` / `GH_HOST` API routing (`https://api.github.com` / `/api/v3`).
  - Added local forge `/repos/{owner}/{repo}/actions/runs` and `/actions/workflows` routes (preserving legacy DB compatibility), `gh` camelCase `--json` field projection for `run list`/`run view`, and `per_page`/`merged_at` parity on `pr list`.
- **Lease Ergonomics (`crates/arks/src/cmd/lease.rs`):**
  - Kept `arks lease list` and targeted `arks lease inspect <resource_id>` concise without dumping the 45-line G18 scenario catalog, and removed the stale `shared-index N-way OUT` note while preserving bare `arks lease inspect` G18 compatibility.
- **Dependency Hygiene (`Cargo.lock`):**
  - Updated yanked `sha2 v0.11.2` to `sha2 v0.11.3` (`0/140` live OSV.dev advisories; zero yanked crate warnings during `cargo package`).

### Verification (Dogfooding Convergence)

- **Authoritative Docker clean-room (`arks-stress:local`, Git `2.43.0`, `.spec/evidence/20261201093700-v1-dogfooding-convergence/`):** converged from `69/89` (`P0=0, P1=13, P2=6, P3=1`) to `88/89` (`P0=0, P1=0, P2=0, P3=1`), `fallback_used=0`, `git fsck --full --strict` `0/4` failures; Docker CLI UX & Zero-Kinetic `6/6 PASS`; live OSV.dev `0/140` CVEs; `18/18` crates packaged; `public-surface-drift-check --strict` `0` errors / `0` warnings.
- **Host real-repo advisory (`git 2.56.1`, live read-only `api.github.com` probe):** converged from `69/90` (`P0=0, P1=13, P2=7, P3=1`) to `89/90` (`P0=0, P1=0, P2=0, P3=1`), `fallback_used=0`, `git fsck --full --strict` `0/4` failures.

## [1.3.1] - 2026-11-30

Feature-frozen `1.x` GA maintenance release (`18` workspace crates, zero `v2.0` Kinetic
infrastructure): supply-chain `0/140` OSV CVE cryptography (`dalek 3.0`), core engine
atomicity/locking hardening, 7-layer Adaptive `CommandFactory` + SSOT `CommandRegistry`, unified
`RefUpdateGate` + SSH/SSRF/CSRF server hardening, post-`SIGKILL` dead-PID lockfile recovery,
`arks migrate` locking/fail-closed durability, and 5/5 Docker clean-room convergence verification.

### Security & Supply Chain

- **0-CVE Cryptography & Pure-Rust `sealed_box` (`Cargo.toml`, `Cargo.lock`, `crates/arks-hub`):**
  upgraded `x25519-dalek` / `ed25519-dalek` to `3.0` (`curve25519-dalek 5.1.0`), eliminating
  `RUSTSEC-2026-0620` (`0/140` live OSV.dev advisories across `Cargo.lock`), and replaced
  `crypto_box 0.9` with a pure-Rust libsodium `crypto_box_seal` implementation.
- **Unified `RefUpdateGate`, Wire Isolation & Transport Hardening (`crates/arks-server`):**
  - Added leak-free `Arc<RepoSlot>` + `Weak` + cross-process `arks-ref-gate.lock` `RefUpdateGate`
    across `receive-pack` (including `proc-receive`), WebDAV, and Web UI merge/editor/forge
    writes with clean non-bare `updateInstead` worktree and `.git/index` sync (`arks-index`,
    failing closed `409` on dirty worktrees) and immediate Linux `/proc` dead-PID lockfile
    reclamation plus startup GC (`sweep_stale_temps`).
  - Hidden and rejected internal `refs/arks/*` case-insensitively across Smart HTTP v1, Protocol
    v2 `ls-refs`, dumb HTTP, WebDAV (`PUT`/`DELETE`/`MOVE`), SSH, `arks daemon`, and
    `arks push --mirror`; added Protocol v2 `object-format=sha256` advertisement and dynamic OID
    walking; enforced `arks daemon` private/archived repository checks.
  - Bound verified SSH Ed25519 identities into `Pusher` (removing keyless `request_user` spoofing
    and blocking `reader` pushes), added bidirectional RFC 4254 `SSH_MSG_CHANNEL_WINDOW_ADJUST`
    flow control (>2 MiB), and eliminated parser panics (`read_u32` truncation handling).
  - Hardened HTTP/Web UI security: RFC 9112 request-smuggling rejection (`400`), connect-time
    `ureq::Resolver` DNS-rebinding SSRF guard + `.redirects(0)` + default loopback blocking,
    fail-closed corrupt `ForgeStore` (`503`), OpenSSH key validation/deletion/global sync,
    `Sec-Fetch-Site: cross-site` and logout CSRF enforcement, no cookie fallback on bogus
    `Authorization`, Slow-POST cumulative timeout (`408`), removal of raw body hex logs, and
    multi-repo CLI flag forwarding (`--no-web-ui`, `--no-lfs`, `--allow-local-actions`, `--gitweb`).
- **Forge Client Hardening (`crates/arks-hub`):**
  removed `local-dev-token` auth bypass, enforced fail-closed corrupt `db.json` and atomic locked
  persistence, and isolated `repo fork` from leaking private forge/lease/lock/hook state.

### Fixed & Hardened (Core Engine & CLI)

- **Core Atomicity, Locking & Integrity (`arks-refs`, `arks-lease`, `arks-object`, `arks-config`, `arks`):**
  enforced `O_CREAT|O_EXCL` atomic `<ref>.lock` / `packed-refs.lock` / reftable `tables.list.lock`
  with Windows/POSIX contention retries and `packed-refs.lock` delete coordination (preventing
  branch resurrection), isolated linked-worktree reftable `HEAD`, added atomic `<leases.json>.lock`
  RMW + path-traversal fail-closed rejection and `shared_index` stage-0 deduplication, rejected
  duplicate tree entries in `Tree::new`/`Tree::decode`, hardened linked-worktree `commondir` /
  `extensions.worktreeConfig` / `core.hooksPath` resolution, and fixed Windows config backslash
  escaping and network `clone --no-checkout`.
- **`arks migrate` Durability (`crates/arks/src/cmd/ergonomics.rs`):**
  removed all `.unwrap()` panics, refused to overwrite corrupted or non-object
  `arks-forge/store.json`, synchronized writes under exclusive sibling `store.json.lock` (with
  dead-PID reclaim), and added `sync_all()` prior to atomic rename.
- **CLI Architecture & Governance (`crates/arks/src/factory/`):**
  adopted the 7-layer `v1.x` Adaptive `CommandFactory` and single-source-of-truth
  `CommandRegistry` (`HubAlias`, `Agent`, `Ops`, `Overlap`, `Forge`, `Serve`, `Git`), separated
  `global_opts`, dynamic `arks help --json` (`arks-cli-help/v1`), dynamic shell completion and
  personality-filtered typo suggestions, `HelpMode::Delegated` + `preserve_short_h`, and pure
  `v1.x` OpenAPI 3.1.0 schema (`docs/assets/data/openapi.json`).
- **CI & Multi-Line Maintenance Control Plane:**
  connected `v1.0` to the central `@main` multi-line maintenance control plane (`port-policy.yml`,
  `auto-port.yml`, `agy-hygiene.yml`), added docs-only CI fast-pass and Drift Checks #13–#16, and
  fixed the Windows Winsock TCP RST drain race in mock redirect webhook tests.

### Verification (Docker Clean-Room `v1.0`)

- **5/5** authoritative gates PASS on `v1.0` (`.spec/evidence/20261130112000-v1-0-full-security-and-brand-convergence/`):
  `18` workspace crates (`18/18` `cargo package --locked`), `0` Kinetic files/leaks, `0/140` live
  OSV.dev CVEs, `0` strict drift errors/warnings, Docker CLI UX `6/6` PASS, Docker cgroup
  `S1`–`S6` (`512 MiB`, 5-minute soak) `6/6` PASS with `0` findings (`S5a` `SIGKILL x3` `73/73`
  persisted & `orphan_locks=0`; `S6` `46,733/46,733` HTTP 200 & `fd_delta=0`), and Docker cgroup
  24-workload scale benchmark EXIT 0 PASS (`21/24 <= 1.00x`, `0 > 1.20x`, `0.723x` geomean,
  `0.98x` pack size, `22.0 MiB` peak RSS).

## [1.3.0] - 2026-11-29

Large-scale Git engine performance overhaul (22/24 monorepo and deep-history workloads faster than
stock Git 2.43.0 at `0.697x` geometric mean inside Docker cgroups, `0/24` above `1.20x`, `0.98x`
pack size, `21.9 MiB` peak RSS), overload stress and chaos hardening across `arks serve` and
`ForgeStore` (6/6 Docker cgroup stress suites PASS, 0 open findings), and custom domain migration
to `https://arks.build/`.

### Performance

- **Random-Access `.idx` v2 Pack Reader & OID Prefix Cache (`crates/arks-pack`, `crates/arks-store`, `crates/arks`):**
  replaced eager full-pack decoding with zero-copy `.idx` v2 binary search (`PackIndexView`) and
  safe-Rust 64 KiB `OnceLock` demand-paged chunk reads (`PackReader`, `#![forbid(unsafe_code)]`),
  single-pass inflate sizing, lock-free delta-cache probes, and 256-bucket `loose_dir_mask`
  prefix caching (cutting `log --oneline` on 1,000 packed commits from `62.31x` to `0.71x` Git).
- **Deltified Multi-Threaded `repack` & `pack-objects` (`crates/arks-pack/src/delta.rs`, `crates/arks/src/cmd/pack_objects.rs`):**
  introduced reusable flat-table `DeltaIndex`, `OBJ_OFS_DELTA` compression (`window=10`, `depth=50`),
  `std::thread::scope` parallel delta search and deflate, and raw loose zlib stream reuse — reducing
  1,000-commit `repack -ad` pack size from `8.68x` (`5,608 KB`) to `0.98x` (`637 KB` vs Git `653 KB`)
  and 10k-file `repack -ad` to `0.29x` Git.
- **History Traversal & Tree Diff Acceleration (`crates/arks/src/cmd/revwalk.rs`, `diffcore/`, `blame.rs`):**
  added `max_count` early termination, `objects/info/commit-graph` reading, zero-alloc `CommitLite`
  headers, and equal-subtree-OID pruning for `diff A B`, `show --stat`, `log -- <path>`, and `blame`.
- **Monorepo `TREE` Cache-Tree, Parallel `preload-index`, Fast `checkout` & Container SHA-1 (`crates/arks-index`, `crates/arks-hash`, `crates/arks`):**
  implemented Git-standard `TREE` cache-tree read/write, parallel `symlink_metadata()` index preload,
  `O(changed)` subtree-diff `switch_tree` with full Unix `dev`/`ino`/`uid`/`gid` stat cache
  persistence, read-only index path scanning (`Index::visit_paths_v2_v3`), and hardware-accelerated
  `ring::digest` strictly for non-object container trailers (`.git/index`, `.pack`, `.idx`,
  `commit-graph`) while keeping `sha1collisiondetection` on all Git object OID hashes (`OBJ-004`).
- **Parallel `grep`, Incremental `add` & Single-Pass `fsck` (`crates/arks/src/cmd/{grep,core,inspect}.rs`):**
  added worker-pooled streaming `grep` with whole-buffer literal prefiltering, fixed directory-arg
  untracked scanning and parallelized stat classification in `add`, and switched `fsck` to
  single-pass `DecodedPack::decode` with parallel `OBJ-004` OID verification and `.idx`
  cross-checks.
- **Lock-Free `ForgeStore` GET Path (`crates/arks-server`):** cached `Arc<ForgeStore>` snapshots
  and served read-only Forge REST/UI GET endpoints lock-free under high concurrency.

### Fixed

- **HTTP Server Overload & Chaos Hardening (`crates/arks-server/src/serve.rs`, `web_ui/store.rs`):**
  - Survived transient OS `accept()` errors (`EMFILE`/`ENFILE`/`ECONNABORTED`/`EINTR`) with bounded
    backoff instead of terminating the listener, and switched worker spawns to `thread::Builder`
    failing closed with HTTP `503 Service Unavailable` (`Retry-After: 1`) on thread exhaustion.
  - Added per-connection cumulative HTTP header timeout (`ARKS_HTTP_HEADER_TIMEOUT_SECS`, default
    `10s`) returning `408 Request Timeout` (`Connection: close`) to neutralize Slowloris drips.
  - Reserved concurrency slots via atomic CAS before spawning worker threads and added graceful TCP
    write shutdown on `408`/`503` responses for Windows clients.
  - Added safe dead-PID garbage collection of orphaned `.store.json.<pid>.*.tmp` files on startup.

### Added

- **Docker Cgroup Verification Harnesses (`verify/stress/`, `verify/bench/`):** added reproducible
  cgroup-isolated `S1`–`S6` overload/chaos/soak stress suite (`--memory=512m`, 6/6 PASS, 0 open
  findings) and 24-workload scale benchmark suite (`--cpus=2 --memory=768m`, 10,002-file monorepo +
  1,000-commit packed history) with immutable `.spec/evidence/` receipt promoters.
- **Custom Documentation Domain (`docs/CNAME`):** migrated public documentation site to
  `https://arks.build/`.

## [1.2.0] - 2026-11-29

Universal 8-target zero-cost distribution expansion (Linux ARM64 static musl, Intel macOS, Windows
ARM64, brand-wide Scoop bucket, Nix Flake, Arch Linux AUR recipes), deterministic SSH listener
binding, weekly Upstream Tech Radar, and real Rust 1.88 MSRV enforcement.

### Added

- **8 Universal Release Targets:** expanded `release.yml`, PyPI (`8` PEP 427/600/656 binary wheels),
  RubyGems (`7` platform gems), and Homebrew (`4` Unix targets) with `aarch64-unknown-linux-musl`,
  `x86_64-apple-darwin`, and `aarch64-pc-windows-msvc` (built natively on `windows-11-arm`).
- **Scoop, Nix Flake & Arch Linux AUR Packaging:** added deterministic Scoop manifest renderer
  (`packaging/scoop/render_manifest.py` for brand-wide `modootoday/scoop-bucket`), root `flake.nix`
  (`packages.default`, `apps.default`, `devShells.default` tracking `Cargo.lock`), and Arch Linux
  AUR `arks-bin` recipe renderer (`packaging/aur/render_pkgbuild.py` emitting `PKGBUILD` and
  `arks-bin.SRCINFO` release assets).
- **Weekly Upstream Tech Radar (`.github/workflows/upstream-radar.yml`, `scripts/upstream-tech-radar.py`):**
  automated weekly observability for upstream `git`/`gh` inventory continuity (`untracked=0`),
  live OSV.dev zero-CVE enforcement across `Cargo.lock`, effective locked MSRV drift detection,
  and direct workspace dependency freshness on `crates.io`.
- **Git Pin-Advance Step-1 Gap Baseline:** recorded measured command inventory comparison between
  clean-room pin Git `2.39.5` and runner Git `2.56.1` (`172/172` commands tracked, `0` untracked).

### Changed

- **MSRV Alignment (`Rust 1.88+`):** aligned `Cargo.toml` `rust-version = "1.88"` and PR CI job
  `msrv (1.88)` (with explicit `RUSTUP_TOOLCHAIN=1.88` and `cargo test --locked --workspace`) to
  match the effective locked MSRV of `Cargo.lock`, preventing silent `rust-toolchain.toml` shadowing.
- **Installers (`scripts/install.sh`, `scripts/install.ps1`):** added `aarch64-unknown-linux-musl`,
  `x86_64-apple-darwin`, and Windows `ARM64` (`aarch64-pc-windows-msvc`) auto-detection.

### Fixed

- **Loopback & Durable SSH Bind Determinism (`crates/arks-server/src/ssh_serve.rs`):** bound the
  nonblocking `TcpListener` synchronously before spawning the listener thread in
  `spawn_loopback_ssh()` and `spawn_ssh_listener()`, eliminating the port-drop TOCTOU race and
  intermittent macOS `ConnectionRefused` flakes in `fuzz_live_ssh_wire_frames_and_stay_alive`.
- **MSRV Compilation Fix (`crates/arks/src/cmd/server.rs`):** replaced two post-1.88 `if let`
  match guards in `serve_config_watch()` with standard `if let` branches so all 18 crates compile
  cleanly under `rustc 1.88`.

## [1.1.0] - 2026-11-29

Expanded multi-architecture distribution, supply-chain attestations, container publishing,
installer checksum verification, and Windows durable-lease concurrency hardening.

### Added

- **Linux ARM64 & Static Linux musl Targets:** expanded release binaries, PyPI wheels
  (`manylinux_2_39_aarch64`, `musllinux_1_2_x86_64`), and RubyGems (`aarch64-linux`,
  `x86_64-linux-musl`) across 5 targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`,
  `x86_64-unknown-linux-musl`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`).
- **Multi-Arch GHCR Container & Dockerfiles:** added root multi-stage `Dockerfile`,
  `deploy/Dockerfile.release` (`ubuntu:24.04`, non-root `arks` user), and automated multi-arch
  (`linux/amd64`, `linux/arm64`) `ghcr.io/modootoday/arks` publishing with provenance attestation.
- **Release CycloneDX SBOM, Homebrew Formula & Artifact Attestations:** attached CycloneDX 1.5
  SBOM (`scripts/generate-sbom.py`, zero `gix`/`celir`), deterministic Homebrew formula
  (`packaging/homebrew/render_formula.py` for `modootoday/homebrew-tap`), and
  `actions/attest-build-provenance@v2` attestations to GitHub Release assets.
- **Repository Maintenance Automation:** added grouped weekly `.github/dependabot.yml` and
  structured `.github/ISSUE_TEMPLATE/` forms (`bug_report`, `git_compat`, `feature_request`).

### Changed

- **PyPI Classifier & Full-Forge Deploy Defaults:** promoted `arks-cli` PyPI classifier to
  `Development Status :: 5 - Production/Stable`, enabled the full self-hosted forge by default in
  `deploy/docker-compose.yml` and `deploy/systemd/arks-serve.service`, archived completed pre-GA
  delivery plans, synced `AGENTS.md` to GA maintenance mode, and bumped `crc32fast` to `1.5.6`.

### Fixed

- **One-Line Installer Path & Checksums (`scripts/install.sh`, `scripts/install.ps1`):** fixed
  nested archive extraction (`arks-<triple>/arks` / `arks.exe`), added mandatory `SHA256SUMS`
  verification (`ARKS_SKIP_CHECKSUM=1` opt-out), and added Linux musl/arm64 auto-detection.
- **Windows High-Concurrency Lease Reload (`crates/arks-lease`):** added bounded retry on
  transient `PermissionDenied` (`ERROR_ACCESS_DENIED`) in `DurableLeaseStore::reload()` and
  increased `atomic_rename_with_retry()` attempts to 16.
- **Nightly Clean-Room Artifacts (`.github/workflows/nightly-cleanroom.yml`):** wired
  `ARKS_RECEIPT_OUT` and artifact upload paths for `v160-perf-round2` and
  `v170-cli-exhaustive-oracle`.

## [1.0.0] - 2026-11-29

First stable General Availability (**1.0.0 GA**) release of `arks` — single-binary, Git-compatible
CLI, forge client, Git daemon, and self-hosted Git/Forge server with zero `gix`/`celir`
dependencies, zero stock `git`/`gh` product spawns, zero RustSec/CVE advisories, 19/19 clean-room
journeys faster than stock Git 2.39.5, and 100% clean-room verified CLI/Daemon/Forge matrices.

### Added

- **Exhaustive 1:1 Stock-Git CLI Compatibility & Oracle Suite (`v1.7.0`, `X1`–`X6`):**
  - Full `git(1) §OPTIONS` global flags (`-C`/`-C<path>`, `-c`/`-c<k>=<v>`, `--git-dir[=]`,
    `--work-tree[=]`, `--bare`, `-v`, `--exec-path`, `--html-path`, `--man-path`, `--info-path`,
    pathspec flags, `--no-replace-objects`, `--namespace`, `--config-env`, post-global
    `--version`/`--help`) wired directly into `open_repo()` and `work_tree()`.
  - Standard `git-status --porcelain=v2` unmerged conflict (`u <XY> N... <m1> <m2> <m3> <mW> <h1>
    <h2> <h3> <path>`) records for stage 1/2/3 entries.
  - Universal subcommand `--help` / `-h` (preserving `grep -h`, `show-ref -h`, and native
    `daemon`/`serve` help) and `arks help <cmd>`.
  - 7-suite 1:1 stock-Git oracle integration test (`crates/arks/tests/cli_exhaustive_oracle.rs`) and
    Docker clean-room gate covering symlinks, porcelain v2 conflicts, global options, unborn HEAD,
    subdirs/spaces, and 25+ plumbing/stdin commands.
- **HTTP/1.1 Keep-Alive & Server Overload Protection (`v1.6.0`, `W3`):**
  - Bounded HTTP/1.1 Keep-Alive (up to 64 requests/connection, 5s idle timeout) across HTTP and
    HTTPS (`rustls`), pre-spawn `503 Service Unavailable` fast-reject, and gzip decompression cap
    (`413 Payload Too Large`), verified with 256-request Keep-Alive soak (`fd_delta == 0`).

### Changed

- **Core Git Engine Hot-Path Optimization (`v1.5.0`–`v1.6.0`, `U1`–`U4`, `W1`):**
  - Eliminated quadratic `myers(&[], &bl)` allocations in `unified_diff`, added `O(1)` parent tree
    OID empty-commit check, per-OID `abbrev_hex` memoization in `reflog`, zero-allocation
    `Cow<'a, [u8]>` line keys and compact `O(D^2)` Myers trace slices in `xdiff`.
  - Clean-room verified **19/19 journeys faster than stock Git 2.39.5 (`0.17x–0.67x`)**:
    `J-REFLOG-01` `4.50x` faster (`72ms -> 16ms`), `J-LOCAL-01` `2.82x` faster (`1369ms -> 485ms`,
    RSS `-34%`), `J-DIFF-01` `0.515x` (`273ms` vs Git `530ms`, byte-exact diff parity).
- **Forge Server Read Caching & Coalesced I/O (`v1.5.0`, `U2`):**
  - Added `(mtime, len)`-validated `RwLock` read cache for `ForgeStore::load`, stamp-gated
    multi-repo auth sync, `TCP_NODELAY`, and coalesced `<= 64 KiB` HTTP response writes.

### Fixed

- **Symlink-Faithful `arks add` Staging (`X1`):** use `fs::symlink_metadata` + `fs::read_link` with
  mode `0o120000` (including broken symlinks), matching stock `git status`, `ls-tree`, `diff-index`,
  and `fsck --full --strict` byte-for-byte.
- **Machine-Readable `status` Output Purity (`X2`):** route `--porcelain`, `--porcelain=*`,
  `--short`, `-s`, and `-z` to `PeerMode::GitOnly` so no human overlap banners pollute scripts/IDEs.
- **Unborn HEAD Parity (`X4`):** `checkout -b` / `switch -c` succeed (`rc=0`) on unborn HEAD, and
  `arks log` exits `128` when no explicit revision or `--all` is given.
- **Multi-Agent Unique Atomic Temp Files (`W2`):** eliminated all 5 static `.tmp` filename races
  across `arks-lease`, `arks-object`, `arks-server/lfs`, `arks-remote/wallet`, and `arks/ergonomics`
  with unique `.<name>.<pid>.<seq>.tmp`, `sync_all`, Windows rename retry, and 32/16-thread
  contention regression tests.

## [0.4.0] - 2026-11-29

Zero-Partial, 100% Clean-Room Verified, CVE-zero, and full atomic forge durability release
(covering Docker clean-room verified tracks `V1`–`V5`, `P1`–`P4`, `Q1`–`Q3`, `S1`–`S4`, and
`T1`–`T3`).

### Added

- **100% Zero-Partial CLI & Forge Client Verification:** achieved **185/185 CLI survey commands
  Verified (`0 Partial`, `0 Parity-candidate`)**, **37/37 `arks daemon` Parity**, and **171/171
  Forge client commands Verified (`0 Claimed`)** in Docker clean-room against stock Git 2.39.5.
- **Native CLI Edge Parity:** completed native `repo structure`, `history reword`, `diff-pairs`,
  `format-rev`, full `url-parse`, `bisect skip`/`run` (exit 125)/`reset <commit>`/multi-good/`--
  <pathspec>`, `cherry-pick -m`/detached `HEAD` replay, and `lease --json`.
- **Wire Protocol v2 Fetch Packfile Parsing:** added Protocol v2 `fetch` packfile response
  extraction (`Delim`/`ResponseEnd`/section headers) in `arks-remote`.
- **All-in-One TLS + SSH + Web UI + LFS Soak & Nightly Supply-Chain Gates:** verified single-process
  HTTPS TLS + In-Process SSH + Web UI + LFS with 128-request soak (`fd_delta=0`), CycloneDX 1.5
  SBOM generation, and live OSV.dev RustSec/CVE-zero enforcement in `.github/workflows/nightly-cleanroom.yml`.

### Changed

- **Full Atomic `ForgeStoreTx` Persistence:** migrated all 68 `web_ui` write paths to RAII per-repo
  mutex transactions (`ForgeStore::lock_mut`/`commit`), compile-time gated `ForgeStore::save` to
  `#[cfg(test)]`, and verified 60-thread heterogeneous concurrent writes with zero lost updates.
- **Cross-OS Atomic Writes & Windows Durability:** introduced `atomic_write_file` (temp +
  `sync_all` + Windows `PermissionDenied` retry `rename`) for both `ForgeStore` and SSH
  `authorized_keys` synchronization.
- **Node 24 Zero-Warning CI:** upgraded `actions/upload-artifact@v7` and
  `actions/download-artifact@v8` across release and nightly workflows (zero Node 20 deprecation
  warnings).

### Security

- **Zero RustSec/CVE Advisories (`0/135` crates):** upgraded `url` to `2.5.9` (resolves
  `RUSTSEC-2026-0592` / `GHSA-hrj5-67jp-wqp9`) and removed unmaintained `rustls-pemfile 2.2.0`
  (`RUSTSEC-2025-0134`) in favor of `rustls::pki_types::pem::PemObject`.
- **OAuth Device Flow Auth, CSRF & Anti-Impersonation:** hardened `POST /login/device` to require
  an authenticated actor (`401`), valid cookie-session `_csrf` (`403`), and strict binding of
  `approved_user` to the authenticated actor.
- **Multi-Repo CSRF, Admin-Only Delete & Registration Controls:** wired `verify_csrf_if_mutating`
  into both `enforce_write_rbac` and `enforce_admin_rbac`, elevated `POST /<repo>/settings/repo/delete`
  to admin-only RBAC, and added `ARKS_DISABLE_REGISTRATION=1` (`403`) and
  `ARKS_DEFAULT_REGISTER_ROLE` (`reader`/`maintainer`) controls.
- **Constant-Time Secret Comparisons & Zero-Unwrap Web UI:** migrated PAT hashes, session tokens,
  CSRF tokens, and 2FA recovery codes to `subtle::ConstantTimeEq` (`ct_str_eq`), added SHA-256
  tamper-evident `audit.jsonl` chain verification (`/admin/audit/verify`) and Webhook SSRF guard,
  and eliminated all production `.unwrap()` calls under `crates/arks-server/src/web_ui/`.

## [0.3.0] - 2026-11-28

Major self-hosted forge, multi-repository, security hardening, and adoption ergonomics release
(covering Docker clean-room verified tracks `A1`–`A8`, `B1`–`B8`, `C1`–`C8`, `D1`–`D6`, `H1`–`H5`,
`J1`–`J3`, and `K1`–`K2`).

### Added

- **Complete self-hosted multi-repo Forge (`arks serve --root`):** multi-repository dashboard with
  navigation/search header, RBAC repository creation & Danger Zone deletion, `base_path` link
  rewriting, cross-repo `/search`, browser file/branch/tag editor, GFM rendering & HTMX preview,
  Issues (Edit/Delete/Filter/Reactions/Comment Edit & Delete), Pull Requests (Draft guard,
  Reviewers, Inline Diff Review, Verdicts, Branch Protection enforcement, 3-way/Squash merge with
  custom commit message, Edit PR, Close/Reopen, `.patch`/`.diff`), Releases with SHA-256 assets,
  Projects Kanban, Wiki, `.tar.gz`/`.zip` source archives, Commit `.patch`, and Atom feeds.
- **Unified Security, Auth & Compliance:** 192-bit OS CSPRNG tokens, salted 100k PBKDF2-HMAC-SHA256
  password hashing, mandatory `_csrf` + `Origin` check + `Secure` cookie + HTTPS HSTS +
  `X-Frame-Options: DENY` + `Referrer-Policy: same-origin` + `/robots.txt`, RFC 4226/6238 TOTP 2FA
  with inline SVG QR & one-time recovery codes, strict `admin`-only `/admin` with CSV/JSONL audit
  exports & `ARKS_AUDIT_MAX_ENTRIES` cap, RFC 4231 HMAC-SHA256 live webhooks, auto-wired SSH
  `authorized_keys`, and RFC 8628 self-hosted OAuth Device Flow.
- **Unified REST APIs & Local CI/Agents:** GitHub-compatible `/repos/{owner}/{repo}/*` read & write
  endpoints (`issues`, `comments`, `pulls`, `releases`, `actions/runs`) and `/api/v1/*` including
  `/api/v1/leases`, async local Actions runner with timeout/cancel/rerun/live HTMX logs/artifacts &
  `/settings/secrets` redaction, `/agents` dashboard with interactive lease `Force Unlock`,
  `/healthz`, `/metrics` (Prometheus), `413`/`503`/`429` limits, graceful shutdown, and `deploy/`
  templates.
- **Adoption & CLI Ergonomics:** IDE-compatible `git --version`, `arks completion --install`,
  `arks shim`, `arks doctor --fix`, `arks migrate --from-url`, fuzzy typo suggestions, ANSI color
  support across `diff`/`status`/`log`/`branch` respecting `NO_COLOR` & `ARKS_COLOR`, `~/.ssh/config`
  parsing, and pure-Rust `--jq`.

### Security

- **Archived repository read-only enforcement:** blocks `git-receive-pack` (HTTP & SSH), `PUT /info/lfs/*`,
  Web UI POST mutations (except `/settings/repo` to unarchive), and REST API writes with `403`.
- **Private repository visibility enforcement:** enforces `visibility == "private"` across Smart
  HTTP, LFS, Web UI GET routes, `/repos/*` & `/api/v1/*` REST APIs, multi-repo root `/`, and
  cross-repo `/search`.
- **Multi-repo global session revocation:** immediately purges revoked `arks_gsess_*` cookies across
  all child repositories on root `POST /logout` and during `sync_global_auth_into_repo`.

## [0.2.0] - 2026-11-28

Completes the full **`v0.2.0` scope expansion (`E1`–`E8`)** and ships all 4 external package
registries (`crates.io` 18/18 crates, `PyPI` `arks-cli`, `npm` `@modootoday/arks` + 3 platform
packages, and `RubyGems` `arks`) via zero-token GitHub Actions OIDC Trusted Publishing.

### Added

- **Git Reftable v1/v2 backend (`arks-refs`, `arks refs migrate` / `verify`, E5):** pure-Rust
  `REFT` v1 (SHA-1) & v2 (SHA-256) reader/writer with prefix compression, 3-byte `restart_offset`
  binary search, zlib-compressed log blocks, IEEE CRC-32 footer verification, `tables.list` +
  `tables.list.lock` atomic transactions, geometric factor-2 compaction, transparent
  `FilesystemRefStore` dispatch, and `arks refs migrate --ref-format=reftable|files`.
- **Native Git LFS v1 client (`arks-remote::lfs`, `arks lfs`, E6):** canonical LFS v1 pointers,
  content-addressed `.git/lfs/objects/{aa}/{bb}/{oid}` streaming SHA-256 store, in-process
  `filter=lfs` clean/smudge + long-running `filter-process` (pkt-line v2), and Batch API + Basic
  Transfer client with zero external `git-lfs` subprocesses.
- **`arks serve` native Git LFS server endpoint (`arks-server::lfs`, E7):** `/info/lfs/objects/batch`,
  SHA-256-verified `PUT`/`GET /info/lfs/objects/<oid>`, and `/info/lfs/verify` behind existing
  `BasicAuthConfig` auth with `--no-lfs` opt-out.
- **`arks serve` embedded single-binary SSR Web UI (`arks-server::web_ui`, E8):** compile-time
  `include_str!` stylesheet, strict HTML escaping, `CSP: default-src 'self'; script-src 'none'`,
  repository/tree/blob/commits/commit/refs views, smart-HTTP coexistence, and `--no-web-ui` opt-out.

### Fixed

- **RubyGems Pending Trusted Publisher OIDC:** passes immutable account `owner: "255203"` to
  `rubygems/configure-rubygems-credentials@v2.2.0` in `.github/workflows/release.yml`.

## [0.1.2] - 2026-11-28

Completes Wave 1 (`E1`–`E4`) of the `v0.2.0` scope expansion and activates `RubyGems` (`arks`)
zero-token OIDC Trusted Publishing alongside `crates.io`, `PyPI`, `npm`, and GitHub Releases.

### Added

- **Worktree-free history replay (`arks replay`, E3):** pure-Rust in-memory commit replay supporting
  `--onto`, `--advance`, `--contained`, `--ref-action=update|print`, and fail-closed conflict exit
  `1` without mutating the working tree or `.git/index`.
- **Repository maintenance lifecycle (`arks maintenance`, E4):** `run`, `register`, `unregister`,
  `start`, and `stop` honoring `maintenance.lock`, `MAINT-005`/`PACK-005`/`MAINT-006` concurrency
  guards, and race-safe `incremental-repack`.
- **Native subtree management (`arks subtree`, E4):** pure-Rust `add`, `merge`, `split`, `pull`,
  and `push` with standard `git-subtree-dir`/`git-subtree-mainline`/`git-subtree-split` trailers
  and topological DAG projection.

### Fixed

- **RubyGems OIDC release workflow:** pinned `rubygems/configure-rubygems-credentials@v2.2.0` in
  `.github/workflows/release.yml` so `arks` platform gems publish cleanly via zero-token OIDC.

## [0.1.1] - 2026-11-28

Multi-registry OIDC Trusted Publishing release across GitHub Releases, GitHub Pages, `crates.io`
(18 workspace crates), `PyPI` (`arks-cli`), and `npm` (`@modootoday/arks` + 3 scoped platform
binary packages), plus Wave 1 expansion features E1 and E2.

### Added

- **Multi-registry OIDC distribution (D1–D6):** automated GitHub Pages docs
  (`https://modootoday.github.io/arks/`), `crates.io` 18-crate workspace publishing, `PyPI`
  `arks-cli` 3-OS PEP 427/600 wheels, scoped `npm` `@modootoday/arks` + `@modootoday/arks-{linux-x64,darwin-arm64,win32-x64}`
  with provenance, and `RubyGems` `arks` 3-OS platform gems.
- **OAuth 2.0 Device Flow (`arks auth login --web`, E1):** pure-Rust RFC 8628 Device Authorization
  Grant with HTTPS enforcement, `slow_down` backoff, and zero browser/subprocess spawning.
- **GitHub Actions CLI (`workflow`, `run`, `cache`, `variable`, `secret`, E2):** REST API v3
  leaves with pure-Rust NaCl/libsodium `crypto_box_seal` client-side secret encryption and
  zip-slip-safe artifact extraction.

## [0.1.0] - 2026-11-28

First tagged public binary release of `arks` (Option A: unsigned 3-OS GitHub Release archives +
`SHA256SUMS`; `publish = false` retained on workspace crates until crates.io OIDC publishing is
separately enabled by the owner).

### Added

- **Single native Rust binary (`arks`):** zero runtime dependency on stock `git` or `gh`, keeping
  the standard on-disk `.git` repository layout (CELIR not adopted / withdrawn).
- **Git CLI symmetry (pin `git 2.39.5`):** 1,852 / 1,852 options accepted across 185 commands and
  4,446 / 4,549 flag-corpus lines matching stock Git on stdout, exit code, and repository state
  with 0 unreasoned DIFFs (`.spec/evidence/20261128052500-final-pre-release-receipt/`).
- **Three CLI personalities (`git` | `gh` | `arks`):** drop-in alias/shim support (`alias git=arks`,
  `alias gh=arks`) plus unified `arks` surface.
- **Multi-session concurrency:** default product leases (`arks-lease`), high-concurrency
  worktree/ref-shard shape, and shared-index N-way contention support.
- **Git daemon symmetry (`arks daemon`):** 37 / 37 `Parity` options + 2 arks-only options
  (`Missing=0`), byte-identical `upload-archive`, syslog facility/priority, and Windows path/inetd
  support.
- **Independent forge client (`arks pr` / `issue` / `auth` / `milestone` / `ruleset` / …):**
  171 / 171 v1 rows verified in Docker clean-room (`Missing=0`, `Deferred=0`), including 6- and
  12-agent concurrent local forge journeys; GitHub-platform-only groups fail closed with exit 2.
- **Self-hosted server (`arks serve`):** smart/dumb HTTP wire, in-process OpenSSH-compatible SSH
  (ChaCha20-Poly1305), in-process rustls TLS, zero-downtime config rebind (SIGHUP on Unix,
  file-mtime reload on Windows), forge API, and server-side push ruleset enforcement.
- **Remote transports & credentials:** smart/dumb HTTP(S), SSH, `git://`, `--depth` shallow,
  `--filter=blob:none`/`tree:0`, proxy + custom CA trust anchors, `GIT_CONFIG_GLOBAL` precedence,
  per-ref `report-status` push tables, `receive-pack` ref discovery, OS credential stores, and
  OpenPGP / SSH / X.509 commit & tag signing.
- **Optional agent extension (`arks agent`):** LLM review/CEV workflows over plain HTTP and HTTPS
  through the shared `arks-net` TLS/proxy stack.
- **`agy` automated & parallel development governance:** task-scoped `agy/<lane>/<slug>` branch
  taxonomy, Two-Tier parallelism, Step 0 sweep, portable pre-push gate
  (`verify/scripts/agy-governance-check.py`), and advisory `agy-hygiene` CI workflow.

### Fixed

- `format-patch`: RFC 2047 Q-encoding for non-ASCII headers, 8-bit MIME declaration, zero-padded
  patch numbering past nine patches, `git shortlog`-style cover-letter wrapping, `--from`
  committer sender handling, and `In-Reply-To`/`References` threading.
- `push` / `arks-remote`: per-ref `report-status` tables matching `git push` (`! [remote rejected]`,
  `* [new branch]`, shortened source refs) and `GIT_CONFIG_GLOBAL` replacing user global config
  files per `git-config(1)`.
- `verify/scripts/run-symmetry-latest-inventory.sh`: restrict Git command inventory to built-in
  `git --list-cmds=main` with isolated config so third-party `git-*` binaries on `PATH` and user
  aliases do not cause false release-gate failures.
- `arks-hub` / `release.yml`: classify `gh 2.105.0` GitHub Event Streams preview (`event*`) as
  out-of-scope with explicit exit-2 refusal and enforce `block_hub_missing: true` on release tags.
