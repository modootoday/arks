# Arks v2 (Core + Hub + Kinetic) Global Governance

- **Scoped Tool Priority (0 = `arks` in Opted-In Repositories):**
  In repositories that have opted into `arks` (`.arks/policy.toml` present, Kinetic Mode enabled via `arks init --kinetic` / `arks kinetic enable`, or when the user explicitly asks to use `arks`), use the `arks` CLI first for Git, forge (`arks pr`, `arks issue`, `arks auth`, `arks hub`, `arks agent`), and `v2` Kinetic operations (`arks kinetic`, `arks lane`, `arks bookmark`, `arks sl`, `arks draft`, `arks amend`, `arks absorb`, `arks stack`, `arks worktree`, `arks workspace`/`ws` incl. `--share-cache`, `arks sandbox`, `arks swarm`, `arks lease`, `arks revset`, `arks history`, `arks undo`, `arks ui`), falling back to `git`/`gh` only when unavailable or unsupported (note why fallback was required). In plain stock-Git repositories that have not opted into `arks` or Kinetic Mode, follow the repository's own `AGENTS.md`/`CLAUDE.md` and normal `git`/`gh` tooling without forcing `arks`.

- **Built-In Read-Only MCP Server:**
  This plugin exposes the built-in read-only `arks` MCP server (`arks mcp serve --stdio --read-only` in `mcp.json` and `mcp_config.json`) for safe, non-mutating repository, stack, lease, and PR state inspection.

- **Opt-In Kinetic Discipline & Standard `.git` Purity:**
  - Read-only Kinetic inspection (`arks sl`, `arks kinetic status`, `arks lane list`, `arks lane status`, `arks bookmark list`, `arks revset`, `arks conflict list`, `arks op log`, `arks help --json`) is safe on classic repositories and never mutates `.git/arks/kinetic/`.
  - Opt in explicitly per repo via `arks init --kinetic` or `arks kinetic enable` before running mutating Kinetic commands (`arks kinetic disable [--purge]` offers a lossless off-ramp).
  - `arks worktree add|remove|prune` mirrors `arks ws spawn --colocate` into `K-Journal` when Kinetic is enabled and stays a strict zero-sidecar Git-compat no-op when Kinetic is disabled. `--share-cache` on `arks ws spawn --cow` is opt-in only.
  - Never expose secrets or force-bypass guarded auto-snapshot size/secret fences.

- **Always-On Skill Routing (8 Built-In Skills):**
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
  - Multi-CLI plugin hooks (`hooks.json` for Antigravity `run_command`, `hooks/hooks.json` for Claude Code `Bash` via `${CLAUDE_PLUGIN_ROOT}`, `hooks/gemini-hooks.json` for Gemini CLI `run_shell_command` via `${GEMINI_EXTENSION_PATH}`, and Codex CLI shell matchers) resolve `scripts/arks-gap-hook.mjs` relative to the plugin install root and support optional fail-closed enforcement via `ARKS_HOOK_POLICY=enforce`.

- **Native Forge Coverage & Gap Capture Infrastructure:**
  - `arks` natively implements `run` (`list`/`view`/`watch`/`rerun`/`cancel`/`delete`/`download`), `workflow` (`list`/`view`/`run`/`enable`/`disable`), `api`, `release`, `cache`, `variable`, and `secret` (verify with `arks help --json` or `arks <cmd> --help` before falling back to `gh`).
  - Annotate intentional stock-Git verification checks with `# arks-oracle` (or use `git fsck`) so the fail-open `arks-gap-tracker` hook excludes oracle checks from fallback logging.
  - Read-only allowlisted `git`/`gh` commands (`status`, `grep`, `log`, `diff`, `pr view|list|checks`, GET `api`, `run list|view`) are rewritten to `arks` by `PreToolUse` ONLY in opted-in repositories (`[agent] rewrite_git_reads = true` in `.arks/policy.toml`, Kinetic Mode enabled, or `ARKS_AUTO_REWRITE=1`; set `ARKS_AUTO_REWRITE=0`, `[agent] rewrite_git_reads = false`, or `# arks-oracle` to bypass). Pipelines, redirects, command substitutions, and non-opt-in repositories exit silently with exit code `0` (`stdout` empty, emitting runtime-specific rewrite payloads only on `run_command` and Claude Code `Bash`). Opt in to native Rust usage/error logging via `ARKS_GAP_LOG=1`.
  - Scrubbed local gap observations append to `~/.local/state/arks/command-gaps.jsonl` and are verified/promoted to `.spec/sot/command-gap-ledger.csv` on `main` via `python3 -I verify/scripts/command-gap-ledger.py verify-local` and `promote`.
