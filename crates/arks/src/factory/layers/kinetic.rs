//! `KineticLayer` — native `arks`-personality Kinetic v2.0 commands & flag extensions.
//!
//! Single declarative source of truth for all Kinetic commands, aliases (`workspace`/`ws`),
//! universal umbrella forwarding (`arks kinetic <cmd>`), unified `lease`, and Git flag
//! extensions (`init --kinetic`, `clone --profile`, `push --onto`, `log --smart`, `log -r`).
//!
//! Strictly inactive under `Personality::Git` and `Personality::Gh`.

use crate::cmd::{kinetic, lease};
use crate::error::CliError;
use crate::factory::core::{
    ARKS_ONLY, CommandDomain, CommandLayer, CommandMeta, CommandTier, FlagArity, FlagExtensionMeta,
    FlagSpec, FnCommand, FnFlagExtension, HelpMode, LayerId, SubcommandMeta, cli_result_to_exit,
    cli_result_to_exit_with_json, wants_help_flag, wants_json_flag,
};
use crate::factory::registry::CommandRegistryBuilder;
use std::process::ExitCode;

const fn fl_bool(long: &'static str, short: Option<char>, summary: &'static str) -> FlagSpec {
    FlagSpec {
        long,
        short,
        arity: FlagArity::Bool,
        summary,
    }
}

const fn fl_val(
    long: &'static str,
    short: Option<char>,
    val: &'static str,
    summary: &'static str,
) -> FlagSpec {
    FlagSpec {
        long,
        short,
        arity: FlagArity::Value(val),
        summary,
    }
}

const JSON_ONLY_FLAGS: &[FlagSpec] = &[fl_bool("--json", None, "Emit structured JSON output")];

const KINETIC_DISABLE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--branch",
        Some('b'),
        "name",
        "Materialize active @ onto branch",
    ),
    fl_bool("--detach", None, "Leave HEAD detached at active @"),
    fl_bool(
        "--purge",
        None,
        "Remove .git/arks/kinetic/ sidecar directory",
    ),
    fl_bool(
        "--abandon-drafts",
        None,
        "Abandon integrated draft commits after landing",
    ),
    fl_bool(
        "--gitlink-ff",
        None,
        "Fast-forward linear submodule gitlink advances using submodule commit ancestry",
    ),
    fl_bool(
        "--allow-conflicts",
        None,
        "Allow disabling with unresolved conflicts",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const KINETIC_GC_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--retain",
        None,
        "n",
        "Number of recent journal operations to retain",
    ),
    fl_bool("--force", None, "Force compaction regardless of threshold"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const KINETIC_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "enable",
        aliases: &[],
        summary: "Initialize .git/arks/kinetic/ Kinetic mode in this repository",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "disable",
        aliases: &[],
        summary: "Materialize stack and return cleanly to classic Git",
        flags: KINETIC_DISABLE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "status",
        aliases: &[],
        summary: "Show Kinetic mode status, @, journal heads, DAG, and leases",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "gc-journal",
        aliases: &[],
        summary: "Compact K-Journal and prune unreachable metadata",
        flags: KINETIC_GC_FLAGS,
        subcommands: &[],
    },
];

const SL_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--revset",
        Some('r'),
        "expr",
        "Filter Smartlog graph by revset expression",
    ),
    fl_bool("--all", None, "Include all visible commits"),
    fl_bool(
        "--snapshot",
        None,
        "Force working-copy snapshot before rendering",
    ),
    fl_bool("--live", None, "Overlay live forge pull-request status"),
    fl_val(
        "--remote",
        None,
        "name|url",
        "Remote name or URL for live status",
    ),
    fl_val("--provider", None, "provider", "Forge provider name"),
    fl_val("--repo", None, "owner/repo", "Forge repository slug"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const DRAFT_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--message",
        Some('m'),
        "msg",
        "Commit message for the draft revision",
    ),
    fl_val("--intent", None, "summary", "Declarative intent summary"),
    fl_val("--task", None, "id", "Task identifier metadata"),
    fl_val("--agent", None, "session", "Agent session identifier"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const AMEND_FLAGS: &[FlagSpec] = &[
    fl_val("--to", None, "rev", "Target ancestor revision to amend"),
    fl_val("--message", Some('m'), "msg", "Updated commit message"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const ABSORB_FLAGS: &[FlagSpec] = &[
    fl_bool(
        "--dry-run",
        Some('n'),
        "Preview hunk routing without mutating commits",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SPLIT_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--rev",
        Some('r'),
        "rev",
        "Revision to split (defaults to @)",
    ),
    fl_bool(
        "--interactive",
        Some('i'),
        "Launch interactive hunk/path splitter",
    ),
    fl_val(
        "--paths",
        None,
        "p1,p2",
        "Comma-separated paths for the first revision",
    ),
    fl_val(
        "--message",
        Some('m'),
        "msg",
        "Commit message for the first revision",
    ),
    fl_val(
        "--second",
        None,
        "msg",
        "Commit message for the second revision",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const FOLD_FLAGS: &[FlagSpec] = &[
    fl_bool("--interactive", Some('i'), "Launch interactive fold picker"),
    fl_val(
        "--from",
        None,
        "rev",
        "Source revision to fold (defaults to @)",
    ),
    fl_val(
        "--into",
        None,
        "rev",
        "Destination revision (defaults to parent)",
    ),
    fl_val("--message", Some('m'), "msg", "Combined commit message"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const UNDO_FLAGS: &[FlagSpec] = &[
    fl_bool(
        "--preview",
        Some('n'),
        "Preview rollback without mutating state (also `--dry-run`)",
    ),
    fl_bool("--dry-run", None, "Alias for `--preview`"),
    fl_bool(
        "--interactive",
        Some('i'),
        "Interactively choose operation to restore",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const OP_LOG_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--limit",
        Some('n'),
        "n",
        "Maximum number of journal entries to show",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const OP_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "log",
        aliases: &[],
        summary: "List K-Journal operation history",
        flags: OP_LOG_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "restore",
        aliases: &[],
        summary: "Restore repository view to a prior operation ID",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "revert",
        aliases: &[],
        summary: "Revert the effect of a specific operation ID",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
];

const CONFLICT_RESOLVE_FLAGS: &[FlagSpec] = &[
    fl_bool("--ours", None, "Resolve conflict using our side"),
    fl_bool("--theirs", None, "Resolve conflict using their side"),
    fl_val("--message", Some('m'), "msg", "Resolution commit message"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const CONFLICT_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "list",
        aliases: &[],
        summary: "List commits containing unresolved algebraic conflicts",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "inspect",
        aliases: &[],
        summary: "Inspect algebraic conflict details for a revision",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "resolve",
        aliases: &[],
        summary: "Record conflict resolution and auto-restack descendants",
        flags: CONFLICT_RESOLVE_FLAGS,
        subcommands: &[],
    },
];

const STACK_SUBMIT_FLAGS: &[FlagSpec] = &[
    fl_val("--remote", None, "name|url", "Target remote name or URL"),
    fl_val("--provider", None, "provider", "Forge provider name"),
    fl_val("--api-base", None, "url", "Override forge API base URL"),
    fl_val("--repo", None, "owner/repo", "Forge repository slug"),
    fl_val("--trunk", None, "branch", "Trunk branch name"),
    fl_val("--token", None, "token", "Authentication token"),
    fl_bool(
        "--no-push",
        None,
        "Update metadata without pushing branches",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const STACK_SYNC_FLAGS: &[FlagSpec] = &[
    fl_val("--remote", None, "name|url", "Target remote name or URL"),
    fl_val("--provider", None, "provider", "Forge provider name"),
    fl_val("--api-base", None, "url", "Override forge API base URL"),
    fl_val("--repo", None, "owner/repo", "Forge repository slug"),
    fl_val("--trunk", None, "branch", "Trunk branch name"),
    fl_val("--token", None, "token", "Authentication token"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const STACK_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "submit",
        aliases: &[],
        summary: "Push and open/update stacked pull requests",
        flags: STACK_SUBMIT_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "sync",
        aliases: &[],
        summary: "Sync trunk and restack active pull request chains",
        flags: STACK_SYNC_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "status",
        aliases: &[],
        summary: "Show status of tracked stacked pull requests",
        flags: STACK_SYNC_FLAGS,
        subcommands: &[],
    },
];

const HISTORY_SYNC_FLAGS: &[FlagSpec] = &[
    fl_bool("--push-only", None, "Push local Kinetic history notes only"),
    fl_bool(
        "--fetch-only",
        None,
        "Fetch remote Kinetic history notes only",
    ),
    fl_bool(
        "--enable-auto",
        None,
        "Configure automatic notes refspec sync",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const HISTORY_REWORD_FLAGS: &[FlagSpec] = &[
    fl_val("--message", Some('m'), "msg", "Replacement commit message"),
    fl_bool(
        "--allow-empty-message",
        None,
        "Allow recording a commit with an empty commit message",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const HISTORY_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "export",
        aliases: &[],
        summary: "Export Kinetic metadata to portable Git notes",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "import",
        aliases: &[],
        summary: "Import Kinetic metadata from portable Git notes",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "sync",
        aliases: &[],
        summary: "Synchronize portable Kinetic history notes with a remote",
        flags: HISTORY_SYNC_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "status",
        aliases: &[],
        summary: "Show portable Kinetic history notes sync status",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "reword",
        aliases: &[],
        summary: "Rewrite commit message in history",
        flags: HISTORY_REWORD_FLAGS,
        subcommands: &[],
    },
];

const UI_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--port",
        None,
        "port",
        "HTTP listen port for Kinetic Graph UI",
    ),
    fl_val("--host", None, "ip", "Bind host address"),
    fl_bool(
        "--no-open",
        None,
        "Do not launch a web browser automatically",
    ),
    fl_bool("--check", None, "Verify Kinetic UI readiness and exit"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_SPAWN_FLAGS: &[FlagSpec] = &[
    fl_bool(
        "--colocate",
        None,
        "Colocate workspace with a standard Git worktree",
    ),
    fl_bool("--in-memory", None, "Create an in-memory virtual workspace"),
    fl_bool("--cow", None, "Create a copy-on-write workspace"),
    fl_bool(
        "--vfs",
        None,
        "Create a virtual-filesystem-backed workspace",
    ),
    fl_bool(
        "--physical",
        None,
        "Create a materialized physical directory workspace",
    ),
    fl_val("--from", None, "rev", "Base revision for the workspace"),
    fl_val(
        "--profile",
        None,
        "name",
        "Apply sparse profile from .arks/profiles/<name>.toml",
    ),
    fl_val(
        "--dir",
        None,
        "path",
        "Explicit filesystem directory for the workspace",
    ),
    FlagSpec {
        long: "--share-cache",
        short: None,
        arity: FlagArity::OptionalValue("paths"),
        summary: "Opt-in shared build cache for CoW/physical workspaces (optional comma-separated paths)",
    },
    fl_bool(
        "--recurse-submodules",
        None,
        "Populate initialized submodules inside spawned workspace (shorthand for --submodules=init)",
    ),
    fl_val(
        "--submodules",
        None,
        "mode",
        "Submodule materialization mode for spawned workspace (none|init|share)",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_EXEC_FLAGS: &[FlagSpec] = &[
    fl_val("--read", None, "path", "Read a file inside the workspace"),
    fl_val("--write", None, "path", "Write a file inside the workspace"),
    fl_val("--content", None, "text", "File content for --write"),
    fl_val(
        "--delete",
        None,
        "path",
        "Delete a file inside the workspace",
    ),
    fl_bool("--diff", None, "Show workspace diff"),
    fl_bool("--commit", None, "Commit pending workspace changes"),
    fl_val("--message", Some('m'), "msg", "Commit message for --commit"),
    fl_bool(
        "--allow-empty-message",
        None,
        "Allow --commit to record an empty commit message",
    ),
    fl_bool(
        "--no-verify",
        Some('n'),
        "Bypass pre-commit, prepare-commit-msg, commit-msg, and post-commit hooks on --commit",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_REMOVE_FLAGS: &[FlagSpec] = &[
    fl_bool(
        "--keep-files",
        None,
        "Keep working tree files on disk after unregistering",
    ),
    fl_bool(
        "--force",
        Some('f'),
        "Delete workspace even when it contains modified or untracked files",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_SCAN_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--dirty",
        None,
        "dirs",
        "Comma-separated hint directories to scan",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_MOUNT_FLAGS: &[FlagSpec] = &[
    fl_val("--backend", None, "auto|fuse|nfs", "VFS mount backend"),
    fl_bool(
        "--probe-only",
        None,
        "Check VFS backend availability without mounting",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_VFS_PROBE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--path",
        None,
        "dir",
        "Directory whose volume receives the reflink probe (default: ws spawn parent)",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const WS_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "spawn",
        aliases: &[],
        summary: "Create a new isolated parallel workspace",
        flags: WS_SPAWN_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "exec",
        aliases: &[],
        summary: "Read, write, diff, or commit inside a workspace",
        flags: WS_EXEC_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &[],
        summary: "List active workspaces",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "remove",
        aliases: &[],
        summary: "Remove an existing workspace",
        flags: WS_REMOVE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "scan",
        aliases: &[],
        summary: "Snapshot dirty working tree changes in a workspace",
        flags: WS_SCAN_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "mount",
        aliases: &[],
        summary: "Mount a workspace via VFS backend",
        flags: WS_MOUNT_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "unmount",
        aliases: &[],
        summary: "Unmount a mounted VFS workspace",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "vfs-probe",
        aliases: &[],
        summary: "Probe VFS backends and reflink support (creates/removes transient probe files in source worktree and destination dir)",
        flags: WS_VFS_PROBE_FLAGS,
        subcommands: &[],
    },
];

const SANDBOX_FORK_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--count",
        None,
        "n",
        "Number of speculative sandboxes to fork",
    ),
    fl_val("--from", None, "rev", "Base revision for forked sandboxes"),
    fl_val("--prefix", None, "prefix", "Sandbox identifier prefix"),
    fl_bool("--in-memory", None, "Use in-memory virtual sandbox storage"),
    fl_bool("--cow", None, "Use copy-on-write sandbox storage"),
    fl_val("--profile", None, "name", "Sparse checkout profile name"),
    fl_val(
        "--dir",
        None,
        "path",
        "Explicit target directory (requires --cow --count 1)",
    ),
    fl_bool(
        "--share-cache",
        None,
        "Share ignored ecosystem build/dependency caches (optional `=path1,path2`)",
    ),
    fl_val(
        "--overlay-ignored",
        None,
        "paths",
        "Comma-separated ignored dependency paths symlinked from the main worktree",
    ),
    fl_bool(
        "--recurse-submodules",
        None,
        "Populate initialized submodules inside `--cow` sandbox (shorthand for --submodules=init)",
    ),
    fl_val(
        "--submodules",
        None,
        "mode",
        "Submodule population mode for `--cow` sandboxes: `none`, `init`, or `share`",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_WRITE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--content",
        None,
        "text",
        "Content to write into sandbox file",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_COMMIT_FLAGS: &[FlagSpec] = &[
    fl_val("--message", Some('m'), "msg", "Commit message"),
    fl_val("--intent", None, "summary", "Intent description"),
    fl_val("--task", None, "id", "Task identifier"),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_EVAL_FLAGS: &[FlagSpec] = &[
    fl_val("--policy", None, "id", "Evaluation policy identifier"),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_val(
        "--overlay-ignored",
        None,
        "paths",
        "Comma-separated ignored dependency paths symlinked from the main worktree",
    ),
    fl_val(
        "--confinement",
        None,
        "mode",
        "OS confinement posture (`auto`, `strict`, or `none`)",
    ),
    fl_bool(
        "--allow-network",
        None,
        "Allow outbound network access inside confined sandbox",
    ),
    fl_val(
        "--pass-env",
        None,
        "name",
        "Allowlist sensitive environment variable name to pass through",
    ),
    fl_val(
        "--timeout-secs",
        None,
        "secs",
        "Wall-clock timeout in seconds before killing sandbox process group",
    ),
    fl_val(
        "--max-memory-mb",
        None,
        "mb",
        "Optional virtual memory cap in MiB on Unix hosts",
    ),
    fl_val(
        "--log",
        None,
        "file",
        "Write bounded evaluation output to file",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_PROMOTE_FLAGS: &[FlagSpec] = &[
    fl_val("--onto", None, "branch", "Target branch for promotion"),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_DISCARD_FLAGS: &[FlagSpec] = &[
    fl_bool("--all", None, "Discard all active sandboxes"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SANDBOX_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "fork",
        aliases: &[],
        summary: "Fork one or more ephemeral speculative sandboxes",
        flags: SANDBOX_FORK_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "write",
        aliases: &[],
        summary: "Write file content inside a sandbox",
        flags: SANDBOX_WRITE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "commit",
        aliases: &[],
        summary: "Commit sandbox changes into K-DAG",
        flags: SANDBOX_COMMIT_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "eval",
        aliases: &[],
        summary: "Evaluate a verification command and record SHA-256 attestation",
        flags: SANDBOX_EVAL_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "promote",
        aliases: &[],
        summary: "Promote an attested sandbox commit onto a branch",
        flags: SANDBOX_PROMOTE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "discard",
        aliases: &["rm"],
        summary: "Discard one or all ephemeral sandboxes",
        flags: SANDBOX_DISCARD_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &["ls"],
        summary: "List active speculative sandboxes",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
];

const SWARM_INTEGRATE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--onto",
        None,
        "target",
        "Target branch or revision for atomic fan-in",
    ),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_val(
        "--message",
        Some('m'),
        "msg",
        "Commit message for squash integration (repeatable)",
    ),
    fl_bool(
        "--allow-empty-message",
        None,
        "Allow recording a commit with an empty commit message",
    ),
    fl_bool(
        "--delete-bookmarks",
        None,
        "Delete source bookmarks whose commits were integrated",
    ),
    fl_bool(
        "--delete-lane",
        None,
        "Delete clean source virtual lanes whose commits were integrated",
    ),
    fl_bool(
        "--abandon-drafts",
        None,
        "Abandon integrated draft commits after landing",
    ),
    fl_bool(
        "--gitlink-ff",
        None,
        "Fast-forward linear submodule gitlink advances using submodule commit ancestry",
    ),
    fl_bool(
        "--allow-conflicts",
        None,
        "Materialize algebraic conflicts instead of aborting",
    ),
    fl_bool(
        "--no-verify",
        Some('n'),
        "Bypass pre-commit, prepare-commit-msg, commit-msg, and post-commit hooks",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const SWARM_SUBCOMMANDS: &[SubcommandMeta] = &[SubcommandMeta {
    name: "integrate",
    aliases: &[],
    summary: "Atomically integrate multiple agent revisions onto a target",
    flags: SWARM_INTEGRATE_FLAGS,
    subcommands: &[],
}];

const LEASE_ACQUIRE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--path",
        None,
        "prefix",
        "Path prefix scope for intent lease",
    ),
    fl_val("--symbol", None, "spec", "Symbol scope (file#kind:name)"),
    fl_val("--change", None, "uid", "ChangeUid scope"),
    fl_val("--holder", None, "name", "Lease holder identifier"),
    fl_val(
        "--lane",
        None,
        "name",
        "Bind intent lease to a virtual lane",
    ),
    fl_val("--ttl", None, "secs", "Lease time-to-live in seconds"),
    fl_val("--intent", None, "text", "Human-readable intent summary"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LEASE_CHECK_FLAGS: &[FlagSpec] = &[
    fl_val("--path", None, "prefix", "Path prefix to check"),
    fl_val("--symbol", None, "spec", "Symbol scope to check"),
    fl_val("--change", None, "uid", "ChangeUid to check"),
    fl_val("--holder", None, "name", "Lease holder identifier"),
    fl_val(
        "--lease-endpoint",
        None,
        "url",
        "Remote lease coordinator URL",
    ),
    fl_val(
        "--lease-token",
        None,
        "token",
        "Remote lease coordinator bearer token",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LEASE_GRANT_FLAGS: &[FlagSpec] = &[
    fl_val("--holder", None, "name", "Lease holder identifier"),
    fl_val("--ttl", None, "secs", "Lease TTL in seconds (minimum 1)"),
    fl_val("--ttl-secs", None, "secs", "Alias for --ttl"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LEASE_RELEASE_FLAGS: &[FlagSpec] = &[
    fl_val("--path", None, "prefix", "Path prefix scope to release"),
    fl_val("--symbol", None, "spec", "Symbol scope to release"),
    fl_val("--change", None, "uid", "ChangeUid scope to release"),
    fl_val("--holder", None, "name", "Lease holder identifier"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LEASE_LIST_FLAGS: &[FlagSpec] = &[
    fl_bool("--intent-only", None, "List v2 intent leases only"),
    fl_bool(
        "--resource-only",
        None,
        "List v1 durable resource leases only",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LEASE_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "acquire",
        aliases: &[],
        summary: "Acquire a scoped v2 intent lease",
        flags: LEASE_ACQUIRE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "grant",
        aliases: &[],
        summary: "Grant a durable v1 resource lease",
        flags: LEASE_GRANT_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "check",
        aliases: &[],
        summary: "Check for conflicting local or remote intent leases",
        flags: LEASE_CHECK_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "release",
        aliases: &[],
        summary: "Release an active intent or resource lease",
        flags: LEASE_RELEASE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &[],
        summary: "List active resource and intent leases",
        flags: LEASE_LIST_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "inspect",
        aliases: &[],
        summary: "Inspect a durable resource lease",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "expire",
        aliases: &[],
        summary: "Prune expired durable resource leases",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
];

const COMPOSE_FLAGS: &[FlagSpec] = &[
    fl_val("--message", Some('m'), "msg", "Integration commit message"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const FABRIC_SYNC_FLAGS: &[FlagSpec] = &[
    fl_val("--remote", None, "name|url", "Remote name or URL"),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_val("--token", None, "token", "Authentication token"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const FABRIC_RECOVER_FLAGS: &[FlagSpec] = &[
    fl_val("--remote", None, "name|url", "Remote name or URL"),
    fl_val("--actor", None, "id", "Actor identifier"),
    fl_bool(
        "--checkout",
        None,
        "Check out recovered change into working copy",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const FABRIC_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "sync",
        aliases: &[],
        summary: "Mirror local draft changes to the server fabric namespace",
        flags: FABRIC_SYNC_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &[],
        summary: "List mirrored draft changes in the fabric namespace",
        flags: FABRIC_SYNC_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "recover",
        aliases: &[],
        summary: "Recover a mirrored draft change by ChangeUid",
        flags: FABRIC_RECOVER_FLAGS,
        subcommands: &[],
    },
];

const LANE_CREATE_FLAGS: &[FlagSpec] = &[
    fl_val("--from", None, "rev", "Base revision for the virtual lane"),
    fl_val("--intent", None, "summary", "Declarative intent summary"),
    fl_bool(
        "--no-apply",
        None,
        "Create lane without projecting it onto the working tree",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_LIST_FLAGS: &[FlagSpec] = &[
    fl_bool("--applied", None, "List only applied virtual lanes"),
    fl_bool("--unapplied", None, "List only unapplied virtual lanes"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_STATUS_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_bool("--all", None, "Show all lanes regardless of ARKS_LANE"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_UNAPPLY_FLAGS: &[FlagSpec] = &[
    fl_bool(
        "--force",
        Some('f'),
        "Force unapply even when unprojection encounters changes",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_ASSIGN_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_bool(
        "--all-unassigned",
        None,
        "Assign all unassigned working-tree changes to the lane",
    ),
    fl_bool(
        "--force",
        Some('f'),
        "Move files or hunks even when currently assigned to another lane",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_UNASSIGN_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_COMMIT_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_val("--message", Some('m'), "msg", "Commit message (repeatable)"),
    fl_val(
        "--file",
        Some('F'),
        "path",
        "Read commit message from file (`-` for stdin)",
    ),
    fl_val("--author", None, "author", "Override commit author"),
    fl_bool(
        "--allow-empty-message",
        None,
        "Allow recording a commit with an empty commit message",
    ),
    fl_bool(
        "--all",
        Some('a'),
        "Include all unassigned working-tree changes in this lane commit",
    ),
    fl_bool("--amend", None, "Amend the latest commit on this lane"),
    fl_bool(
        "--no-verify",
        Some('n'),
        "Bypass pre-commit, prepare-commit-msg, commit-msg, and post-commit hooks",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_ABSORB_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--lane",
        None,
        "name",
        "Route unassigned edits into a specific lane",
    ),
    fl_bool(
        "--dry-run",
        Some('n'),
        "Preview lane routing without mutating lane manifests",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_DELETE_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_bool(
        "--force",
        Some('f'),
        "Delete even with pending edits or unintegrated commits",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_RETIRE_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_PUSH_FLAGS: &[FlagSpec] = &[
    fl_val("--lane", None, "name", "Target virtual lane name"),
    fl_val(
        "--remote",
        Some('R'),
        "name|url",
        "Target remote name or URL",
    ),
    fl_val(
        "--onto",
        None,
        "branch",
        "Server-side atomic push-rebase target branch",
    ),
    fl_bool(
        "--force-with-lease",
        None,
        "Require expected remote ref state before updating",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const LANE_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "create",
        aliases: &[],
        summary: "Create a single-directory virtual lane",
        flags: LANE_CREATE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &["ls"],
        summary: "List virtual lanes",
        flags: LANE_LIST_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "status",
        aliases: &[],
        summary: "Show pending files, hunks, and conflicts across lanes",
        flags: LANE_STATUS_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "apply",
        aliases: &[],
        summary: "Project an unapplied lane onto the composite working tree",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "unapply",
        aliases: &[],
        summary: "Snapshot and remove a lane's edits from the working tree",
        flags: LANE_UNAPPLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "assign",
        aliases: &[],
        summary: "Assign file paths or path:start-end hunks to a lane",
        flags: LANE_ASSIGN_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "unassign",
        aliases: &[],
        summary: "Remove file or hunk ownership from a lane",
        flags: LANE_UNASSIGN_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "commit",
        aliases: &[],
        summary: "Commit only one lane's owned files and hunks independently",
        flags: LANE_COMMIT_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "absorb",
        aliases: &[],
        summary: "Auto-route unassigned working-tree hunks into matching lanes",
        flags: LANE_ABSORB_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "repair",
        aliases: &[],
        summary: "Rebuild hunk/file ownership from active leases and the working tree",
        flags: LANE_STATUS_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "delete",
        aliases: &["rm", "remove"],
        summary: "Delete a virtual lane manifest and refs/arks/lanes/<name>",
        flags: LANE_DELETE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "retire",
        aliases: &[],
        summary: "Remove a lane whose work already landed in HEAD (ancestry or content)",
        flags: LANE_RETIRE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "push",
        aliases: &[],
        summary: "Push a single lane's commit chain to a remote or --onto branch",
        flags: LANE_PUSH_FLAGS,
        subcommands: &[],
    },
];

const BOOKMARK_CREATE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--rev",
        Some('r'),
        "rev",
        "Target commit revision (default @)",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const BOOKMARK_MOVE_FLAGS: &[FlagSpec] = &[
    fl_val(
        "--to",
        Some('r'),
        "rev",
        "Destination commit revision (default @)",
    ),
    fl_bool(
        "--allow-backwards",
        Some('B'),
        "Allow non-fast-forward bookmark move",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const BOOKMARK_LIST_FLAGS: &[FlagSpec] = &[
    fl_bool("--all", None, "Include all local and tracked bookmarks"),
    fl_bool(
        "--conflicted",
        None,
        "Show only bookmarks with conflicted RefState targets",
    ),
    fl_bool("--json", None, "Emit structured JSON output"),
];

const BOOKMARK_SUBCOMMANDS: &[SubcommandMeta] = &[
    SubcommandMeta {
        name: "create",
        aliases: &[],
        summary: "Create a ChangeUid-tracked bookmark synced with refs/heads/<name>",
        flags: BOOKMARK_CREATE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "move",
        aliases: &[],
        summary: "Move a bookmark to another commit or resolve conflicts",
        flags: BOOKMARK_MOVE_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "rename",
        aliases: &[],
        summary: "Rename a bookmark and update refs/heads/*",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "delete",
        aliases: &["rm"],
        summary: "Delete a bookmark without deleting commits",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "track",
        aliases: &[],
        summary: "Bind remote tracking (<name>@<remote>) for a bookmark",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "untrack",
        aliases: &[],
        summary: "Remove remote tracking configuration from a bookmark",
        flags: JSON_ONLY_FLAGS,
        subcommands: &[],
    },
    SubcommandMeta {
        name: "list",
        aliases: &["ls"],
        summary: "List bookmarks, ChangeUid bindings, and conflict states",
        flags: BOOKMARK_LIST_FLAGS,
        subcommands: &[],
    },
];

pub struct KineticLayer;

fn reg_kinetic(
    builder: &mut CommandRegistryBuilder,
    meta: CommandMeta,
    f: fn(&[String]) -> crate::error::CliResult<()>,
) {
    let json_capable = meta.json_support;
    builder.register_command(FnCommand::new(meta, move |_ctx, args| {
        cli_result_to_exit_with_json(args, json_capable, f(args))
    }));
}

impl CommandLayer for KineticLayer {
    fn id(&self) -> LayerId {
        LayerId::Kinetic
    }

    fn register(&self, builder: &mut CommandRegistryBuilder) {
        // Canonical umbrella entry: `arks kinetic <subcmd>`
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "kinetic",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::Umbrella,
                personalities: ARKS_ONLY,
                umbrella_subcommand: false,
                canonical_path: "arks kinetic",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "enable",
                    "disable",
                    "status",
                    "gc-journal",
                    "history",
                    "compose",
                    "converge",
                    "fabric",
                    "lease",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: KINETIC_SUBCOMMANDS,
                strict_flags: false,
                summary: "Umbrella entry (`enable`, `disable`, `status`, `gc-journal`, `history`, `compose`, `converge`, `fabric`, or any v2.0 verb)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::mode::cmd_kinetic,
        ));

        // Tier 1 Daily Flow & Stacks (also reachable via `arks kinetic <cmd>`)
        reg_kinetic(
            builder,
            CommandMeta {
                name: "sl",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic sl",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: SL_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Compact Smartlog DAG (`--all`, `--live`, `-r <revset>`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::sl::cmd_sl,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "draft",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic draft",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: DRAFT_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Create an anonymous tracked draft revision (`-m`, `--intent`, `--task`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_draft,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "next",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic next",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: JSON_ONLY_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Move working copy `@` to the child revision (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_next,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "prev",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic prev",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: JSON_ONLY_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Move working copy `@` to the parent revision (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::draft::cmd_prev,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "amend",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic amend",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: AMEND_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Amend `@` or ancestor (`--to <rev>`) and auto-restack descendants (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::amend::cmd_amend,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "absorb",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic absorb",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: ABSORB_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Route working-copy hunks into owning mutable ancestors (`-n`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::absorb::cmd_absorb,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "split",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic split",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: SPLIT_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Split `@` by paths into two stacked revisions (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::split_fold::cmd_split,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "fold",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic fold",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: FOLD_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Fold `@` or `--from <rev>` into parent/`--into <rev>` (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::split_fold::cmd_fold,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "undo",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic undo",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: UNDO_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Atomic K-Journal rollback (`[N]`, `--preview|-n|--dry-run`, `-i`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_undo,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "redo",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic redo",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: JSON_ONLY_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Restore the state undone by the latest `arks undo` (`--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_redo,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "op",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic op",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["log", "restore", "revert"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: OP_SUBCOMMANDS,
                strict_flags: false,
                summary: "Inspect or travel through K-Journal history (`log`, `restore`, `revert`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::undo_op::cmd_op,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "conflict",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic conflict",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["list", "inspect", "resolve"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: CONFLICT_SUBCOMMANDS,
                strict_flags: false,
                summary: "Inspect or resolve non-blocking algebraic conflicts (`list`, `inspect`, `resolve`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::conflict::cmd_conflict,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "revset",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic revset",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: JSON_ONLY_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Evaluate declarative Revset/Fileset expressions (`<expr>`, `--json`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::revset_cmd::cmd_revset,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "stack",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic stack",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["submit", "sync", "status"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: STACK_SUBCOMMANDS,
                strict_flags: false,
                summary: "Submit or sync Stacked PRs (`submit`, `sync`, `status`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::stack::cmd_stack,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "history",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic history",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["export", "import", "sync", "status", "reword"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: HISTORY_SUBCOMMANDS,
                strict_flags: false,
                summary: "Export, import, or sync portable Git-notes Kinetic history (`export`, `import`, `sync`, `status`, `reword`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::history::cmd_history,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "ui",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic ui",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: UI_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Launch embedded Zero-Node Kinetic Graph browser UI (not terminal `gui`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::ui::cmd_ui,
        );

        // Multi-Agent Workspaces & Coordination
        reg_kinetic(
            builder,
            CommandMeta {
                name: "workspace",
                aliases: &["ws"],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic workspace",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "spawn",
                    "exec",
                    "list",
                    "remove",
                    "scan",
                    "mount",
                    "unmount",
                    "vfs-probe",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: WS_SUBCOMMANDS,
                strict_flags: false,
                summary: "Manage isolated parallel workspaces (`spawn`, `exec`, `list`, `remove`, `scan`; alias: `ws`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::ws::cmd_ws,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "lane",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic lane",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "create", "list", "status", "apply", "unapply", "assign", "unassign", "commit",
                    "absorb", "retire", "push",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: LANE_SUBCOMMANDS,
                strict_flags: false,
                summary: "Single-directory virtual lanes (`create`, `list`, `status`, `apply`, `unapply`, `assign`, `commit`, `absorb`, `retire`, `push`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::lane::cmd_lane,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "bookmark",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticDaily,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic bookmark",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "create", "move", "rename", "delete", "track", "untrack", "list",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: BOOKMARK_SUBCOMMANDS,
                strict_flags: false,
                summary: "Manage ChangeUid-tracked bookmarks (`create`, `move`, `rename`, `delete`, `track`, `untrack`, `list`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::bookmark::cmd_bookmark,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "sandbox",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic sandbox",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "fork", "write", "commit", "eval", "promote", "discard", "list",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: SANDBOX_SUBCOMMANDS,
                strict_flags: false,
                summary: "Speculative ephemeral sandboxes & SHA-256 attestations (`fork`, `write`, `commit`, `eval`, `promote`, `discard`, `list`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::sandbox::cmd_sandbox,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "swarm",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic swarm",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["integrate"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: SWARM_SUBCOMMANDS,
                strict_flags: false,
                summary: "Atomic multi-agent fan-in merge (`integrate <revset|ids> --onto <target>`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            kinetic::swarm::cmd_swarm,
        );
        // Unified `lease` under `arks` personality (also reachable via `arks kinetic lease`).
        // Under `git` personality, `GitPorcelainLayer` registers v1 classic `lease`.
        builder.register_command(FnCommand::new(
            CommandMeta {
                name: "lease",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::MultiAgent,
                tier: CommandTier::Tier1Shortcut,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks lease",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[
                    "acquire", "grant", "check", "release", "list", "inspect", "expire",
                ],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: LEASE_SUBCOMMANDS,
                strict_flags: false,
                summary: "Unified durable resource & v2 intent leases (`acquire`, `grant`, `check`, `release`, `list`, `inspect`, `expire`)",
                arks_summary: None,
                show_in_top_help: true,
            },
            |ctx, args| {
                cli_result_to_exit_with_json(
                    args,
                    true,
                    lease::cmd_lease_unified(args, ctx.via_umbrella),
                )
            },
        ));

        // Advanced Graph & Sync (canonical under `arks kinetic <cmd>`; flat aliases preserved)
        reg_kinetic(
            builder,
            CommandMeta {
                name: "compose",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic compose",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: COMPOSE_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Create a multi-parent integration revision (`<rev1> <rev2>... [-m <msg>] [--json]`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::compose::cmd_compose,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "converge",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic converge",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &[],
                flags: JSON_ONLY_FLAGS,
                completion_flags: &[],
                subcommand_tree: &[],
                strict_flags: false,
                summary: "Resolve divergent revisions of a ChangeUid (`[<uid>] [--json]`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::converge::cmd_converge,
        );
        reg_kinetic(
            builder,
            CommandMeta {
                name: "fabric",
                aliases: &[],
                layer: LayerId::Kinetic,
                domain: CommandDomain::KineticAdmin,
                tier: CommandTier::LowFreqAlias,
                personalities: ARKS_ONLY,
                umbrella_subcommand: true,
                canonical_path: "arks kinetic fabric",
                json_support: true,
                help_mode: HelpMode::Delegated,
                preserve_short_h: false,
                subcommands: &["sync", "list", "recover"],
                flags: &[],
                completion_flags: &[],
                subcommand_tree: FABRIC_SUBCOMMANDS,
                strict_flags: false,
                summary: "Mirror and recover draft changes via server namespace (`sync|list|recover`)",
                arks_summary: None,
                show_in_top_help: false,
            },
            kinetic::fabric::cmd_fabric,
        );

        // Adaptive Git Flag Extensions (`arks` personality ONLY)
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "init",
                flag_syntax: "arks init --kinetic",
                personalities: ARKS_ONLY,
                summary: "Initialize repository with Kinetic mode enabled",
            },
            |args| {
                args.iter()
                    .take_while(|a| a.as_str() != "--")
                    .any(|a| a == "--kinetic")
            },
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    println!(
                        "Usage: arks init --kinetic [<directory>] [-b <branch>]\n\n\
                         Initialize a new Git repository and enable Kinetic v2.0 mode in `.git/arks/kinetic/`."
                    );
                    return ExitCode::SUCCESS;
                }
                cli_result_to_exit(kinetic::cmd_init_kinetic(args))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "clone",
                flag_syntax: "arks clone --profile <name>",
                personalities: ARKS_ONLY,
                summary: "Clone with declarative sparse profile (`.arks/profiles/<name>.toml`)",
            },
            |args| {
                args.iter()
                    .take_while(|a| a.as_str() != "--")
                    .any(|a| a == "--profile" || a.starts_with("--profile="))
            },
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    println!(
                        "Usage: arks clone --profile <name> <url> [<directory>]\n\n\
                         Clone a repository and materialize only paths declared in `.arks/profiles/<name>.toml`."
                    );
                    return ExitCode::SUCCESS;
                }
                cli_result_to_exit(kinetic::ws::cmd_clone_with_profile(args))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "push",
                flag_syntax: "arks push <remote> --onto <branch>",
                personalities: ARKS_ONLY,
                summary: "Server-side atomic push-rebase onto live trunk (K-Merge)",
            },
            |args| {
                args.iter()
                    .take_while(|a| a.as_str() != "--")
                    .any(|a| a == "--onto" || a.starts_with("--onto="))
            },
            |_ctx, args| {
                cli_result_to_exit_with_json(args, true, kinetic::push_onto::cmd_push_onto(args))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "log",
                flag_syntax: "arks log --smart",
                personalities: ARKS_ONLY,
                summary: "Render compact Smartlog DAG (equivalent to `arks sl`)",
            },
            |args| {
                args.iter()
                    .take_while(|a| a.as_str() != "--")
                    .any(|a| a == "--smart")
            },
            |_ctx, args| {
                let mut after_sep = false;
                let filtered: Vec<String> = args
                    .iter()
                    .filter(|a| {
                        if a.as_str() == "--" {
                            after_sep = true;
                            return true;
                        }
                        after_sep || a.as_str() != "--smart"
                    })
                    .cloned()
                    .collect();
                cli_result_to_exit_with_json(&filtered, true, kinetic::sl::cmd_sl(&filtered))
            },
        ));
        builder.register_flag_extension(FnFlagExtension::new(
            FlagExtensionMeta {
                target_command: "log",
                flag_syntax: "arks log -r <revset>",
                personalities: ARKS_ONLY,
                summary: "Evaluate a declarative Kinetic revset expression directly",
            },
            |args| {
                args.iter()
                    .take_while(|a| a.as_str() != "--")
                    .any(|a| a == "-r" || a == "--revset")
            },
            |_ctx, args| {
                if wants_help_flag(args, false) {
                    return cli_result_to_exit(kinetic::revset_cmd::cmd_revset(&[
                        "--help".to_string()
                    ]));
                }
                let before_sep: &[String] = match args.iter().position(|a| a == "--") {
                    Some(sep) => &args[..sep],
                    None => args,
                };
                if let Some(pos) = before_sep.iter().position(|a| a == "-r" || a == "--revset")
                    && let Some(expr) = before_sep.get(pos + 1)
                {
                    let mut rev_args = vec![expr.clone()];
                    if wants_json_flag(args) {
                        rev_args.push("--json".into());
                    }
                    return cli_result_to_exit_with_json(
                        &rev_args,
                        true,
                        kinetic::revset_cmd::cmd_revset(&rev_args),
                    );
                }
                cli_result_to_exit_with_json(
                    args,
                    true,
                    Err(CliError::Usage(
                        "`arks log -r` requires a revset expression".into(),
                    )),
                )
            },
        ));
    }
}
