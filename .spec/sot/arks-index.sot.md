---
id: sot:root/arks-index
title: arks-index unit
status: active
created: 2026-11-08T10:05:00Z
updated: 2026-12-29T09:00:00Z
tags: [m3, unit, index, ring-2, sdir, sparse-index]
verify: manual
rel:
  governs: [crates/arks-index]
  depends_on:
    - sot:root/program-roadmap
    - plan:root/20261108090648
    - sot:root/git-compat-surface
    - sot:root/core-object-model
    - sot:root/lease-concurrency-intent
    - sot:root/crate-architecture
    - sot:root/arks-oid
    - sot:root/arks-hash
    - research:root/20261108071915
  evidence: [evidence:root/20261108191033]
---

# arks-index unit

Version 0.2.0. Unit SoT for Ring 2 Git index file read/write ([[plan:root/20261108090648]], M3 Phase R under [[sot:root/program-roadmap]] **v0.3.1**, extended for native `SDIR` sparse-index read/write). Formats from [gitformat-index](https://git-scm.com/docs/gitformat-index) via [[research:root/20261108071915]]. Path: `$GIT_DIR/index` per [gitrepository-layout](https://git-scm.com/docs/gitrepository-layout).

**Pre-restart caution:** host-only or pre-restart M3 index trees are **not** product-verified. M3 claims **index r/w** only — **not** full **G3** index-commit round-trip ([[sot:root/interop-test-matrix]]; full G3 waits for M5).

## Rule

1. **Public surface** MUST remain: `Index` (`read`, `read_path`, `write`, `write_path`), `IndexEntry`, `IndexExtension`, `IndexError`, `sort_entries`, `cmp_entries`, `entries_sorted`, and the documented entry flag constants (`CE_EXTENDED`, `CE_STAGEMASK`, `CE_VALID`, `CE_SKIP_WORKTREE`, `CE_INTENT_TO_ADD`, `MODE_SPARSE_DIR`).
2. **Claimed versions:**
   - **Read:** index versions **2, 3, and 4** (header `DIRC` + version + entry count; trailing hash checksum over content before the checksum; OID width follows repository object format via [[sot:root/arks-oid]] / [[sot:root/arks-hash]]). A trailing checksum that is wrong, or zeros in its place ([`index.skipHash`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexskipHash)), MUST NOT stop a reader. Only `fsck` compares it, for the indexes of all worktrees: it MUST name a wrong one and end with 128, and zeros are not wrong. Behind the last entry, an extension that does not fit into the file, and fewer bytes than an extension header has, MUST be left out without an error; an extension that a reader has to know MUST be refused. An index whose header is not sound MUST end a command with 128. One whose entries do not fit into the file MUST do so too, and arks does not go on with empty entries as git does; but `reset` of all paths, `reset --hard`, `checkout -f`, `switch -f` and `read-tree --reset` MUST take it for one without entries and write a new one. `reset --soft` does not need the entries: it MUST go on and leave the file as it is. An entry with an extended flag other than skip-worktree and intent-to-add MUST end every command that reads the index with 128, those too that would replace it. Entries out of order, or two for one merged file, MUST NOT stop a command that reads the index; `fsck` MUST name them and end with 128. `read-tree` without `-m`, and with `--empty`, does not need the present index and MUST NOT read it. A sound index of a kind that arks cannot read yet, or with a name that is not UTF-8, MUST be refused with 128 and a message that does not call it corrupt; the same commands MUST replace it, `reset --soft` MUST go on, and `fsck` MUST NOT report it. A command that would store such a name (`add` in each form, `stash push -u` and `-a`) MUST end with 128 before it changes anything, and name the file. An argument that is not UTF-8 MUST end every command with 128. No byte of the file may end a reader by a panic, or set the size of an allocation.
   - **Write:** an index keeps its version. One that is made anew, and one that `read-tree` makes without `-m`, has the version that `GIT_INDEX_VERSION` says, else [`index.version`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-indexversion), else 4 with `feature.manyFiles`, else **2**. A number that is no version is a warning and counts as 2. Version 2 becomes **3** when an entry is a sparse directory or needs the extended flags of gitformat-index. The checksum is written, or zeros in its place when `index.skipHash` is true, or when `feature.manyFiles` is and `index.skipHash` is not set. A value of these keys that git does not accept MUST end every command that reads the index with 128.
3. **Entries** MUST be ordered by path as unsigned bytes (`memcmp`) then stage, per gitformat-index. The crate MUST refuse to write unsorted entry lists; a command puts the entries of a damaged index in order before it writes.
4. **Extensions:** optional extensions whose signature starts with `A`–`Z` MAY be ignored when unknown on read (gitformat-index). `arks-index` MUST **refuse** split-index (`LINK`) and unknown mandatory lowercase extensions rather than silently expand or corrupt. Native **sparse-directory (`sdir`, `0x73646972`)** indices ARE supported per [gitformat-index](https://git-scm.com/docs/gitformat-index): the mandatory lowercase `sdir` marker MUST have zero payload bytes (`size == 0`, fail-closed on non-zero payload), every `mode == 0o040000` sparse-directory entry MUST end with `/`, have `stage == 0`, carry `CE_SKIP_WORKTREE`, and force index version `>= 3`; `Index::expand_sparse` and `Index::collapse_to_sparse` provide lossless callback-driven conversion without introducing Ring-3 store dependencies. Safe optional extensions MAY pass through on rewrite when the crate marks them passthrough-safe; do not invent new extension signatures. Extensions whose payload describes entries, directories, or byte offsets — cache tree `TREE`, untracked cache `UNTR`, fsmonitor `FSMN`, end-of-index `EOIE`, index-entry offset table `IEOT` — are **not** passthrough-safe: a rewrite MUST drop them (stock Git rebuilds them; a stale `TREE` makes Git read wrong trees and commit wrong content when arks and Git share one `.git`). Resolve-undo `REUC` and unknown optional extensions MAY pass through.
5. **L0 locks:** `write_path` MUST use exclusive `index.lock` (`create_new`), write payload, `sync_all`, rename over `index` — same short-lived exclusive pattern documented for Git index updates; cite layout + update-ref/index lock practice via [[research:root/20261108071915]] / [[sot:root/lease-concurrency-intent]] **L0**. **No L1+ lease API.** A command that writes the index MUST take this lock before it reads the index and before it changes a file or a ref, and end with 128 at once when another process has it. A command that only refreshes file times goes on without the lock: `update-index` reads on and ends with 128 when it would have to write; `status` and `diff` leave the index as it is and keep their status. `commit` reads the index, writes it and gives the lock back before the first hook, and reads it again after `pre-commit`. A commit that stages something itself, with `-a`, `-i`, `-p` or paths, does so in the lock file: it keeps the lock while the hooks and the editor run, tells them of the lock file in `GIT_INDEX_FILE` (with paths alone, of a `next-index-<pid>.lock` that has what the commit takes), and gives the lock the name of the index when the branch has moved. When it ends without a commit the index is as it was. Where the lock has to be open, while a hook, an editor or another program of the user runs, the index is read again afterwards. `reset` is the exception: it reads the index first, takes the lock then, and writes what follows from that reading. Any other write whose index was changed by another process since it was read MUST fail and change nothing; other file times alone are no change. A process that ends by a signal removes the locks that it made, and no others.
6. **Young entries** ([racy-git](https://git-scm.com/docs/racy-git)): an entry whose modification time is not older than the index file, in whole seconds, does not prove that its file is unchanged. A writer MUST look for such entries among those it takes over from the present index file, and write the size 0 for one whose file has other content, so that the next reader compares the content. A file that cannot be compared without a filter command or a change of its encoding keeps its entry as it is.
7. **Out of scope:** split-index (`LINK`); racy-git policy invention beyond documented fields; pack/protocol/CLI; remotes; CELIR; `gix`.

## Why

The index is the working-tree cache shared with stock Git. Isolating claimed version codecs and L0 `index.lock` in `arks-index` lets M3 prove byte-level r/w parity without pulling Wave L commit porcelain (full G3) into Phase R.

## Verification

1. Host (advisory): `CARGO_BUILD_JOBS=2 cargo test -p arks-index`.
2. Clean-room **index r/w** rows in `verify/matrices/matrix-m003-clean-room-refs-index.md` (portion toward G3; not full G3) vs in-image stock Git; carrying receipt: [[evidence:root/20261108191033]]. Host green alone is not product-verified ([[sot:root/product-verification-clean-room]]).
3. `spec check` clean for this SoT.
4. Workspace `cargo metadata` shows no `gix` edge on `arks-index`.
