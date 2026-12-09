# Arks v2 (Core + Hub + Kinetic) Optional Rules Block

Include this optional block in repositories using `arks` (or install skills alone via `arks agent skills install` into `.agents/skills`).

- **Built-In Read-Only MCP Server:**
  Register the read-only `arks` MCP server (`arks mcp serve --stdio --read-only` in `mcp.json` and `mcp_config.json`) for safe, non-mutating repository, stack, lease, and PR state inspection.

- **Opt-In Kinetic Discipline & Standard `.git` Purity:**
  - Read-only Kinetic inspection (`arks sl`, `arks kinetic status`, `arks lane list`, `arks lane status`, `arks bookmark list`, `arks revset`, `arks conflict list`, `arks op log`, `arks help --json`) is safe on classic repositories and never mutates `.git/arks/kinetic/`.
  - Opt in explicitly per repo via `arks init --kinetic` or `arks kinetic enable` before running mutating Kinetic commands (`arks kinetic disable [--purge]` offers a lossless off-ramp).
  - `arks worktree add|remove|prune` mirrors `arks ws spawn --colocate` into `K-Journal` when Kinetic is enabled and stays a strict zero-sidecar Git-compat no-op when Kinetic is disabled. `--share-cache` on `arks ws spawn --cow` is opt-in only.
  - Never expose secrets or force-bypass guarded auto-snapshot size/secret fences.

- **Built-In Workflow Skills (`.agents/skills`):**
  1. `parallel-lane`: inspect open PRs (`arks fetch origin` + `arks pr list --state open`) before branching; claim disjoint files or stack onto peer PRs on shared/hot files (`Cargo.toml`, `package.json`, lockfiles, routers, registries); on `v2.x`, pick single-directory `arks lane` (`ARKS_LANE=<name>`, `arks lease acquire --lane <name>`) for disjoint same-checkout edits vs `arks ws spawn --cow --profile <name> --share-cache` for isolated builds.
  2. `stacked-pr`: split multi-layer changes bottom-up (`<= 300-400` net lines) with `--base <parent>` and `Depends on #<PR>`, restacking with `arks rebase --onto` and `arks push --force-with-lease`; on `v2.x`, drive stacks via `ChangeUid`-tracked `arks bookmark` and `arks lane commit` / `arks lane push`.
  3. `change-id`: keep one stable `Arks-Change-Id: chg-<8-16 hex>` footer per logical commit across amend/rebase/restack (`arks log -n 5 --format="%h %s %(trailers:key=Arks-Change-Id,valueonly,separator= )"`).
  4. `merge-order`: merge PR stacks base-first (green CI required) and restack child PRs onto `origin/main`.
  5. `kinetic-flow`: manage Kinetic daily stacks (`arks sl`, `draft`, `amend --to`, `absorb`, single-path `arks lane`, `ChangeUid`-tracked `arks bookmark`, non-blocking `conflict list/inspect`, `history status/export/sync`), and ALWAYS run `arks undo --preview` before rolling back state.
  6. `kinetic-workspaces`: isolate concurrent agents with single-path `arks lane`, `arks workspace spawn --in-memory`, `--cow --profile [--share-cache]`, or unified `arks worktree`/`arks ws --colocate`, and coordinate shared paths using `arks lease acquire --lane <name>` / `check` / `release --json`.
  7. `kinetic-swarm`: fork speculative sandboxes (`arks sandbox fork/eval/promote`), integrate waves atomically (`arks swarm integrate --onto`), and query graph/attestations via `arks revset`.
  8. `kinetic-stack-push`: ship disjoint changes contention-free with `arks push origin --onto main` or `arks lane push <name> --onto main`, sync stacked PRs via `arks stack submit|sync|status` and `arks sl --live`, recover drafts with `arks kinetic fabric`, and inspect unified lanes/worktrees/workspaces in `arks ui --no-open`.

- **Non-Negotiable Safety:**
  Never force-push `main`, `v1.0`, `v2.0`, or release branches, and never stage unrelated dirty paths owned by sibling sessions.

- **Repository Workflow Policy (`.arks/policy.toml`) & Command Effects:**
  - When `.arks/policy.toml` exists in the repository, follow its `[trunk]`, `[refs]`, and `[kinetic]` rules (`arks policy show --json` to inspect, `arks policy check --json -- <argv...>` to pre-check, `arks explain-effects --json -- <argv...>` or `arks help --json` to classify command effects). `arks agent skills show|install` automatically reflects the active policy.
  - Optional per-runtime hook wrappers live separately under `contrib/runtime-hooks/` (default plugin distribution installs no runtime hooks and never rewrites shell commands by default).

- **Native Forge Coverage:**
  - `arks` natively implements `run` (`list`/`view`/`watch`/`rerun`/`cancel`/`delete`/`download`), `workflow` (`list`/`view`/`run`/`enable`/`disable`), `api`, `release`, `cache`, `variable`, and `secret` (verify with `arks help --json` or `arks <cmd> --help`). Opt in to native Rust usage/error logging via `ARKS_GAP_LOG=1`.
