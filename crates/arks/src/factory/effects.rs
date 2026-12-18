//! Per-command and flag-sensitive effect classification (`#762`).
//!
//! Backs `arks help --json` (`effects`, `effect_flags`, `subcommand_tree[*].effects`)
//! and `arks explain-effects [--json] -- <argv...>` (`arks-explain-effects/v1`).

use crate::error::{CliError, CliResult};
use arks_config::RepoPolicy;
use serde::Serialize;

pub const EFF_READ: &str = "read";
pub const EFF_WORKTREE: &str = "worktree";
pub const EFF_INDEX: &str = "index";
pub const EFF_HISTORY_REWRITE: &str = "history-rewrite";
pub const EFF_REF_MOVE: &str = "ref-move";
pub const EFF_HEAD_MOVE: &str = "head-move";
pub const EFF_REF_DELETE: &str = "ref-delete";
pub const EFF_REMOTE_PUBLISH: &str = "remote-publish";
pub const EFF_DISCARD: &str = "discard";
pub const EFF_SIDECAR: &str = "sidecar";
pub const EFF_CONFIG: &str = "config";

const KINETIC_VERBS: &[&str] = &[
    "kinetic",
    "sl",
    "draft",
    "next",
    "prev",
    "amend",
    "absorb",
    "split",
    "fold",
    "undo",
    "redo",
    "op",
    "conflict",
    "revset",
    "stack",
    "history",
    "ui",
    "workspace",
    "ws",
    "lane",
    "bookmark",
    "sandbox",
    "swarm",
    "lease",
    "compose",
    "converge",
    "fabric",
];

#[derive(Debug, Clone, Copy, Serialize)]
pub struct EffectFlagSpec {
    pub flag: &'static str,
    pub adds: &'static [&'static str],
    pub summary: &'static str,
}

const FORCE_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "--force",
        adds: &[EFF_REF_MOVE, EFF_DISCARD],
        summary: "Force-update refs or overwrite local state",
    },
    EffectFlagSpec {
        flag: "-f",
        adds: &[EFF_REF_MOVE, EFF_DISCARD],
        summary: "Force-update refs or overwrite local state",
    },
];

const PUSH_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "--onto",
        adds: &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE],
        summary: "Server-side atomic push onto a target trunk ref",
    },
    EffectFlagSpec {
        flag: "--force",
        adds: &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_HISTORY_REWRITE],
        summary: "Non-fast-forward remote ref overwrite",
    },
    EffectFlagSpec {
        flag: "--force-with-lease",
        adds: &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_HISTORY_REWRITE],
        summary: "Lease-checked non-fast-forward remote ref update",
    },
    EffectFlagSpec {
        flag: "--delete",
        adds: &[EFF_REMOTE_PUBLISH, EFF_REF_DELETE],
        summary: "Delete one or more remote refs",
    },
];

const RESET_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "--hard",
        adds: &[
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_DISCARD,
        ],
        summary: "Reset HEAD, index, and working tree, discarding uncommitted changes",
    },
    EffectFlagSpec {
        flag: "--soft",
        adds: &[EFF_REF_MOVE, EFF_HEAD_MOVE],
        summary: "Move HEAD without touching index or working tree",
    },
];

const SL_FLAG_SPECS: &[EffectFlagSpec] = &[EffectFlagSpec {
    flag: "--snapshot",
    adds: &[EFF_SIDECAR, EFF_HISTORY_REWRITE, EFF_HEAD_MOVE],
    summary: "Record working-tree auto-snapshot into Kinetic sidecar",
}];

const INIT_FLAG_SPECS: &[EffectFlagSpec] = &[EffectFlagSpec {
    flag: "--kinetic",
    adds: &[EFF_SIDECAR, EFF_CONFIG],
    summary: "Initialize Kinetic sidecar and repository config",
}];

const KINETIC_FLAG_SPECS: &[EffectFlagSpec] = &[EffectFlagSpec {
    flag: "--purge",
    adds: &[EFF_DISCARD, EFF_SIDECAR, EFF_CONFIG],
    summary: "Purge .git/arks/kinetic/ sidecar metadata and remove Kinetic keys from .git/config",
}];

const BRANCH_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "-d",
        adds: &[EFF_REF_DELETE],
        summary: "Delete a branch",
    },
    EffectFlagSpec {
        flag: "-D",
        adds: &[EFF_REF_DELETE, EFF_DISCARD],
        summary: "Force-delete a branch",
    },
    EffectFlagSpec {
        flag: "-f",
        adds: &[EFF_REF_MOVE, EFF_DISCARD],
        summary: "Force-move an existing branch",
    },
];

const CHECKOUT_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "-b",
        adds: &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_WORKTREE],
        summary: "Create and switch to a new branch",
    },
    EffectFlagSpec {
        flag: "-B",
        adds: &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_WORKTREE, EFF_DISCARD],
        summary: "Create or reset a branch and switch to it",
    },
    EffectFlagSpec {
        flag: "--force",
        adds: &[EFF_WORKTREE, EFF_DISCARD],
        summary: "Discard local working-tree modifications",
    },
];

const SWITCH_FLAG_SPECS: &[EffectFlagSpec] = &[
    EffectFlagSpec {
        flag: "-c",
        adds: &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_WORKTREE],
        summary: "Create and switch to a new branch",
    },
    EffectFlagSpec {
        flag: "-C",
        adds: &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_WORKTREE, EFF_DISCARD],
        summary: "Create or reset a branch and switch to it",
    },
    EffectFlagSpec {
        flag: "--discard-changes",
        adds: &[EFF_WORKTREE, EFF_DISCARD],
        summary: "Discard local modifications while switching",
    },
];

/// Static baseline effect classes for a command name.
pub fn command_effects(name: &str) -> &'static [&'static str] {
    match name {
        // Read-only commands
        "help" | "version" | "explain-effects" | "status" | "diff" | "diff-files"
        | "diff-index" | "diff-tree" | "log" | "show" | "show-branch" | "shortlog"
        | "whatchanged" | "blame" | "annotate" | "grep" | "ls-files" | "ls-tree" | "ls-remote"
        | "cat-file" | "rev-parse" | "rev-list" | "merge-base" | "for-each-ref" | "describe"
        | "name-rev" | "verify-commit" | "verify-tag" | "verify-pack" | "fsck"
        | "count-objects" | "show-ref" | "symbolic-ref" | "check-ignore" | "check-attr"
        | "check-ref-format" | "fmt-merge-msg" | "patch-id" | "range-diff" | "cherry"
        | "request-pull" | "archive" | "sl" | "revset" | "doctor" | "completion" | "bugreport"
        | "diagnose" | "lock" | "ui" | "gitk" | "gui" | "instaweb" | "web--browse" | "policy"
        | "mcp" | "var" | "column" | "stripspace" | "interpret-trailers" | "mailinfo"
        | "mailsplit" | "mktag" | "mktree" | "hash-object" => &[EFF_READ],

        // Index / worktree commands
        "add" | "stage" | "update-index" => &[EFF_INDEX],
        "rm" | "mv" => &[EFF_WORKTREE, EFF_INDEX],
        "restore" => &[EFF_WORKTREE, EFF_INDEX, EFF_DISCARD],
        "clean" => &[EFF_WORKTREE, EFF_DISCARD],
        "apply" => &[EFF_WORKTREE],
        "read-tree" | "write-tree" | "commit-tree" => &[EFF_INDEX],
        "sparse-checkout" | "checkout-index" => &[EFF_WORKTREE],

        // Local history & ref movement
        "commit" => &[EFF_HISTORY_REWRITE, EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_INDEX],
        "am" | "cherry-pick" | "revert" | "merge" => &[
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
        ],
        "rebase" | "replay" | "replay-exp" | "filter-branch" => &[
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
        ],
        "reset" => &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_INDEX],
        "checkout" | "switch" => &[EFF_WORKTREE, EFF_INDEX, EFF_REF_MOVE, EFF_HEAD_MOVE],
        "branch" => &[EFF_REF_MOVE],
        "tag" => &[EFF_REF_MOVE],
        "notes" | "replace" => &[EFF_REF_MOVE],
        "stash" => &[EFF_WORKTREE, EFF_INDEX, EFF_REF_MOVE],
        "update-ref" => &[EFF_REF_MOVE],
        "worktree" => &[EFF_WORKTREE, EFF_SIDECAR],
        "submodule" | "subtree" => &[EFF_WORKTREE, EFF_INDEX, EFF_CONFIG],

        // Config / repo setup / maintenance
        "init" | "init-db" => &[EFF_CONFIG, EFF_REF_MOVE, EFF_HEAD_MOVE],
        "clone" => &[
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_CONFIG,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
        ],
        "fetch" => &[EFF_REF_MOVE],
        "pull" => &[EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_WORKTREE, EFF_INDEX],
        "land" => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE],
        "config" | "remote" | "shim" | "credential" | "credential-cache" | "credential-store" => {
            &[EFF_CONFIG]
        }
        "gc" | "repack" | "prune" | "pack-refs" | "commit-graph" | "multi-pack-index"
        | "maintenance" | "rerere" => &[EFF_SIDECAR],
        "bisect" => &[EFF_WORKTREE, EFF_REF_MOVE, EFF_HEAD_MOVE],
        "format-patch" | "bundle" => &[EFF_READ],
        "send-email" => &[EFF_REMOTE_PUBLISH],
        "push" => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE],

        // Kinetic commands
        "draft" => &[
            EFF_HISTORY_REWRITE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_HEAD_MOVE,
            EFF_SIDECAR,
        ],
        "next" | "prev" => &[EFF_WORKTREE, EFF_INDEX, EFF_HEAD_MOVE, EFF_SIDECAR],
        "amend" | "absorb" | "split" | "fold" | "compose" | "converge" => &[
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_SIDECAR,
        ],
        "undo" | "redo" => &[
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_DISCARD,
            EFF_SIDECAR,
        ],
        "op" => &[EFF_SIDECAR],
        "conflict" => &[EFF_SIDECAR],
        "kinetic" => &[EFF_SIDECAR, EFF_CONFIG],
        "lane" => &[EFF_SIDECAR],
        "bookmark" => &[EFF_REF_MOVE, EFF_SIDECAR],
        "stack" => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_SIDECAR],
        "history" => &[EFF_SIDECAR],
        "workspace" | "ws" => &[EFF_WORKTREE, EFF_SIDECAR, EFF_CONFIG],
        "sandbox" => &[EFF_WORKTREE, EFF_SIDECAR, EFF_CONFIG],
        "swarm" => &[
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_SIDECAR,
        ],
        "lease" => &[EFF_SIDECAR],
        "fabric" => &[EFF_SIDECAR],

        // Forge / Server / Ops
        "pr" | "issue" | "release" | "repo" | "run" | "workflow" | "cache" | "variable"
        | "secret" | "hub" => &[EFF_REMOTE_PUBLISH],
        "auth" | "agent" | "migrate" | "update" => &[EFF_CONFIG],
        "serve" | "serve-http" | "daemon" => &[EFF_READ],
        "lfs" | "hook" => &[EFF_WORKTREE],
        _ => &[EFF_WORKTREE],
    }
}

/// Subcommand-level effect override for `arks help --json`.
pub fn subcommand_effects(parent: &str, sub: &str) -> &'static [&'static str] {
    match (parent, sub) {
        ("lane", "list" | "status") => &[EFF_READ],
        ("lane", "create" | "assign" | "unassign" | "repair") => &[EFF_SIDECAR],
        ("lane", "retire") => &[EFF_REF_DELETE, EFF_SIDECAR],
        ("lane", "apply" | "unapply") => &[EFF_WORKTREE, EFF_SIDECAR],
        ("lane", "commit" | "absorb") => &[EFF_HISTORY_REWRITE, EFF_REF_MOVE, EFF_SIDECAR],
        ("lane", "push") => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE],

        ("bookmark", "list") => &[EFF_READ],
        ("bookmark", "create" | "move" | "rename" | "track" | "untrack") => {
            &[EFF_REF_MOVE, EFF_SIDECAR]
        }
        ("bookmark", "delete") => &[EFF_REF_DELETE, EFF_SIDECAR],

        ("stack", "status") => &[EFF_READ],
        ("stack", "sync") => &[EFF_HISTORY_REWRITE, EFF_REF_MOVE, EFF_SIDECAR],
        ("stack", "submit") => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_SIDECAR],

        ("op", "log") => &[EFF_READ],
        ("op", "restore" | "revert") => &[
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_DISCARD,
            EFF_SIDECAR,
        ],

        ("conflict", "list" | "inspect") => &[EFF_READ],
        ("conflict", "resolve") => &[EFF_HISTORY_REWRITE, EFF_WORKTREE, EFF_SIDECAR],

        ("history", "status") => &[EFF_READ],
        ("history", "export" | "import") => &[EFF_REF_MOVE, EFF_SIDECAR],
        ("history", "sync") => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_SIDECAR],
        ("history", "reword") => &[EFF_HISTORY_REWRITE, EFF_REF_MOVE, EFF_SIDECAR],

        ("kinetic", "status") => &[EFF_READ],
        ("kinetic", "enable") => &[EFF_SIDECAR, EFF_CONFIG],
        ("kinetic", "gc-journal") => &[EFF_SIDECAR],
        ("kinetic", "disable") => &[
            EFF_SIDECAR,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
        ],
        ("kinetic", other) if other != "kinetic" => command_effects(other),

        ("workspace" | "ws", "list" | "vfs-probe") => &[EFF_READ],
        ("workspace" | "ws", "spawn") => &[EFF_WORKTREE, EFF_SIDECAR, EFF_CONFIG],
        ("workspace" | "ws", "exec" | "scan" | "mount" | "unmount") => &[EFF_WORKTREE, EFF_SIDECAR],
        ("workspace" | "ws", "remove") => &[EFF_WORKTREE, EFF_DISCARD, EFF_SIDECAR],

        ("sandbox", "list") => &[EFF_READ],
        ("sandbox", "eval") => &[EFF_SIDECAR],
        ("sandbox", "fork") => &[EFF_WORKTREE, EFF_SIDECAR, EFF_CONFIG],
        ("sandbox", "write") => &[EFF_WORKTREE, EFF_SIDECAR],
        ("sandbox", "commit") => &[EFF_HISTORY_REWRITE, EFF_SIDECAR],
        ("sandbox", "promote") => &[
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_SIDECAR,
        ],
        ("sandbox", "discard") => &[EFF_DISCARD, EFF_SIDECAR],

        ("swarm", "integrate") => &[
            EFF_HISTORY_REWRITE,
            EFF_REF_MOVE,
            EFF_HEAD_MOVE,
            EFF_WORKTREE,
            EFF_INDEX,
            EFF_SIDECAR,
        ],

        ("lease", "list" | "check" | "inspect") => &[EFF_READ],
        ("lease", "acquire" | "grant" | "renew" | "release" | "expire") => &[EFF_SIDECAR],

        ("fabric", "list") => &[EFF_READ],
        ("fabric", "sync") => &[EFF_REMOTE_PUBLISH, EFF_REF_MOVE, EFF_SIDECAR],
        ("fabric", "recover") => &[EFF_REF_MOVE, EFF_SIDECAR],

        ("policy", "show" | "check") => &[EFF_READ],
        ("agent", "skills") => &[EFF_READ],
        ("repo", "info" | "structure" | "list" | "view") => &[EFF_READ],
        (
            "pr" | "issue" | "release" | "run" | "workflow" | "cache" | "variable" | "secret",
            "list" | "view" | "status" | "checks" | "diff",
        ) => &[EFF_READ],
        ("pr" | "issue" | "release" | "run" | "workflow" | "cache" | "variable" | "secret", _) => {
            &[EFF_REMOTE_PUBLISH]
        }
        _ => command_effects(parent),
    }
}

/// Declarative flag escalation specs for `arks help --json`.
pub fn command_effect_flags(name: &str) -> &'static [EffectFlagSpec] {
    match name {
        "push" | "lane" | "stack" => PUSH_FLAG_SPECS,
        "reset" => RESET_FLAG_SPECS,
        "sl" => SL_FLAG_SPECS,
        "init" | "init-db" => INIT_FLAG_SPECS,
        "kinetic" => KINETIC_FLAG_SPECS,
        "branch" => BRANCH_FLAG_SPECS,
        "checkout" => CHECKOUT_FLAG_SPECS,
        "switch" => SWITCH_FLAG_SPECS,
        "tag" | "clean" | "rebase" | "merge" => FORCE_FLAG_SPECS,
        _ => &[],
    }
}

/// Machine-readable effect explanation (`arks-explain-effects/v1`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExplainedEffects {
    pub schema: &'static str,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subcommand: Option<String>,
    pub effects: Vec<String>,
    pub read_only: bool,
    pub force: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub onto: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    pub refs: Vec<String>,
    pub creates_branch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kinetic_verb: Option<String>,
    pub discards_worktree: bool,
    pub stages_all: bool,
    pub no_verify: bool,
    pub flags: Vec<String>,
}

fn short_cluster_has(flag: &str, ch: char) -> bool {
    flag.starts_with('-') && !flag.starts_with("--") && flag[1..].contains(ch)
}

/// Explain the concrete effect class of an `arks`/`git`/`gh` command line.
pub fn explain_argv(argv: &[String]) -> ExplainedEffects {
    let mut tokens: Vec<&str> = argv.iter().map(String::as_str).collect();
    if let Some(first) = tokens.first().copied() {
        let base = std::path::Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first);
        if matches!(
            base.to_ascii_lowercase().as_str(),
            "arks" | "git" | "gh" | "arks.exe" | "git.exe" | "gh.exe"
        ) {
            tokens.remove(0);
        }
    }

    // Consume leading global options (`-C`, `-c`, `--git-dir`, `--work-tree`, `--at-op`, etc.).
    let mut idx = 0usize;
    while idx < tokens.len() {
        let t = tokens[idx];
        if t == "--" {
            idx += 1;
            break;
        }
        if matches!(
            t,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" | "--at-op"
        ) {
            idx += 2;
            continue;
        }
        if t.starts_with("-C") && t.len() > 2
            || t.starts_with("-c") && t.len() > 2
            || t.starts_with("--git-dir=")
            || t.starts_with("--work-tree=")
            || t.starts_with("--namespace=")
            || t.starts_with("--config-env=")
            || t.starts_with("--at-op=")
            || t.starts_with("--exec-path=")
            || matches!(
                t,
                "--bare"
                    | "--no-pager"
                    | "-p"
                    | "--paginate"
                    | "--no-replace-objects"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
                    | "--no-optional-locks"
                    | "--no-advice"
            )
        {
            idx += 1;
            continue;
        }
        break;
    }

    let rest = &tokens[idx.min(tokens.len())..];
    if rest.is_empty() {
        return ExplainedEffects {
            schema: "arks-explain-effects/v1",
            command: "help".into(),
            subcommand: None,
            effects: vec![EFF_READ.into()],
            read_only: true,
            force: false,
            onto: None,
            remote: None,
            refs: Vec::new(),
            creates_branch: false,
            kinetic_verb: None,
            discards_worktree: false,
            stages_all: false,
            no_verify: false,
            flags: Vec::new(),
        };
    }

    let mut cmd = rest[0];
    let mut args = &rest[1..];
    let mut kinetic_verb = if KINETIC_VERBS.contains(&cmd) {
        Some(cmd.to_string())
    } else {
        None
    };

    // Normalize `arks kinetic <verb> ...` umbrella calls to the underlying Kinetic verb.
    if cmd == "kinetic"
        && let Some(&sub) = args.first()
        && !sub.starts_with('-')
        && !matches!(sub, "enable" | "disable" | "status" | "gc-journal" | "help")
    {
        cmd = sub;
        args = &args[1..];
        kinetic_verb = Some(cmd.to_string());
    }

    // `--help` is read-only everywhere (except `grep -h` which means no-filename).
    let wants_help = args
        .iter()
        .any(|a| *a == "--help" || (*a == "-h" && cmd != "grep"));
    if wants_help {
        return ExplainedEffects {
            schema: "arks-explain-effects/v1",
            command: cmd.to_string(),
            subcommand: args
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(|s| (*s).to_string()),
            effects: vec![EFF_READ.into()],
            read_only: true,
            force: false,
            onto: None,
            remote: None,
            refs: Vec::new(),
            creates_branch: false,
            kinetic_verb,
            discards_worktree: false,
            stages_all: false,
            no_verify: false,
            flags: vec!["--help".into()],
        };
    }

    let mut flags: Vec<String> = Vec::new();
    let mut positionals: Vec<&str> = Vec::new();
    let mut has_post_dd_args = false;
    let mut force = false;
    let mut delete_flag = false;
    let mut dry_run = false;
    let mut onto: Option<String> = None;
    let mut trunk_arg: Option<String> = None;
    let mut branch_flag = false;
    let mut hard_flag = false;
    let mut purge_flag = false;
    let mut snapshot_flag = false;
    let mut kinetic_flag = false;
    let mut fetch_only_flag = false;
    let mut read_only_flag = false;
    let mut all_or_mirror_flag = false;

    let mut i = 0usize;
    let mut after_dd = false;
    while i < args.len() {
        let a = args[i];
        if !after_dd && a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if after_dd {
            has_post_dd_args = true;
        }
        if !after_dd && a.starts_with('-') && a != "-" {
            flags.push(a.to_string());
            if matches!(
                a,
                "-f" | "--force" | "--force-with-lease" | "-D" | "-B" | "-C"
            ) || a.starts_with("--force-with-lease=")
                || a.starts_with("--force-if-includes")
            {
                force = true;
            }
            if matches!(a, "-d" | "-D" | "--delete") {
                delete_flag = true;
            }
            if matches!(a, "-n" | "--dry-run") {
                dry_run = true;
            }
            if matches!(a, "-b" | "-B" | "-c" | "-C" | "--orphan") {
                branch_flag = true;
            }
            if a == "--hard" {
                hard_flag = true;
            }
            if a == "--purge" {
                purge_flag = true;
            }
            if a == "--snapshot" {
                snapshot_flag = true;
            }
            if a == "--kinetic" {
                kinetic_flag = true;
            }
            if a == "--fetch-only" {
                fetch_only_flag = true;
            }
            if matches!(
                a,
                "--list" | "--get" | "--get-all" | "--get-regexp" | "--show-origin"
            ) {
                read_only_flag = true;
            }
            if matches!(a, "--all" | "--mirror" | "--tags") {
                all_or_mirror_flag = true;
            }
            if a == "--onto" {
                if let Some(&v) = args.get(i + 1) {
                    onto = Some(v.to_string());
                    i += 2;
                    continue;
                }
            } else if let Some(v) = a.strip_prefix("--onto=") {
                onto = Some(v.to_string());
            } else if a == "--trunk" {
                if let Some(&v) = args.get(i + 1) {
                    trunk_arg = Some(v.to_string());
                    i += 2;
                    continue;
                }
            } else if let Some(v) = a.strip_prefix("--trunk=") {
                trunk_arg = Some(v.to_string());
            } else if matches!(
                a,
                "-m" | "--message"
                    | "-o"
                    | "--file"
                    | "-u"
                    | "--repo"
                    | "--base"
                    | "--head"
                    | "--lane"
                    | "--profile"
                    | "--dir"
                    | "--to"
            ) || (cmd == "commit"
                && a.starts_with('-')
                && !a.starts_with("--")
                && a.ends_with('m'))
            {
                // Skip option value so it is not misclassified as a ref positional.
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        positionals.push(a);
        i += 1;
    }

    let subcommand = positionals.first().map(|s| (*s).to_string());
    let mut effects: Vec<String> = match subcommand.as_deref() {
        Some(sub) => subcommand_effects(cmd, sub)
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        None => command_effects(cmd)
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };

    let mut remote: Option<String> = None;
    let mut refs: Vec<String> = Vec::new();
    let mut creates_branch = false;

    match cmd {
        "push" => {
            if let Some(&r) = positionals.first() {
                remote = Some(r.to_string());
                for &spec in positionals.iter().skip(1) {
                    let s = if let Some(stripped) = spec.strip_prefix('+') {
                        force = true;
                        stripped
                    } else {
                        spec
                    };
                    if let Some((src, dst)) = s.split_once(':') {
                        if src.is_empty() {
                            delete_flag = true;
                        }
                        if !dst.is_empty() {
                            refs.push(RepoPolicy::normalize_ref(dst));
                        }
                    } else if !s.is_empty() {
                        refs.push(RepoPolicy::normalize_ref(s));
                    }
                }
            }
            if let Some(target) = &onto {
                let norm = RepoPolicy::normalize_ref(target);
                if !refs.contains(&norm) {
                    refs.push(norm);
                }
            }
            if delete_flag {
                effects = vec![EFF_REMOTE_PUBLISH.into(), EFF_REF_DELETE.into()];
            }
            if dry_run {
                effects = vec![EFF_READ.into()];
            }
            if all_or_mirror_flag && !refs.iter().any(|r| r == "refs/notes/arks/*") {
                // Mirror/all push may sweep refs/heads/* or notes when configured.
            }
        }
        "lane" => {
            if subcommand.as_deref() == Some("push") {
                // `arks lane push [<lane>] [--onto <target>] [<remote>]`
                if let Some(&maybe_remote) = positionals.get(2) {
                    remote = Some(maybe_remote.to_string());
                }
                if let Some(target) = &onto {
                    refs.push(RepoPolicy::normalize_ref(target));
                }
                if dry_run {
                    effects = vec![EFF_READ.into()];
                }
            }
        }
        "sandbox" => {
            if subcommand.as_deref() == Some("promote")
                && let Some(target) = &onto
            {
                refs.push(RepoPolicy::normalize_ref(target));
            }
        }
        "swarm" => {
            if subcommand.as_deref() == Some("integrate")
                && let Some(target) = &onto
            {
                refs.push(RepoPolicy::normalize_ref(target));
            }
        }
        "stack" => {
            if subcommand.as_deref() == Some("submit") {
                creates_branch = true;
                if let Some(trunk) = &trunk_arg {
                    refs.push(RepoPolicy::normalize_ref(trunk));
                }
            }
        }
        "branch" => {
            let has_list_flag = flags.iter().any(|f| {
                matches!(
                    f.as_str(),
                    "-a" | "--all"
                        | "-r"
                        | "--remotes"
                        | "-v"
                        | "-vv"
                        | "--list"
                        | "--show-current"
                )
            });
            let has_move_flag = flags
                .iter()
                .any(|f| matches!(f.as_str(), "-m" | "-M" | "-c" | "-C"));
            if delete_flag {
                effects = vec![EFF_REF_DELETE.into()];
                if force {
                    effects.push(EFF_DISCARD.into());
                }
                for &r in &positionals {
                    refs.push(RepoPolicy::normalize_ref(r));
                }
            } else if has_move_flag {
                effects = vec![EFF_REF_MOVE.into()];
                for &r in &positionals {
                    refs.push(RepoPolicy::normalize_ref(r));
                }
            } else if !has_list_flag && !positionals.is_empty() {
                creates_branch = true;
                refs.push(RepoPolicy::normalize_ref(positionals[0]));
            } else {
                effects = vec![EFF_READ.into()];
            }
        }
        "checkout" => {
            if branch_flag {
                creates_branch = true;
                if let Some(&b) = positionals.first() {
                    refs.push(RepoPolicy::normalize_ref(b));
                }
            } else if force || after_dd {
                effects.push(EFF_DISCARD.into());
            }
        }
        "switch" => {
            if branch_flag {
                creates_branch = true;
                if let Some(&b) = positionals.first() {
                    refs.push(RepoPolicy::normalize_ref(b));
                }
            }
        }
        "worktree" => {
            if subcommand.as_deref() == Some("list") {
                effects = vec![EFF_READ.into()];
            } else if subcommand.as_deref() == Some("add") && branch_flag {
                creates_branch = true;
            } else if subcommand.as_deref() == Some("remove") {
                effects = vec![
                    EFF_WORKTREE.into(),
                    EFF_REF_DELETE.into(),
                    EFF_SIDECAR.into(),
                ];
            }
        }
        "bookmark" => {
            if subcommand.as_deref() == Some("create") {
                creates_branch = true;
            }
            if let Some(&b) = positionals.get(1) {
                refs.push(RepoPolicy::normalize_ref(b));
            }
            if subcommand.as_deref() == Some("rename")
                && let Some(&b2) = positionals.get(2)
            {
                refs.push(RepoPolicy::normalize_ref(b2));
            }
        }
        "tag" => {
            if delete_flag {
                effects = vec![EFF_REF_DELETE.into()];
                for &t in &positionals {
                    refs.push(format!("refs/tags/{t}"));
                }
            } else if positionals.is_empty()
                || flags
                    .iter()
                    .any(|f| matches!(f.as_str(), "-l" | "--list" | "-v" | "--verify"))
            {
                effects = vec![EFF_READ.into()];
            } else {
                refs.push(format!("refs/tags/{}", positionals[0]));
            }
        }
        "update-ref" => {
            if delete_flag {
                effects = vec![EFF_REF_DELETE.into()];
                if let Some(&r) = positionals.first() {
                    refs.push(RepoPolicy::normalize_ref(r));
                }
            } else if let Some(&r) = positionals.first() {
                refs.push(RepoPolicy::normalize_ref(r));
            }
        }
        "reset" => {
            if hard_flag {
                effects = vec![
                    EFF_WORKTREE.into(),
                    EFF_INDEX.into(),
                    EFF_REF_MOVE.into(),
                    EFF_HEAD_MOVE.into(),
                    EFF_DISCARD.into(),
                ];
            }
        }
        "stash" => {
            if matches!(subcommand.as_deref(), Some("list" | "show")) {
                effects = vec![EFF_READ.into()];
            } else if matches!(subcommand.as_deref(), Some("drop" | "clear")) {
                effects = vec![EFF_REF_DELETE.into(), EFF_DISCARD.into()];
            }
        }
        "undo" => {
            if dry_run || flags.iter().any(|f| f == "--preview") {
                effects = vec![EFF_READ.into()];
            }
        }
        "sl" => {
            if snapshot_flag {
                effects = vec![
                    EFF_READ.into(),
                    EFF_SIDECAR.into(),
                    EFF_HISTORY_REWRITE.into(),
                    EFF_HEAD_MOVE.into(),
                ];
            }
        }
        "init" | "init-db" => {
            if kinetic_flag {
                effects.push(EFF_SIDECAR.into());
                effects.push(EFF_CONFIG.into());
                kinetic_verb = Some("kinetic enable".to_string());
            }
        }
        "kinetic" => {
            if purge_flag {
                effects.push(EFF_DISCARD.into());
                effects.push(EFF_SIDECAR.into());
                effects.push(EFF_CONFIG.into());
            }
        }
        "history" => {
            if subcommand.as_deref() == Some("sync") && fetch_only_flag {
                effects = vec![EFF_REF_MOVE.into(), EFF_SIDECAR.into()];
            }
        }
        "mcp" if subcommand.as_deref() == Some("serve") => {
            if flags.iter().any(|f| f == "--allow-write") {
                effects = vec![
                    EFF_WORKTREE.into(),
                    EFF_SIDECAR.into(),
                    EFF_REF_MOVE.into(),
                    EFF_HISTORY_REWRITE.into(),
                ];
            } else {
                effects = vec![EFF_READ.into()];
            }
        }
        "config" | "remote"
            if (read_only_flag
                || (cmd == "remote"
                    && matches!(subcommand.as_deref(), None | Some("show" | "get-url")))
                || (cmd == "config" && positionals.len() <= 1 && flags.is_empty())) =>
        {
            effects = vec![EFF_READ.into()];
        }
        _ => {}
    }

    if force && !effects.iter().any(|e| e == EFF_READ) && !effects.iter().any(|e| e == EFF_DISCARD)
    {
        if matches!(cmd, "push" | "lane") {
            if !effects.iter().any(|e| e == EFF_HISTORY_REWRITE) {
                effects.push(EFF_HISTORY_REWRITE.into());
            }
        } else {
            effects.push(EFF_DISCARD.into());
        }
    }

    // Deduplicate while keeping order, dropping `read` if any mutating effect is present.
    let mut dedup: Vec<String> = Vec::new();
    for e in effects {
        if !dedup.contains(&e) {
            dedup.push(e);
        }
    }
    if dedup.len() > 1 {
        dedup.retain(|e| e != EFF_READ);
    }
    if dedup.is_empty() {
        dedup.push(EFF_READ.into());
    }
    let read_only = dedup.len() == 1 && dedup[0] == EFF_READ;

    let discards_worktree = match cmd {
        "reset" => hard_flag,
        "checkout" => has_post_dd_args || force,
        "switch" => flags
            .iter()
            .any(|f| matches!(f.as_str(), "--discard-changes" | "-f" | "--force")),
        "restore" => {
            let staged_only = flags
                .iter()
                .any(|f| f == "--staged" || short_cluster_has(f, 'S'))
                && !flags
                    .iter()
                    .any(|f| f == "--worktree" || short_cluster_has(f, 'W'));
            !staged_only
        }
        "clean" => flags
            .iter()
            .any(|f| f == "--force" || short_cluster_has(f, 'f')),
        "stash" => !matches!(subcommand.as_deref(), Some("list" | "show")),
        _ => false,
    };

    let stages_all = match cmd {
        "add" | "stage" => {
            flags.iter().any(|f| {
                matches!(f.as_str(), "-A" | "--all" | "-u" | "--update")
                    || short_cluster_has(f, 'A')
                    || short_cluster_has(f, 'u')
            }) || positionals
                .iter()
                .any(|p| matches!(*p, "." | "./" | ".\\" | ":/" | ":"))
        }
        "commit" => flags
            .iter()
            .any(|f| f == "--all" || short_cluster_has(f, 'a')),
        _ => false,
    };

    let no_verify = match cmd {
        "commit" | "merge" | "cherry-pick" | "am" => flags
            .iter()
            .any(|f| f == "--no-verify" || short_cluster_has(f, 'n')),
        "push" => flags.iter().any(|f| f == "--no-verify"),
        "lane" if subcommand.as_deref() == Some("commit") => flags
            .iter()
            .any(|f| f == "--no-verify" || short_cluster_has(f, 'n')),
        "swarm" if subcommand.as_deref() == Some("integrate") => flags
            .iter()
            .any(|f| f == "--no-verify" || short_cluster_has(f, 'n')),
        _ => false,
    };

    ExplainedEffects {
        schema: "arks-explain-effects/v1",
        command: cmd.to_string(),
        subcommand,
        effects: dedup,
        read_only,
        force,
        onto,
        remote,
        refs,
        creates_branch,
        kinetic_verb,
        discards_worktree,
        stages_all,
        no_verify,
        flags,
    }
}

/// CLI handler for `arks explain-effects [--json] -- <argv...>`.
pub fn cmd_explain_effects(args: &[String]) -> CliResult<()> {
    let mut as_json = false;
    let mut target_start = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                target_start = Some(i + 1);
                break;
            }
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "arks explain-effects [--json] -- <command> [args...]\n\n\
                     Classify the effect classes, target refs, remote, and force flags of a command without mutating state."
                );
                return Ok(());
            }
            other if !other.starts_with('-') => {
                target_start = Some(i);
                break;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "explain-effects: unknown flag `{other}` (place target command after `--`)"
                )));
            }
        }
        i += 1;
    }

    let target = match target_start {
        Some(idx) if idx < args.len() => &args[idx..],
        _ => {
            return Err(CliError::Usage(
                "usage: arks explain-effects [--json] -- <command> [args...]".into(),
            ));
        }
    };

    let explained = explain_argv(target);
    if as_json {
        let json = serde_json::to_string_pretty(&explained)
            .map_err(|e| CliError::Msg(format!("explain-effects json: {e}")))?;
        println!("{json}");
    } else {
        println!(
            "command: {}\neffects: {}\nread_only: {}\nforce: {}",
            explained.command,
            explained.effects.join(", "),
            explained.read_only,
            explained.force
        );
        if let Some(remote) = &explained.remote {
            println!("remote: {remote}");
        }
        if let Some(onto) = &explained.onto {
            println!("onto: {onto}");
        }
        if !explained.refs.is_empty() {
            println!("refs: {}", explained.refs.join(", "));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn explain_push_onto_extracts_effects_remote_and_refs() {
        let exp = explain_argv(&vecs(&["push", "origin", "--onto", "main"]));
        assert_eq!(exp.schema, "arks-explain-effects/v1");
        assert_eq!(exp.command, "push");
        assert_eq!(exp.remote.as_deref(), Some("origin"));
        assert_eq!(exp.onto.as_deref(), Some("main"));
        assert_eq!(exp.refs, vec!["refs/heads/main"]);
        assert!(exp.effects.contains(&"remote-publish".to_string()));
        assert!(exp.effects.contains(&"ref-move".to_string()));
        assert!(!exp.read_only);
    }

    #[test]
    fn explain_handles_read_only_and_flag_escalations() {
        let sl_ro = explain_argv(&vecs(&["sl"]));
        assert!(sl_ro.read_only);
        assert_eq!(sl_ro.effects, vec!["read"]);

        let sl_snap = explain_argv(&vecs(&["sl", "--snapshot"]));
        assert!(!sl_snap.read_only);
        assert!(sl_snap.effects.contains(&"sidecar".to_string()));

        let purge = explain_argv(&vecs(&["kinetic", "disable", "--purge"]));
        assert!(purge.effects.contains(&"discard".to_string()));
        assert!(purge.effects.contains(&"sidecar".to_string()));

        let hard = explain_argv(&vecs(&["reset", "--hard", "HEAD~1"]));
        assert!(hard.effects.contains(&"discard".to_string()));
        assert!(hard.effects.contains(&"worktree".to_string()));

        let force_push = explain_argv(&vecs(&["push", "--force-with-lease", "origin", "feat"]));
        assert!(force_push.force);
        assert!(force_push.effects.contains(&"remote-publish".to_string()));
    }

    #[test]
    fn explain_issue_787_head_move_and_kinetic_lifecycle_config() {
        let en = explain_argv(&vecs(&["kinetic", "enable"]));
        assert!(en.effects.contains(&"sidecar".to_string()));
        assert!(en.effects.contains(&"config".to_string()));

        let init_plain = explain_argv(&vecs(&["init", "repo"]));
        assert!(init_plain.effects.contains(&"config".to_string()));
        assert!(init_plain.effects.contains(&"head-move".to_string()));
        assert!(!init_plain.effects.contains(&"sidecar".to_string()));

        let init_kin = explain_argv(&vecs(&["init", "--kinetic", "repo"]));
        assert!(init_kin.effects.contains(&"sidecar".to_string()));
        assert!(init_kin.effects.contains(&"config".to_string()));
        assert!(init_kin.effects.contains(&"head-move".to_string()));

        let dis = explain_argv(&vecs(&["kinetic", "disable"]));
        assert!(dis.effects.contains(&"sidecar".to_string()));
        assert!(dis.effects.contains(&"head-move".to_string()));
        assert!(!dis.effects.contains(&"config".to_string()));

        let dis_purge = explain_argv(&vecs(&["kinetic", "disable", "--purge"]));
        assert!(dis_purge.effects.contains(&"discard".to_string()));
        assert!(dis_purge.effects.contains(&"config".to_string()));

        let ws_spawn = explain_argv(&vecs(&["ws", "spawn", "w1", "--cow"]));
        assert!(ws_spawn.effects.contains(&"worktree".to_string()));
        assert!(ws_spawn.effects.contains(&"sidecar".to_string()));
        assert!(ws_spawn.effects.contains(&"config".to_string()));

        let sbx_fork = explain_argv(&vecs(&["sandbox", "fork", "--count", "1"]));
        assert!(sbx_fork.effects.contains(&"worktree".to_string()));
        assert!(sbx_fork.effects.contains(&"sidecar".to_string()));
        assert!(sbx_fork.effects.contains(&"config".to_string()));

        let sbx_eval = explain_argv(&vecs(&["sandbox", "eval", "sbx-00", "--", "true"]));
        assert!(!sbx_eval.read_only);
        assert!(sbx_eval.effects.contains(&"sidecar".to_string()));

        let sbx_promote = explain_argv(&vecs(&["sandbox", "promote", "sbx-00", "--onto", "main"]));
        assert!(sbx_promote.refs.contains(&"refs/heads/main".to_string()));

        let swarm_integrate = explain_argv(&vecs(&["swarm", "integrate", "--onto", "main"]));
        assert!(
            swarm_integrate
                .refs
                .contains(&"refs/heads/main".to_string())
        );

        let lease_renew = explain_argv(&vecs(&["lease", "renew", "--path", "src"]));
        assert!(!lease_renew.read_only);
        assert!(lease_renew.effects.contains(&"sidecar".to_string()));

        let mcp_ro = explain_argv(&vecs(&["mcp", "serve", "--read-only"]));
        assert!(mcp_ro.read_only);
        let mcp_rw = explain_argv(&vecs(&["mcp", "serve", "--allow-write"]));
        assert!(!mcp_rw.read_only);
        assert!(mcp_rw.effects.contains(&"sidecar".to_string()));

        for args in [
            &["draft", "-m", "x"][..],
            &["kinetic", "draft", "-m", "x"][..],
            &["next"][..],
            &["prev"][..],
        ] {
            let exp = explain_argv(&vecs(args));
            assert!(
                exp.effects.contains(&"head-move".to_string()),
                "missing head-move for {args:?}: {:?}",
                exp.effects
            );
        }
    }

    #[test]
    fn explain_issue_789_init_kinetic_and_worktree_safety_flags() {
        for init_cmd in ["init", "init-db"] {
            let exp = explain_argv(&vecs(&[init_cmd, "--kinetic", "repo"]));
            assert_eq!(exp.kinetic_verb.as_deref(), Some("kinetic enable"));
        }

        assert!(explain_argv(&vecs(&["reset", "--hard", "HEAD~1"])).discards_worktree);
        assert!(explain_argv(&vecs(&["checkout", "--", "."])).discards_worktree);
        assert!(explain_argv(&vecs(&["restore", "README.md"])).discards_worktree);
        assert!(!explain_argv(&vecs(&["restore", "--staged", "README.md"])).discards_worktree);
        assert!(explain_argv(&vecs(&["clean", "-fd"])).discards_worktree);
        assert!(explain_argv(&vecs(&["stash"])).discards_worktree);
        assert!(!explain_argv(&vecs(&["stash", "list"])).discards_worktree);

        assert!(explain_argv(&vecs(&["add", "-A"])).stages_all);
        assert!(explain_argv(&vecs(&["add", "."])).stages_all);
        assert!(!explain_argv(&vecs(&["add", "README.md"])).stages_all);
        assert!(explain_argv(&vecs(&["commit", "-am", "msg"])).stages_all);

        assert!(explain_argv(&vecs(&["commit", "--no-verify", "-m", "x"])).no_verify);
        assert!(explain_argv(&vecs(&["commit", "-nm", "x"])).no_verify);
        assert!(explain_argv(&vecs(&["push", "--no-verify", "origin", "main"])).no_verify);
        let dry_push = explain_argv(&vecs(&["push", "-n", "origin", "main"]));
        assert!(dry_push.read_only);
        assert!(!dry_push.no_verify);
    }
}
