# Changelog

All notable changes to `arks` are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and releases adhere to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Changes slated for future `2.x` maintenance releases will be recorded here.

### Fixed

- `status`, `diff`, `describe --dirty`, `commit`, `reset`, `checkout <branch>`, `switch`, `stash`, `rebase`, `cherry-pick` and `revert` write the new times of unchanged files into the index, as git does, so that the next command need not read these files again. The first three go on without a word when they cannot take `index.lock`. `status --no-optional-locks`, `GIT_OPTIONAL_LOCKS=0` before `status` and `diff.autoRefreshIndex=false` before `diff` leave the index alone (`#1658`).
- `clean` keeps a tracked file, and a submodule, whose name on the disk differs from the one in the index only in upper and lower case, when `core.ignoreCase` is true, as with git. `init` sets it on Windows and macOS. Before, `clean -f` deleted such a file with its edits (`#2096`).
- `apply`, `add -p`, `checkout -p`, `restore -p` and `stash push -p` compare a patch with the lines as the index has them and write the file as a checkout does, with `core.autocrlf` or an `eol` attribute too, as with git. An unchanged file was offered as changed, or refused, or written with other line ends (part of `#1164`).
- An edited hunk in `add -p`, `commit -p`, `stash -p`, `reset -p`, `checkout -p` and `restore -p` is checked before anything is written, and git's question follows when it does not fit. It was taken without a word, and lines of the file were lost (`#2091`).
- `apply` takes `\ No newline at end of file` for a line that has a line end only at the last line of a hunk, as git.
- `reset --hard`, `checkout -- <file>`, `checkout .` and `restore <file>` leave a file alone that the index knows as unchanged, as git, so that it keeps its time. They wrote every file again.
- `checkout`, `switch`, `merge`, `cherry-pick`, `revert`, `rebase`, `pull`, `am`, `stash apply` and `rm` keep a file whose line ends were changed when `core.autocrlf` or the `eol` attribute makes both forms the same content, as with git: a file with another size than the index records is an edited one. They wrote over it or deleted it. `status`, `ls-files -m` and `describe --dirty` show it, and `stash` and `--autostash` set it aside.
- A file takes the place of a submodule in `switch`, `checkout`, `merge`, `cherry-pick`, `revert`, `rebase`, `reset --keep` and `reset --merge`, as with git. The directory of the submodule goes with everything in it, also untracked files and a repository of its own. These commands had refused. In a sparse checkout the directory of a submodule outside of the patterns stays, with a warning (part of `#2090`).
- `reset --hard` in a sparse checkout makes the directory of an unmerged submodule outside of the patterns and leaves its entry unmarked, as with git (part of `#2090`).
- `merge`, `cherry-pick`, `revert` and `stash pop` put a submodule in the place of a file that has no edits. They ended with `File exists` after other files were written. An untracked file in the place of a new submodule is refused before anything is written (part of `#2090`).
- `reset --keep` gives the index the content of the commit for every path, as git-reset(1) says: what was staged for a path that both commits have the same becomes an unstaged change, and a new staged file becomes untracked. The files stay. Before, both stayed staged (part of `#2090`).
- `read-tree -m`, with and without `-u`, and `apply --index`, `--check --index` and `--3way` stop at a file whose entry has no size and time, as after `read-tree HEAD`, until `update-index --refresh` has recorded it, as with git. They compared its content and went on.
- After `restore -s <commit> <file>`, with the old content and time put back in the same second, `read-tree -m -u`, `apply --index`, `reset --keep`, `reset --merge` and `checkout-index` took the file as the one in the index and went on. They end as with git now (part of `#1195`).
- `restore -s <commit> <file>` leaves the size and times of the file in the index when it writes another content, as with git. A command that needs an up-to-date file refused it, also when the old content was put back with its time and `core.checkStat=minimal` with `core.trustctime=false` was set.
- `checkout-index` no longer takes a file as up to date when the index has no size and time for it, as after `read-tree HEAD`: `-f -u` writes and records it, and without `-f` it says `already exists, no checkout`. A `checkout-index -u` that ends with an error leaves the index as it was (part of `#1741`).
- `add` reads its path arguments with the module of `rm`, `checkout` and `restore`. `--literal-pathspecs` and the three options beside it work, `:(icase)`, `:(attr:...)` and `:` are taken, `'*/'` is refused, `'[x].c'` stages `x.c` also when there is a file `[x].c`, and exclusions alone are about the whole work tree (part of `#1359`).
- `cherry-pick --abort` and `revert --abort` end with 128 and change nothing when they have to write a file that the index has no record of, for example after `read-tree HEAD`. They went on and dropped what was staged beside it.
- `reset -- <path>` and `reset <commit>` keep the size and the times of the files in the index, and record each file that has the content of its entry, unless `--no-refresh` is given. Every file that `reset` had named counted as edited for `diff-files`, `reset --keep` and `reset --merge` until `update-index --refresh` (part of `#1741`).
- A Kinetic command that scans the work tree finds an edit also when another command writes the index at that moment. It took the time of the later index for that of the one it had read.
- `ws exec --commit` and `sandbox commit` wait up to five seconds for a command that writes the index of the workspace, and end before a commit is made when its lock stays. `ws exec --commit` had made the commit and then ended with 128, and `sandbox commit` with 0; the index kept the content from before.
- `sandbox commit` of a workspace with a directory commits the files of the directory also after `ws exec`, and `sandbox write` writes into it. An edit made in the directory was not in the commit, with status 0 and `Committed sandbox`, and the directory did not follow; the edit stayed on the disk. The commit goes on the branch and the commit that the directory is at, and keeps the files outside of a sparse checkout. Files that `.gitignore` names stay out, and with `core.autocrlf` CR LF is stored as `add` stores it.
- `sandbox promote`, also over MCP, ends with an error when the directory of the workspace has edits that are not committed, or a commit that would not be promoted, and names them. It had deleted them with the directory and ended with 0. `--force` still does that. `sandbox promote` of a workspace in memory refuses in the same way (`#2099`). Over MCP it no longer promotes an edit of `ws exec` that was taken back in the directory.
- The first `sandbox commit` of a workspace with a directory takes over what `sandbox write` of 2.2.5 and before left out of the directory, and ends with an error over a file that was changed in the directory too.
- `ws remove` without `--force` ends with 1 and names the files when a workspace in memory has edits that are not committed. It had dropped them and ended with 0.
- `sandbox fork` ends with 1 before it makes anything when a workspace of one of the names exists, or, with `--cow`, a directory of that name that is not empty. It had replaced the sandbox and dropped its edits. To fork again under the same prefix, `sandbox discard` the old ones first, or give another `--prefix`.
- `pull --rebase`, and the undoing of a `rebase`, find an edit in a file marked with `--skip-worktree` or `--assume-unchanged` also when another command writes the index at that moment, and `commit --dry-run -a`, `-p` and `<path>` list an edit then. They took the time of the later index for that of the one they had read, and an edit as old as the entry could pass for no change.
- `read-tree --reset -u` with two or three trees keeps an edited file outside of a sparse checkout whose entry does not change, and goes on beside an untracked directory in the place of a file outside. With `sparse.expectFilesOutsideOfPatterns` it keeps the files outside. As with git; it deleted these edits or ended with 128.
- `core.checkStat` in the `config.worktree` of a linked work tree counts only with `extensions.worktreeConfig`, as with git. Without it, a command that writes files could take an edited file for an unchanged one (`#1196`).
- `core.fileMode` in the `config.worktree` of a linked work tree counts there with `extensions.worktreeConfig`, as with git: `checkout`, `merge`, `cherry-pick`, `read-tree -m -u`, `reset --keep` and `reset --merge` stop at a changed execute bit, and `status`, `diff`, `commit -a`, `stash` and `add` see it (part of `#1196`).
- `config.worktree` of a linked work tree counts for every command only with `extensions.worktreeConfig`, as with git; the files of a clone or a new work tree are written by the same settings (part of `#1196`).
- With `extensions.worktreeConfig`, every command reads the settings of the work tree that it runs in, and not those of the main one, as with git. `core.autocrlf` and `core.symlinks` decide there whether `checkout`, `merge` and `cherry-pick` stop at a changed file (`#1198`, part of `#1196`).
- `commit -a`, `commit -i`, `commit -p` and `commit <path>` keep `index.lock` until the branch has moved, and their hooks and their editor get the lock file in `GIT_INDEX_FILE`, as with git. A `commit -p` that a hook or an empty message stops leaves the index as it was; arks had left the chosen parts staged (part of `#1946`). A hook that unsets `GIT_INDEX_FILE` and calls `add` gets git's error beside such a commit, where arks had staged the file.
- `commit` writes the index before `pre-commit` runs, and not after it. Without an index file it makes one, as git does.
- The editor of a commit message starts at the top of the work tree and gets `GIT_PREFIX` and `GIT_INDEX_FILE`, as with git. It had started in the directory of the caller.
- `commit` and `stash` name an index that cannot be read before they name a lock of another command, and `stash` ends with 128 then, not with 1.
- With `index.skipHash`, or `feature.manyFiles` without it, a written index has zeros in the place of its checksum, as with git. A value of these keys that is no boolean ends every command that reads the index with 128 (`#1993`).
- An index that is made anew has the version of `GIT_INDEX_VERSION`, `index.version` or `feature.manyFiles`, and one that is there keeps its version, 4 as well, as with git. arks wrote version 2 always. A value of `index.version` that is no number ends every command that reads the index with 128 (`#1993`).
- `read-tree <tree>` and `read-tree --empty` replace an index that cannot be read, as with git. They had ended with 128 (`#1993`).
- `fsck` names an index whose entries are out of order or double and ends with 128, as with git. `rm --cached` and `checkout -b` write such an index in order; they had ended with 128 (`#1993`).
- `checkout -- <path>` and `restore <path>` leave the file of an entry marked with `--skip-worktree` alone. An edit there was overwritten. Another version from a tree and `--ignore-skip-worktree-bits` still replace it, as in git (`#1459`).
- `checkout -- <pathspec>` and `restore <pathspec>` read their arguments as git does. `a.txt/` no longer overwrites an edit in the file `a.txt`; patterns, `:(...)` magic, exclusions and `--literal-pathspecs` with the three options beside it work, and every argument that names no file is told before anything is written (part of `#1358`, part of `#1359`).
- `restore --no-worktree <path>`, `restore --no-staged <path>` and `reset -N --hard` end with 128 and write nothing, as with git. They overwrote edited files. `-p` no longer ignores options that git refuses beside it (`#2084`).
- In a sparse checkout, `sparse-checkout disable` and new patterns keep edited files, files with another mode and files that cannot be read.
- `sparse-checkout` commands that write files run `filter.<name>.smudge` (`#1252`).
- In a sparse checkout, `reset --hard`, `checkout -f`, `switch -f`, `stash` and others leave an untracked file or directory outside of the patterns alone when its path is missing from the index. They wrote the committed file over it or removed it, with status 0 (`#1665`).
- In a sparse checkout, `switch`, `checkout`, `merge`, `cherry-pick`, `rebase` and `reset --keep` go on when something stands in the place of a new file or submodule outside of the patterns, and leave it alone, as with git. They ended with an error over an untracked file. `reset --hard` leaves a file in the place of such a submodule, too. `stash pop` and `stash apply` end with an error over such a file, also an ignored one, and with `--index` they leave it alone.
- `switch`, `checkout`, `merge`, `rebase`, `cherry-pick` and `stash pop` end with an error over a file with the mark of `update-index --assume-unchanged` that was touched since, as with git. They wrote over it when its content was the committed one. `reset --merge` ends with an error over a file that came back outside of a sparse checkout. `reset --hard` and `switch -f` go on when the directory of a marked submodule is there.
- In a sparse checkout, a `merge` that ends with an error over staged changes marks the staged files outside of the patterns with the skip-worktree bit, as with git.
- `switch`, `checkout`, `merge` by fast-forward and `reset --keep` replace a file by a submodule. They ended with `object not found` after other files were written, or wrote the text of the submodule's commit into the file (part of `#2090`).
- `switch`, `checkout` and `merge` by fast-forward go on when a staged file below the place of a new file or submodule is not in the work tree, as with git: it stays staged, and the new one is left out of the index. They ended with an error, or the index had a file and a directory of one name. `reset --keep` gives it up, and the path has its entry.
- `switch`, `checkout` and `merge` by fast-forward end with an error over an untracked file or link in the place of a new submodule, as with git, and an ignored one gives way. They went on with status 0 and left it there.
- `reset --merge` to another commit ends with an error over a file that the index has no record of, as with git. It dropped what was staged beside it. In a sparse checkout, `reset --keep` and `reset --merge` leave such a file outside of the patterns in the work tree.
- In a sparse checkout, a file in the place of a submodule outside of the patterns stays when `switch`, `checkout`, `merge`, `cherry-pick`, `rebase`, `stash pop` or `reset --keep` move the submodule, as with git. It was removed. `reset --merge` from a submodule to a file leaves the ignored files in the submodule's directory.
- `commit <path>` passes over a file marked with `--skip-worktree` and commits the other files that are named. It ended with 1 and the words for a sparse checkout.
- The patterns of a sparse checkout are read as git reads them: the last line that matches decides, only a file of cone lines is a cone, a missing file leaves nothing outside and an empty one everything. Files inside of the patterns no longer leave the work tree, and the settings go into `config.worktree`, so that a linked work tree has its own (`#1635`).
- Two commands that change the index at the same time no longer drop each other's change while both end with status 0: `add`, `rm`, `mv`, `restore`, `checkout`, `switch`, `apply`, `stash`, `merge`, `rebase`, `cherry-pick` and the others take `index.lock` before they read the index. `reset` reads the index first and takes the lock then. Beside a lock of another command they end with git's words and status, before a file, a ref or the index has changed (`#1737`).
- A Kinetic command that writes the index waits up to five seconds for `index.lock`, so several of them can run at once in one work tree. What another command stages meanwhile stays staged. A lock that stays ends the command, with a message that names the file, before `HEAD` or a file of the work tree has changed. A signal that ends such a command leaves no lock. The Git commands do not wait (`#1737`).
- Several `arks op restore` at once in one work tree run one after the other. Some ended with 1, and the index could be left with the entries from before (`#1737`).
- `update-index` ends with 128 and git's words when its output cannot be written, not with 0. The files are staged, as in git (`#1737`).
- `update-index` stages an edited file, or ends with an error, also when another command writes the index at the same time (part of `#1737`).
- `reset --merge <commit>` in a repository without an index keeps an edited file and ends with 128, as git does. It replaced the file and ended with 0 (`#1737`).
- An index with zeros in place of its checksum, as `index.skipHash` and `feature.manyFiles` leave it, or with a wrong checksum no longer stops a command. `fsck` names a wrong one and ends with 128, as git does (part of `#1993`).
- An index that was cut behind its last entry, or that has a broken extension there, is read again. `reset`, `reset --hard`, `checkout -f`, `switch -f` and `read-tree --reset` make a new index when the old one was cut inside an entry. `reset --soft` leaves such a file as it is and ends with 0. Every other command ends with 128 when it cannot read the index, not with 1, and `fsck` does so too (part of `#1993`).
- An index entry with an extended flag that git does not know ends every command with 128, as in git. `reset --hard` replaced such an index (part of `#1993`).
- `reset`, `reset --hard`, `checkout -f`, `switch -f` and `read-tree --reset` write a whole index in the place of a split index of git, or of an index with a name that is not UTF-8, and `reset --soft` leaves it as it is. The other commands say that arks cannot read it yet, and no longer call it corrupt.
- `reset --hard`, `checkout -f`, `switch -f` and `stash` work in a SHA-256 repository. 2.2.5 ended them with 1 when the new index was written and files of the old commit were deleted already, and `HEAD` had not moved.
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
- **Files of a branch below a commit without common history (`crates/arks-server/`, `crates/arks-kinetic/`, #1903):**
  - `POST /api/v1/kinetic/commit` with a `base_rev` that does not exist is `404` now, and nothing moves. Before, the answer was `201`, and the new tip had only the files of the request. A `base_rev` that is not a commit is `400`. Without a `base_rev` the commit stands on the target branch, or on `HEAD` when that branch is new; the first commit of a new repository needs no base.
  - A commit without a parent that is brought onto a branch keeps the files of the branch and adds its own, as `git rebase --root --onto` does; the same file with other contents is a conflict. This holds for `arks push --onto` from another history, a rebase in the graph, and the second of two first commits at the same moment. Before, all other files of the branch were missing from the new tip.
  - Way back for a tip that was made this way: its parent has the files. `git reset --hard <commit>~1`, or `git revert <commit>` on a branch that others use.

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
