---
id: sot:root/arks-policy-effects-and-multi-cli-hooks
title: Command effect introspection, repository workflow policy, and multi-CLI plugin hooks
status: active
created: 2026-12-09T00:16:00Z
updated: 2026-12-09T00:16:00Z
tags: [cli, policy, effects, help-json, hooks, plugin, claude-code, codex, gemini, antigravity, security]
verify: manual
rel:
  depends_on:
    - sot:root/arks-cli-personality-factory
    - sot:root/arks-built-in-agentic-skills
    - sot:root/public-surface
    - sot:root/language-english-only
---

# Command effect introspection, repository workflow policy, and multi-CLI plugin hooks

Version **0.1.0**. Normative design specification for:
1. Per-command and flag-sensitive effect introspection (`arks help --json` and `arks explain-effects`) so external command firewalls can classify `arks` commands uniformly alongside `git` (#762).
2. Repository-declared workflow policies (`.arks/policy.toml`) enforced fail-closed by the CLI (`arks policy show|check`, `CommandRegistry` dispatch, `Arks-Change-Id` / Kinetic publish gating) and reflected dynamically in `arks agent skills show|install|doctor` (#763).
3. Multi-runtime plugin hook manifests and optional enforcing mode across Antigravity (`run_command`), Claude Code (`Bash`, `${CLAUDE_PLUGIN_ROOT}`), Gemini CLI (`run_shell_command`, `${GEMINI_EXTENSION_PATH}`), and Codex CLI (`shell`, `shell_command`, `exec_command`, `local_shell`) (#764).

## 1. Command Effect Taxonomy & Introspection (#762, #787)

1. Canonical effect labels (subset per command or concrete invocation):
   - `read`: non-mutating inspection (`status`, `log`, `show`, `diff`, `sl`, `revset`, `help`, `explain-effects`, `policy`).
   - `worktree`: modifies working-tree files (`checkout`, `switch`, `restore`, `clean`, `merge`, `rebase`, `cherry-pick`, `revert`, `apply`, `lane apply|unapply`, `draft`, `next`, `prev`, `amend`, `absorb`, `ws`).
   - `index`: modifies staging index (`add`, `rm`, `mv`, `reset`, `update-index`, `read-tree`, `draft`, `next`, `prev`, `amend`, `absorb`, `undo`, `redo`).
   - `history-rewrite`: creates, rewrites, or drops commits (`commit`, `amend`, `absorb`, `split`, `fold`, `rebase`, `replay`, `cherry-pick`, `revert`, `filter-branch`, `lane commit|absorb`, `history reword`).
   - `ref-move`: creates or advances local refs (`branch`, `checkout -b|-B`, `switch -c|-C`, `tag`, `bookmark create|move|rename|track|untrack`, `update-ref`, `reset`, `push`, `lane push`, `stack submit|sync`, `undo`, `op restore|revert`).
   - `head-move`: moves, detaches, or reattaches `HEAD` (`checkout`, `switch`, `reset`, `commit`, `merge`, `rebase`, `cherry-pick`, `revert`, `draft`, `next`, `prev`, `amend`, `absorb`, `split`, `fold`, `compose`, `converge`, `undo`, `redo`, `op restore|revert`, `kinetic disable`, `swarm integrate`, `init`, `clone`) — distinct from `ref-move` (branch/tag refs) and `worktree` (working-tree files). Kinetic `HEAD` detach/reattach/move operations append a stock-Git-compatible `HEAD` reflog entry (#787).
   - `ref-delete`: deletes refs (`branch -d|-D`, `tag -d`, `bookmark delete`, `push --delete` / `:ref`, `remote rm`, `worktree remove`).
   - `remote-publish`: pushes objects, refs, or notes to a remote (`push`, `push --onto`, `lane push`, `stack submit`, `history sync` unless `--fetch-only`, `fabric sync`, `send-email`, `pr create|merge`, `release create`).
   - `discard`: discards uncommitted or unreferenced changes (`reset --hard`, `checkout --`, `restore`, `clean -f`, `stash drop|clear`, `undo`, `sandbox discard`, `kinetic disable --purge`).
   - `sidecar`: mutates `.git/arks/kinetic/` metadata or ephemeral workspaces (`kinetic enable|disable`, `lane`, `bookmark`, `sl --snapshot`, `ws`, `sandbox`, `swarm`, `lease`, `op`, `conflict resolve`). Bare `kinetic disable` performs a soft disable (materializes `@`, syncs `HEAD`/index, unpins `refs/arks/keep/*`, and preserves `.git/arks/kinetic/` and `.git/config` keys for lossless re-enable); `--purge` deletes `.git/arks/kinetic/` and removes the Kinetic `.git/config` keys (`transfer.hideRefs`, `log.excludeDecoration`, `notes.rewriteRef`, `notes.rewrite.{amend,rebase}`). Implicit Kinetic enablement on `ws spawn` / `sandbox fork` writes the exact same 5 `.git/config` keys as `kinetic enable` (#787).
   - `config`: writes repository or global configuration (`config`, `remote add|set-url|rename|remove`, `shim`, `completion --install`, `kinetic enable`, `init --kinetic`, `kinetic disable --purge`, `ws spawn`, `sandbox fork`).
2. `arks help --json` (`arks-cli-help/v1`) MUST add strictly additive fields while preserving all existing fields:
   - `commands[*].effects`: non-empty array of canonical effect labels for the base command.
   - `commands[*].effect_flags`: array of `{ flag, adds, summary }` entries documenting flags that elevate effect classes (`--force`, `-f`, `--force-with-lease`, `--onto`, `--kinetic`, `--purge`, `--snapshot`, `--hard`, `--delete`, `-d`, `-D`, `-b`, `-B`, `-c`, `-C`).
   - `commands[*].subcommand_tree[*].effects`: effect labels for each registered subcommand leaf.
3. `arks explain-effects [--json] -- <argv...>` emits `arks-explain-effects/v1` JSON (`command`, `effects`, `read_only`, `force`, `onto`, `remote`, `refs`, `creates_branch`, `kinetic_verb`, `flags`) for any concrete `arks`, `git`, or `gh` invocation without mutating repository state.

## 2. Repository Workflow Policy (`.arks/policy.toml`) (#763, #786, #789)

1. **Discovery & fail-closed parsing:** `RepoPolicy::discover(start)` walks upward from `start` to the repository root (stopping at the `.git` entry boundary) for `.arks/policy.toml`. Malformed TOML or unknown `trunk.mode` values MUST fail closed with a line-numbered parse error.
2. **Schema (`[trunk]`, `[refs]`, `[kinetic]`, `[kinetic.main_checkout]`, `[kinetic.workspace]`, `[workspace]`, `[worktree]`, `[override]`):**
   - `[trunk]`: `branch` (string, e.g. `"main"`), `mode` (`"lander" | "pr-squash" | "direct"`), `integrate` (optional `"linear" | "squash"` default for `arks swarm integrate`, #771), `attach_head` (optional bool governing whether `arks swarm integrate --onto <branch>` reattaches a detached `HEAD` onto `<branch>`, #786), `land_command` (optional command template executed by `arks land [<args...>]` with `ARKS_LAND=1`; under `trunk.mode = "lander"` + `ARKS_LAND=1`, fast-forward pushes targeting only `trunk.branch` with no force and no ref deletion are exempted from `trunk.mode` and `refs.protected`, #789).
   - `[refs]`: `protected` (string array of exact ref names, branch names normalized to `refs/heads/<name>`, or trailing `*` prefix globs), `forbid_force` (bool), `forbid_new_branches` (bool).
   - `[kinetic]`: `allow` (optional allowlist accepting `<verb>` or `<verb> <subcommand>`, canonicalizing `ws`/`workspace`), `deny` (optional deny list accepting `<verb>` or `<verb> <subcommand>`, taking precedence over `allow`, #789), `publish` (optional bool; `false` forbids publishing `refs/notes/arks/*` / `refs/arks/*` and disables `Arks-Change-Id` trailer injection), `require_lease` (optional bool; `true` disables unleased `ARKS_LANE` auto-attribution so concurrent shared checkouts require an active lease or explicit `arks lane assign`, #770), `draft_in_main_checkout` (optional `"allow" | "warn" | "deny"`, default `"allow"`; evaluated only in the shared main checkout `GitDirKind::DotGitDir` so `arks ws` linked worktrees stay permitted, #786).
   - `[kinetic.main_checkout]` and `[kinetic.workspace]`: optional checkout-scoped `allow` and `deny` lists (#789). Main checkout (`git_dir == common_dir` on `DotGitDir`) and linked worktree/workspace (`git_dir != common_dir`) apply their respective scoped `deny` (before global `kinetic.deny`) and scoped `allow` (when set, overriding global `kinetic.allow`).
   - `[workspace]`: `root` (optional repository-relative or external base directory for spawned CoW/physical workspaces, #773).
   - `[worktree]`: working-tree safety guards (#789): `forbid_discard` (bool; blocks `reset --hard`, `checkout -- <path>`, `checkout -f`, worktree-mutating `restore`, `clean -f`, mutating `stash`, and `switch --discard-changes`), `forbid_stage_all` (bool; blocks `add -A`/`-u`/`.`, `commit -a`), `forbid_no_verify` (bool; blocks `--no-verify` on `commit`/`push` and `-n` on `commit`/`merge`/`cherry-pick`/`am`).
   - `[override]`: audited operator override settings (#789): `enabled` (optional bool, default `true`), `allow_non_tty` (bool, default `false` so non-interactive agents cannot invoke `ARKS_POLICY_OVERRIDE`).
3. **CLI enforcement & lifecycle guards:**
   - Every mutating command dispatched by `CommandRegistry` checks the active `.arks/policy.toml` before execution and fails closed with exit code `1`, explicitly naming the violated policy key and any configured `land_command`. Read-only queries (`help`, `version`, `explain-effects`, `policy show|check`, `--help`, and read-only subcommands) remain allowed.
   - `arks init --kinetic` and `arks init-db --kinetic` MUST be classified as `kinetic_verb = "kinetic enable"` so `[kinetic]` rules cannot be bypassed (#789).
   - On repositories where Kinetic mode is not yet enabled, if `kinetic enable` is denied by `[kinetic]` policy, `ws spawn` and `sandbox fork` MUST fail closed under the same policy key instead of implicitly enabling `.git/arks/kinetic/` (#789).
   - Operator override: when `ARKS_POLICY_OVERRIDE="<reason>"` is set in an eligible session (interactive TTY unless `override.allow_non_tty = true`, and `override.enabled != false`), denied commands may proceed while appending an audit record (timestamp, actor, reason, argv, bypassed keys) to `<common_dir>/arks/policy-overrides.jsonl` and recording a `K-Journal` entry visible in `arks op log` when Kinetic is enabled (#789).
4. **Inspection, landing wrapper, & guard query:**
   - `arks policy show [--json]` displays the discovered `.arks/policy.toml` path and parsed rules.
   - `arks policy check [--json] -- <argv...>` evaluates concrete command arguments against the active policy and exits `0` when allowed or `1` when denied.
   - `arks land [<args...>]` executes `[trunk].land_command` with `ARKS_LAND=1` (#789).
5. **Policy-aware skills:** `arks agent skills show|install|doctor` (unless `--no-policy` is passed) discovers `.arks/policy.toml` from the working directory (for `show` and project-scope `install`/`doctor`) and renders an `## Active Repository Policy (.arks/policy.toml)` guidance banner immediately after YAML frontmatter so skill guidance aligns with repository governance (for example, directing `stacked-pr` and `kinetic-stack-push` to use `land_command` in `lander` repositories).

## 3. Runtime-Neutral Default Distribution & Optional Multi-CLI Hooks (#764, #835, #836)

1. The default plugin distribution ships **runtime-neutral surfaces only**: the read-only MCP server (`arks mcp serve --stdio --read-only`), `.agents/skills` (`arks agent skills install`), and the neutral opt-in `rules/AGENTS.md` block. Repository policy enforcement without per-runtime hooks uses `arks policy check --json -- <argv...>` directly.
2. Per-runtime hook manifests and `scripts/arks-gap-hook.mjs` live exclusively in the optional, separately versioned `contrib/runtime-hooks/` package (never bundled by default at repository root):
   - Antigravity: `contrib/runtime-hooks/antigravity/hooks.json` (`PreToolUse`/`PostToolUse`, `matcher: "run_command"`, `node ./scripts/arks-gap-hook.mjs`).
   - Claude Code: `contrib/runtime-hooks/claude-code/hooks.json` (`PreToolUse`/`PostToolUse`, `matcher: "Bash"`, `node "${CLAUDE_PLUGIN_ROOT}/scripts/arks-gap-hook.mjs"`).
   - Gemini CLI: `contrib/runtime-hooks/gemini-cli/hooks.json` (**`BeforeTool`/`AfterTool`**, `matcher: "run_shell_command"`, `node ./scripts/arks-gap-hook.mjs`, supporting advice, gap logging, and `ARKS_HOOK_POLICY=enforce` only — no command rewrite payload).
   - Codex CLI: documented hook registration pointing directly to `contrib/runtime-hooks/scripts/arks-gap-hook.mjs`.
3. `contrib/runtime-hooks/scripts/arks-gap-hook.mjs` normalizes `BeforeTool` / `PreToolUse` and `AfterTool` / `PostToolUse`, matches shell execution tools (`run_command`, `Bash`, `shell`, `shell_command`, `exec_command`, `local_shell`, `run_shell_command`), keeps read-only command rewriting **OFF by default everywhere** (including in Kinetic-enabled repositories; enabled only on explicit `ARKS_AUTO_REWRITE=1` or `[agent] rewrite_git_reads = true` in `.arks/policy.toml`, emitting rewrite payloads only for `run_command` and `Bash`), and applies optional fail-closed policy enforcement when `ARKS_HOOK_POLICY=enforce` (or `strict`) is set.
