//! `arks-hub` — forge collaboration surface (local forge API and native HTTPS client).
//!
//! Wired as flat forge leaves (`arks pr|issue|auth|…`) and transitional
//! `arks hub …`. Library-only. MUST NOT spawn `gh` or `git`.
//!
//! Local forge host: `arks hub serve` or the forge module under `arks serve`
//! ([[sot:root/arks-self-host-server]]).
//!
//! Cite: `.spec/sot/arks-hub-cli-surface.sot.md`,
//! `.spec/sot/arks-cli-personality-factory.sot.md`

#![forbid(unsafe_code)]
#![recursion_limit = "256"]

pub mod device_flow;
mod forge;
pub mod github_app;
mod http_min;
pub mod jq;
mod key_formats;
mod leaves;
mod local_tls_smoke;
pub mod sealed_box;
pub mod serve;
mod sqlite_compat;
mod sqlite_store;
pub mod stack;
mod store;

use http_min::http_exchange;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

pub use forge::push_rules::{PushRefUpdate, push_verdicts};
pub use serve::{
    DEFAULT_FORGE_LISTEN, ForgeListenRebindSlot, ForgeServeOptions, ServeError,
    default_forge_data_dir, forge_serve_scheme, serve_forge_api, spawn_forge_api,
};

/// Unified metadata entry for a flat forge client command exposed under `arks` and `gh`.
#[derive(Debug, Clone, Copy)]
pub struct HubCommandSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub subcommands: &'static [&'static str],
    pub flags: &'static [&'static str],
    pub summary: &'static str,
    pub show_in_top_help: bool,
}

/// Authoritative flat forge client command catalog shared with the CLI factory and completions.
pub const HUB_COMMAND_CATALOG: &[HubCommandSpec] = &[
    HubCommandSpec {
        name: "auth",
        aliases: &[],
        subcommands: &["login", "logout", "status", "token"],
        flags: &[
            "--hostname",
            "--git-protocol",
            "--scopes",
            "--with-token",
            "--web",
            "--user",
            "--show-token",
            "--json",
            "--help",
        ],
        summary: "Authenticate with a forge host",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "pr",
        aliases: &[],
        subcommands: &[
            "list", "view", "create", "checkout", "merge", "review", "diff", "checks", "close",
            "reopen",
        ],
        flags: &[
            "--repo",
            "--state",
            "--limit",
            "--base",
            "--head",
            "--title",
            "--body",
            "--draft",
            "--label",
            "--assignee",
            "--reviewer",
            "--merge",
            "--squash",
            "--rebase",
            "--approve",
            "--comment",
            "--request-changes",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--help",
        ],
        summary: "Manage pull requests",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "issue",
        aliases: &[],
        subcommands: &[
            "list", "view", "create", "edit", "comment", "close", "reopen",
        ],
        flags: &[
            "--repo",
            "--state",
            "--limit",
            "--title",
            "--body",
            "--body-file",
            "--label",
            "--assignee",
            "--milestone",
            "--author",
            "--search",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--help",
        ],
        summary: "Manage issues",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "release",
        aliases: &[],
        subcommands: &["list", "view", "create", "download", "upload", "delete"],
        flags: &[
            "--repo",
            "--limit",
            "--title",
            "--notes",
            "--notes-file",
            "--target",
            "--draft",
            "--prerelease",
            "--generate-notes",
            "--pattern",
            "--dir",
            "--clobber",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--yes",
            "--help",
        ],
        summary: "Manage releases",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "run",
        aliases: &[],
        subcommands: &["list", "view", "watch", "rerun", "cancel"],
        flags: &[
            "--repo",
            "--workflow",
            "--branch",
            "--status",
            "--limit",
            "--log",
            "--log-failed",
            "--interval",
            "--exit-status",
            "--failed",
            "--name",
            "--dir",
            "--json",
            "--jq",
            "--template",
            "--help",
        ],
        summary: "Inspect and manage workflow runs",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "workflow",
        aliases: &[],
        subcommands: &["list", "view", "run", "enable", "disable"],
        flags: &[
            "--repo",
            "--all",
            "--limit",
            "--ref",
            "--raw-field",
            "--field",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--help",
        ],
        summary: "Inspect and trigger forge workflows",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "cache",
        aliases: &[],
        subcommands: &["list", "delete"],
        flags: &[
            "--repo",
            "--key",
            "--ref",
            "--limit",
            "--succeed-on-no-caches",
            "--json",
            "--jq",
            "--template",
            "--help",
        ],
        summary: "Manage forge action caches",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "secret",
        aliases: &[],
        subcommands: &["list", "set", "delete"],
        flags: &[
            "--repo",
            "--env",
            "--org",
            "--body",
            "--json",
            "--jq",
            "--template",
            "--help",
        ],
        summary: "Manage repository and organization secrets",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "variable",
        aliases: &[],
        subcommands: &["list", "get", "set", "delete"],
        flags: &[
            "--repo",
            "--env",
            "--org",
            "--body",
            "--json",
            "--jq",
            "--template",
            "--help",
        ],
        summary: "Manage repository and organization variables",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "label",
        aliases: &[],
        subcommands: &["list", "create", "edit", "delete"],
        flags: &[
            "--repo",
            "--color",
            "--description",
            "--name",
            "--limit",
            "--order",
            "--sort",
            "--search",
            "--force",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--yes",
            "--help",
        ],
        summary: "Manage labels",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "milestone",
        aliases: &[],
        subcommands: &["list", "create", "edit", "delete"],
        flags: &[
            "--repo",
            "--state",
            "--limit",
            "--title",
            "--description",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--yes",
            "--help",
        ],
        summary: "Manage milestones",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "search",
        aliases: &[],
        subcommands: &["issues", "prs", "repos", "code", "commits"],
        flags: &[
            "--repo",
            "--owner",
            "--state",
            "--label",
            "--author",
            "--assignee",
            "--language",
            "--sort",
            "--order",
            "--limit",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--help",
        ],
        summary: "Search issues, pull requests, repositories, code, and commits",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "api",
        aliases: &[],
        subcommands: &[],
        flags: &[
            "--method",
            "--field",
            "--raw-field",
            "--header",
            "--input",
            "--paginate",
            "--slurp",
            "--include",
            "--silent",
            "--verbose",
            "--jq",
            "--template",
            "--help",
        ],
        summary: "Make an authenticated forge API request",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "org",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--limit", "--help"],
        summary: "Manage organizations",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "ruleset",
        aliases: &["rs"],
        subcommands: &["list", "view", "check"],
        flags: &[
            "--repo",
            "--org",
            "--limit",
            "--parents",
            "--default",
            "--web",
            "--help",
        ],
        summary: "Inspect repository rulesets (alias: rs)",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "ssh-key",
        aliases: &[],
        subcommands: &["list", "add", "delete"],
        flags: &["--title", "--type", "--yes", "--help"],
        summary: "Manage SSH keys",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "gpg-key",
        aliases: &[],
        subcommands: &["list", "add", "delete"],
        flags: &["--title", "--yes", "--help"],
        summary: "Manage GPG keys",
        show_in_top_help: true,
    },
    HubCommandSpec {
        name: "alias",
        aliases: &[],
        subcommands: &["list", "set", "delete"],
        flags: &["--clobber", "--shell", "--all", "--help"],
        summary: "Manage command aliases",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "co",
        aliases: &[],
        subcommands: &[],
        flags: &[
            "--repo",
            "--branch",
            "--detach",
            "--force",
            "--recurse-submodules",
            "--help",
        ],
        summary: "Shorthand for `pr checkout`",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "browse",
        aliases: &[],
        subcommands: &[],
        flags: &[
            "--repo",
            "--branch",
            "--commit",
            "--blame",
            "--no-browser",
            "--projects",
            "--releases",
            "--settings",
            "--wiki",
            "--help",
        ],
        summary: "Print the forge URL for the current repository",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "gist",
        aliases: &[],
        subcommands: &["list", "view", "create", "edit", "delete"],
        flags: &[
            "--desc",
            "--filename",
            "--public",
            "--secret",
            "--limit",
            "--filter",
            "--include-content",
            "--files",
            "--raw",
            "--add",
            "--remove",
            "--web",
            "--yes",
            "--help",
        ],
        summary: "Manage gists",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "discussion",
        aliases: &[],
        subcommands: &["list", "view", "create"],
        flags: &[
            "--repo",
            "--title",
            "--body",
            "--body-file",
            "--category",
            "--label",
            "--state",
            "--author",
            "--search",
            "--answered",
            "--sort",
            "--order",
            "--limit",
            "--comments",
            "--json",
            "--jq",
            "--template",
            "--web",
            "--yes",
            "--help",
        ],
        summary: "Manage repository discussions",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "project",
        aliases: &[],
        subcommands: &["list", "view", "create"],
        flags: &[
            "--owner",
            "--title",
            "--description",
            "--closed",
            "--limit",
            "--format",
            "--jq",
            "--template",
            "--repo",
            "--undo",
            "--visibility",
            "--web",
            "--help",
        ],
        summary: "Manage forge projects",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "skill",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "List forge skills",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "agent-task",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "List forge agent tasks",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "preview",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--repo", "--help"],
        summary: "List forge previews",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "licenses",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "Print common SPDX license identifiers",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "attestation",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "List repository attestations",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "codespace",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "Platform-specific codespaces command",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "extension",
        aliases: &[],
        subcommands: &[],
        flags: &["--help"],
        summary: "Platform-specific extensions command",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "copilot",
        aliases: &[],
        subcommands: &[],
        flags: &["--help"],
        summary: "Platform-specific copilot command",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "event",
        aliases: &[],
        subcommands: &["list"],
        flags: &["--help"],
        summary: "List repository events",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "inbox",
        aliases: &[],
        subcommands: &[],
        flags: &["--org", "--exclude", "--help"],
        summary: "Forge status alias",
        show_in_top_help: false,
    },
    HubCommandSpec {
        name: "forge-config",
        aliases: &[],
        subcommands: &[],
        flags: &["--help"],
        summary: "Show forge client API, token, and data paths",
        show_in_top_help: false,
    },
];

/// Flat / hub groups shown in help and completions.
pub const GROUPS: &[&str] = &[
    "auth",
    "pr",
    "issue",
    "release",
    "repo",
    "label",
    "search",
    "status",
    "api",
    "org",
    "config",
    "alias",
    "completion",
    "co",
    "browse",
    "gist",
    "discussion",
    "project",
    "milestone",
    "skill",
    "agent-task",
    "preview",
    "licenses",
    "ssh-key",
    "gpg-key",
    "ruleset",
    "rs",
    "workflow",
    "run",
    "cache",
    "secret",
    "variable",
    "extension",
    "copilot",
    "inbox",
    "forge-config",
    "serve",
    "smoke",
];

/// Matrix groups kept as explicit OUT refuse (exit 2, no network call).
///
/// `extension` / `copilot` are marketplace / vendor depth. `attestation`,
/// `codespace`, and `event` remain GitHub-proprietary OUT groups
/// ([[adr:root/20261119230000]], [[sot:root/v0-2-0-scope-expansion]] §3).
pub const HUB_OUT_GROUPS: &[&str] = &["extension", "copilot", "attestation", "codespace", "event"];

/// Refuse reason for GitHub-platform-only groups and leaves.
const PLATFORM_ONLY_WHY: &str = "GitHub-platform-only services (attestations/Codespaces/Event Streams) are \
     out of scope for the arks forge";

pub const HUB_HELP_TEXT: &str = "\
arks hub — forge collaboration client (prefer flat `arks pr`, `arks issue`, …)

USAGE:
    arks hub [OPTIONS] <COMMAND>
    arks <COMMAND> …   (flat forge commands under `arks` / `gh` personality)

COMMANDS (gh-compatible CLI):
    auth          login|logout|status|switch|token|refresh (multi-account hosts file)
    pr            create|list|status|view|diff|edit|close|reopen|comment|merge|ready|
                  review|checks|lock|unlock|update-branch|revert|checkout (alias: co)
    issue         create|list|status|view|close|reopen|comment|edit|delete|lock|unlock|
                  pin|unpin|transfer|develop|artifact
    repo          create|list|view|edit|delete|fork|rename|archive|unarchive|set-default|
                  clone|sync|read-dir|read-file|gitignore|license|autolink|deploy-key
    release       create|list|view|upload|download|edit|delete|delete-asset
    workflow      list|view|run|enable|disable
    run           list|view|watch|rerun|cancel|delete|download
    cache         list|delete
    variable      list|get|set|delete
    secret        list|set|delete
    label         list|create|edit|delete|clone
    ruleset, rs   list|view|check (repository rulesets)
    search        issues|prs|repos|code|commits
    status        Assigned issues / pull requests, review requests, mentions
    browse        Print the forge URL (never launches a browser)
    api           Authenticated request to the forge REST API
    org           list
    config        get|set|list|clear-cache (forge client settings; not git config)
    alias         set|list|delete|import
    completion    Shell completion script
    gist, project, discussion, ssh-key, gpg-key
                  Forge collaboration resources
    milestone     list|create|edit|close|delete
    serve         Local forge API listen (transitional — prefer `arks serve`)
    review        Use `arks pr review`

ENV:
    ARKS_HUB_API         default http://127.0.0.1:3920 for local mode
    ARKS_HUB_TOKEN_FILE  token path
    ARKS_HUB_REPO        owner/name
    ARKS_HUB_DATA        serve data dir
    ARKS_HUB_HOSTS_FILE  accounts file (default ~/.config/arks/hub-hosts.json)

Native client — never spawns git or gh.
";

pub fn print_help() {
    eprintln!("{HUB_HELP_TEXT}");
}

/// Run hub / flat-forge argv (everything after `arks hub`, or a flat leaf + args).
/// Set when the CLI runs under personality `gh`: forge usage failures then exit
/// 1 like gh (flag and argument errors), instead of the arks usage class 2.
static GH_FAITHFUL_EXIT: AtomicBool = AtomicBool::new(false);

/// Select gh-faithful usage exits (`.spec/sot/arks-cli-output-exit-contract.sot.md`).
pub fn set_gh_faithful_exit(on: bool) {
    GH_FAITHFUL_EXIT.store(on, Ordering::Relaxed);
}

/// Exit code for a forge usage failure under the current personality.
pub(crate) fn usage_exit() -> ExitCode {
    if GH_FAITHFUL_EXIT.load(Ordering::Relaxed) {
        ExitCode::from(1)
    } else {
        ExitCode::from(2)
    }
}

pub fn run_from_args(args: &[String]) -> ExitCode {
    let Some(first) = args.first() else {
        print_help();
        return ExitCode::from(2);
    };

    match first.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            ExitCode::SUCCESS
        }
        "-V" | "--version" | "version" => {
            println!("arks hub {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "serve" => match serve::run_serve(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("arks hub serve: {e}");
                ExitCode::from(e.exit_code())
            }
        },
        "auth" => leaves::dispatch(
            "auth",
            leaves::misc::AUTH_HELP,
            &args[1..],
            leaves::misc::auth,
        ),
        "pr" => leaves::dispatch("pr", leaves::pr::HELP, &args[1..], leaves::pr::run),
        "issue" => leaves::dispatch("issue", leaves::issue::HELP, &args[1..], leaves::issue::run),
        "repo" => match args.get(1).map(String::as_str) {
            Some("autolink") => leaves::dispatch(
                "repo autolink",
                leaves::autolink::HELP,
                &args[2..],
                leaves::autolink::run,
            ),
            Some("deploy-key") => leaves::dispatch(
                "repo deploy-key",
                leaves::keys::DEPLOY_HELP,
                &args[2..],
                leaves::keys::run_deploy,
            ),
            _ => leaves::dispatch("repo", leaves::repo::HELP, &args[1..], leaves::repo::run),
        },
        "label" => leaves::dispatch("label", leaves::label::HELP, &args[1..], leaves::label::run),
        "release" => leaves::dispatch(
            "release",
            leaves::release::HELP,
            &args[1..],
            leaves::release::run,
        ),
        "milestone" => leaves::dispatch(
            "milestone",
            leaves::milestone::HELP,
            &args[1..],
            leaves::milestone::run,
        ),
        "review" => cmd_review_refuse(&args[1..]),
        "gist" => leaves::dispatch("gist", leaves::gist::HELP, &args[1..], leaves::gist::run),
        "project" => leaves::dispatch(
            "project",
            leaves::project::HELP,
            &args[1..],
            leaves::project::run,
        ),
        "discussion" => leaves::dispatch(
            "discussion",
            leaves::discussion::HELP,
            &args[1..],
            leaves::discussion::run,
        ),
        "ssh-key" => leaves::dispatch(
            "ssh-key",
            leaves::keys::SSH_HELP,
            &args[1..],
            leaves::keys::run_ssh,
        ),
        "gpg-key" => leaves::dispatch(
            "gpg-key",
            leaves::keys::GPG_HELP,
            &args[1..],
            leaves::keys::run_gpg,
        ),
        "ruleset" | "rs" => leaves::dispatch(
            "ruleset",
            leaves::ruleset::HELP,
            &args[1..],
            leaves::ruleset::run,
        ),
        "workflow" => leaves::dispatch(
            "workflow",
            leaves::actions::WORKFLOW_HELP,
            &args[1..],
            leaves::actions::workflow,
        ),
        "run" => leaves::dispatch(
            "run",
            leaves::actions::RUN_HELP,
            &args[1..],
            leaves::actions::run,
        ),
        "cache" => leaves::dispatch(
            "cache",
            leaves::actions::CACHE_HELP,
            &args[1..],
            leaves::actions::cache,
        ),
        "variable" => leaves::dispatch(
            "variable",
            leaves::actions::VARIABLE_HELP,
            &args[1..],
            leaves::actions::variable,
        ),
        "secret" => leaves::dispatch(
            "secret",
            leaves::actions::SECRET_HELP,
            &args[1..],
            leaves::actions::secret,
        ),
        "licenses" => cmd_licenses(&args[1..]),
        "skill" => cmd_out_local_list("skill", &args[1..], "/user/skills", false),
        "preview" => cmd_out_local_list(
            "preview",
            &args[1..],
            "/repos/{owner}/{repo}/previews",
            true,
        ),
        "agent-task" => cmd_out_local_list("agent-task", &args[1..], "/user/agent-tasks", false),
        "browse" => leaves::flat(
            "browse",
            leaves::misc::BROWSE_HELP,
            &args[1..],
            leaves::misc::browse,
        ),
        "inbox" => {
            eprintln!("arks hub inbox → status (demoted alias)");
            leaves::flat(
                "status",
                leaves::misc::STATUS_HELP,
                &args[1..],
                leaves::misc::status,
            )
        }
        "forge-config" => cmd_forge_config(&args[1..]),
        "alias" => leaves::flat(
            "alias",
            leaves::misc::ALIAS_HELP,
            &args[1..],
            leaves::misc::alias,
        ),
        "completion" => leaves::flat(
            "completion",
            "arks completion -s {bash|zsh|fish|powershell} — print a shell completion script",
            &args[1..],
            leaves::misc::completion,
        ),
        "config" => leaves::flat(
            "config",
            leaves::misc::CONFIG_HELP,
            &args[1..],
            leaves::misc::config,
        ),
        "org" => leaves::flat(
            "org",
            "arks org list [-L <n>] — organizations (owners) on the arks forge",
            &args[1..],
            leaves::misc::org,
        ),
        "search" => leaves::dispatch(
            "search",
            leaves::search::HELP,
            &args[1..],
            leaves::search::run,
        ),
        "api" => leaves::flat("api", leaves::misc::API_HELP, &args[1..], leaves::misc::api),
        "smoke" => cmd_https_smoke(&args[1..]),
        "status" => leaves::flat(
            "status",
            leaves::misc::STATUS_HELP,
            &args[1..],
            leaves::misc::status,
        ),
        "co" => {
            let mut forwarded = vec!["checkout".to_string()];
            forwarded.extend(args[1..].iter().cloned());
            leaves::dispatch("pr", leaves::pr::HELP, &forwarded, leaves::pr::run)
        }
        cmd if HUB_OUT_GROUPS.contains(&cmd) => cmd_out_explicit_refuse(cmd, &args[1..]),
        cmd if GROUPS.contains(&cmd) => {
            if args.get(1).map(String::as_str) == Some("--help")
                || args.get(1).map(String::as_str) == Some("-h")
                || args.get(1).map(String::as_str) == Some("help")
            {
                eprintln!("arks hub {cmd}: command group is not supported against local forge");
                return ExitCode::SUCCESS;
            }
            eprintln!("arks hub: `{cmd}` is not supported by the local forge API");
            ExitCode::from(2)
        }
        other => {
            eprintln!("arks hub: unknown command `{other}`");
            print_help();
            ExitCode::from(2)
        }
    }
}

fn token_path() -> PathBuf {
    if let Ok(p) = env::var("ARKS_HUB_TOKEN_FILE") {
        return PathBuf::from(p);
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("arks").join("hub-token")
}

pub(crate) fn hosts_path() -> PathBuf {
    if let Ok(p) = env::var("ARKS_HUB_HOSTS_FILE") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    token_path()
        .parent()
        .map(|p| p.join("hub-hosts.json"))
        .unwrap_or_else(|| PathBuf::from("hub-hosts.json"))
}

pub(crate) fn normalize_forge_host(raw: &str) -> String {
    let stripped = raw
        .trim()
        .split_once("://")
        .map_or(raw.trim(), |(_, rest)| rest);
    let host = stripped.split('/').next().unwrap_or("").trim();
    let lower = host.to_ascii_lowercase();
    if lower == "api.github.com" {
        "github.com".into()
    } else {
        lower
    }
}

fn read_active_host_token(path: &std::path::Path, target_host: &str) -> Option<String> {
    if target_host.is_empty() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let root: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let hosts = root.get("hosts")?.as_object()?;
    let (_, entry) = hosts
        .iter()
        .find(|(k, _)| normalize_forge_host(k) == target_host)?;
    let accounts = entry.get("accounts")?.as_object()?;
    let active = entry.get("active").and_then(|v| v.as_str()).unwrap_or("");
    let acct = if !active.is_empty() {
        accounts.get(active)
    } else {
        accounts.values().next()
    }?;
    acct.get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn api_base() -> String {
    if let Ok(v) = env::var("ARKS_HUB_API") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(host) = env::var("GH_HOST") {
        let host = host.trim();
        if !host.is_empty() {
            if host.eq_ignore_ascii_case("github.com") {
                return "https://api.github.com".into();
            }
            return format!("https://{host}/api/v3");
        }
    }
    if let Some(remote_url) = discover_origin_remote_url()
        && let Some((Some(host), _, _)) = parse_remote_url(&remote_url)
        && host.eq_ignore_ascii_case("github.com")
    {
        return "https://api.github.com".into();
    }
    let has_local_hub_token_env = ["ARKS_HUB_TOKEN", "ARKS_HUB_TOKEN_FILE"]
        .iter()
        .any(|k| env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));
    let has_gh_token_env = ["GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .any(|k| env::var(k).ok().is_some_and(|v| !v.trim().is_empty()));
    if !has_local_hub_token_env && has_gh_token_env {
        return "https://api.github.com".into();
    }
    "http://127.0.0.1:3920".into()
}

pub(crate) fn read_token_for_base(base: &str) -> Option<String> {
    if let Ok(t) = env::var("ARKS_HUB_TOKEN") {
        let t = t.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    // Explicit ARKS_HUB_TOKEN_FILE wins over ambient GH_TOKEN/GITHUB_TOKEN (isolation).
    if let Ok(p) = env::var("ARKS_HUB_TOKEN_FILE") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return fs::read_to_string(trimmed)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(t) = env::var(var) {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    let target_host = normalize_forge_host(base);
    if let Some(tok) = read_active_host_token(&hosts_path(), &target_host) {
        return Some(tok);
    }
    let p = token_path();
    fs::read_to_string(&p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_token() -> Option<String> {
    read_token_for_base(&api_base())
}

/// Discover `remote.origin.url` from the enclosing Git repository's config in-process
/// (never spawns `git`).
fn discover_origin_remote_url() -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let repo = arks_repo::Repository::discover(&cwd).ok()?;
    let cfg_path = repo.common_dir().join("config");
    let text = fs::read_to_string(cfg_path).ok()?;
    parse_origin_url_from_config(&text)
}

fn parse_origin_url_from_config(text: &str) -> Option<String> {
    let mut in_origin = false;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let inner = line[1..line.len() - 1].trim();
            in_origin = if let Some((sec, rest)) = inner.split_once('"') {
                sec.trim().eq_ignore_ascii_case("remote")
                    && rest.rfind('"').is_some_and(|e| &rest[..e] == "origin")
            } else {
                false
            };
            continue;
        }
        if in_origin
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            let val = v.trim().trim_matches('"').to_string();
            if !val.is_empty() {
                found = Some(val);
            }
        }
    }
    found
}

/// Extract `(Option<host>, owner, repo)` from HTTPS, HTTP, `ssh://`, or SCP-like Git remote URLs.
pub(crate) fn parse_remote_url(raw: &str) -> Option<(Option<String>, String, String)> {
    let s = raw.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    let (host, path) = if let Some((_, rest)) = s.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let hostport = authority
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(authority);
        let host = if hostport.starts_with('[') {
            hostport
                .split_once(']')
                .map(|(h, _)| h.trim_start_matches('['))
                .unwrap_or(hostport)
        } else {
            hostport.split(':').next().unwrap_or(hostport)
        };
        (Some(host.to_string()), path)
    } else if let Some((left, path)) = s.split_once(':') {
        // SCP-like: `git@github.com:owner/repo.git` (avoid Windows drive letters like `C:\...`).
        if left.len() <= 1 || left.contains('/') || left.contains('\\') {
            return None;
        }
        let host = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left);
        (Some(host.to_string()), path)
    } else {
        return None;
    };
    let clean = path.trim_start_matches('/').trim_end_matches('/');
    let clean = clean.strip_suffix(".git").unwrap_or(clean);
    let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let owner = parts[parts.len() - 2].to_string();
    let repo = parts[parts.len() - 1].to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((host, owner, repo))
}

fn is_local_http(base: &str) -> bool {
    base.starts_with("http://127.")
        || base.starts_with("http://localhost")
        || base.starts_with("http://0.0.0.0")
        || base.starts_with("http://[::1]")
}

fn flag_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        for n in names {
            if args[i] == *n {
                return args.get(i + 1).map(String::as_str);
            }
            let prefix = format!("{n}=");
            if let Some(v) = args[i].strip_prefix(&prefix) {
                return Some(v);
            }
        }
        i += 1;
    }
    None
}

fn repo_slug(args: &[String]) -> Result<(String, String), String> {
    if let Some(r) = flag_value(args, &["--repo", "-R"]) {
        let (o, n) = r
            .split_once('/')
            .ok_or_else(|| "repo must be owner/name".to_string())?;
        return Ok((o.to_string(), n.to_string()));
    }
    if let Ok(r) = env::var("ARKS_HUB_REPO") {
        let r = r.trim();
        if !r.is_empty() {
            let (o, n) = r
                .split_once('/')
                .ok_or_else(|| "ARKS_HUB_REPO must be owner/name".to_string())?;
            return Ok((o.to_string(), n.to_string()));
        }
    }
    let st = load_hub_client_state();
    if let Some(r) = st.default_repo.as_deref().filter(|s| !s.is_empty()) {
        let (o, n) = r
            .split_once('/')
            .ok_or_else(|| "default_repo must be owner/name".to_string())?;
        return Ok((o.to_string(), n.to_string()));
    }
    if let Some(remote_url) = discover_origin_remote_url()
        && let Some((_, owner, name)) = parse_remote_url(&remote_url)
    {
        return Ok((owner, name));
    }
    Err("set ARKS_HUB_REPO=owner/name, --repo owner/name, or hub repo set-default".to_string())
}

fn require_api() -> Result<(String, String), String> {
    let base = api_base();
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(format!(
            "hub API base must be http:// or https:// (got {base})"
        ));
    }
    if base.starts_with("https://") {
        eprintln!("note: using native HTTPS client (no external `gh` subprocess)");
    }
    let tok = read_token().ok_or_else(|| "not logged in — arks hub auth login".to_string())?;
    Ok((base, tok))
}

/// Remote HTTPS forge diagnostic smoke against `https://` ARKS_HUB_API (or `--url`).
fn cmd_https_smoke(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks hub smoke [--url URL] [--path /user] [--out-refuse] [--local-tls]\n  \
             Diagnostic HTTPS smoke check for the native hub client.\n  \
             Set ARKS_HUB_API=https://... or pass --url.\n  \
             --local-tls: run against an ephemeral local self-signed HTTPS listener.\n  \
             --out-refuse: verify platform-only command groups return exit 2."
        );
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--out-refuse") {
        return cmd_hub_out_refuse_smoke();
    }
    if args.iter().any(|a| a == "--local-tls") {
        return cmd_hub_local_tls_smoke(args);
    }
    let path = flag_value(args, &["--path"]).unwrap_or("/user");
    let path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let url_override = flag_value(args, &["--url"]).map(str::to_string);
    let base = url_override.unwrap_or_else(api_base);
    let tok = read_token().unwrap_or_else(|| "local-dev-token".into());

    println!("hub_smoke=diagnostic");
    println!("base_url={base}");
    println!("path={path}");
    println!("spawns_gh=never");

    if base.starts_with("https://") {
        match http_exchange(&base, "GET", &path, Some(&tok), None) {
            Ok((code, body)) => {
                println!("https_smoke=ok");
                println!("http_status={code}");
                if !body.is_empty() {
                    let preview: String = body.chars().take(240).collect();
                    println!("body_preview={preview}");
                }
                if code >= 400 {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => {
                println!("https_smoke=fail");
                println!("error={e}");
                eprintln!("note: HTTPS forge smoke failed due to transport/TLS error");
                ExitCode::from(1)
            }
        }
    } else if is_local_http(&base) {
        println!("https_smoke=skipped");
        println!(
            "skip_reason=ARKS_HUB_API is local http ({base}); pass an https:// URL for HTTPS smoke"
        );
        match http_exchange(&base, "GET", &path, Some(&tok), None) {
            Ok((code, _)) => {
                println!("local_http_fallback=ok");
                println!("http_status={code}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                println!("local_http_fallback=fail");
                println!("error={e}");
                eprintln!(
                    "note: local HTTP forge unreachable — start `arks serve` or set ARKS_HUB_API=https://..."
                );
                ExitCode::from(1)
            }
        }
    } else if base.starts_with("http://") {
        println!("https_smoke=skipped");
        println!("skip_reason=non-https ARKS_HUB_API ({base}); use https:// for HTTPS smoke");
        ExitCode::from(2)
    } else {
        eprintln!("arks hub smoke: expected http:// or https:// base (got {base})");
        ExitCode::from(2)
    }
}

/// Local self-signed HTTPS client path smoke check.
fn cmd_hub_local_tls_smoke(args: &[String]) -> ExitCode {
    let path = flag_value(args, &["--path"]).unwrap_or("/user");
    println!("hub_smoke=diagnostic");
    println!("local_tls_smoke=running");
    println!("spawns_gh=never");
    match local_tls_smoke::run_local_https_smoke(path) {
        Ok((addr, status, body)) => {
            println!("listen=https://{addr}");
            println!("http_status={status}");
            let preview: String = body.chars().take(240).collect();
            if !preview.is_empty() {
                println!("body_preview={preview}");
            }
            if (200..300).contains(&status) {
                println!("local_tls_smoke=ok");
                ExitCode::SUCCESS
            } else {
                println!("local_tls_smoke=http_{status}");
                ExitCode::from(1)
            }
        }
        Err(e) => {
            println!("local_tls_smoke=fail");
            println!("error={e}");
            ExitCode::from(1)
        }
    }
}

/// Diagnostic out-of-scope refuse smoke: prove every `HUB_OUT_GROUPS` leaf stays exit 2.
/// Never spawns `gh`.
fn cmd_hub_out_refuse_smoke() -> ExitCode {
    println!("hub_smoke=diagnostic");
    println!("out_refuse_smoke=running");
    println!("spawns_gh=never");
    let mut failed = false;
    for name in HUB_OUT_GROUPS {
        let code = cmd_out_explicit_refuse(name, &[]);
        let ok = code == ExitCode::from(2);
        println!("out_group={name}");
        println!("out_expect=2");
        if ok {
            println!("out_status=refuse_ok");
        } else {
            println!("out_status=refuse_unexpected");
            failed = true;
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Explicit refusal for platform-only marketplace/vendor command groups.
fn cmd_out_explicit_refuse(name: &str, args: &[String]) -> ExitCode {
    if args.first().map(String::as_str) == Some("--help")
        || args.first().map(String::as_str) == Some("-h")
        || args.first().map(String::as_str) == Some("help")
    {
        eprintln!(
            "arks hub {name}: not supported by the local arks forge (platform-specific vendor service)."
        );
        return ExitCode::SUCCESS;
    }
    let why = match name {
        "extension" => "GitHub Marketplace / IDE extensions are platform-specific",
        "copilot" => "GitHub Copilot / vendor assistant APIs are platform-specific",
        _ => PLATFORM_ONLY_WHY,
    };
    eprintln!("arks hub: `{name}` is not supported by the local forge — {why}");
    ExitCode::from(2)
}

/// `arks hub review`: refused duplicate of `pr review`. No forge call.
fn cmd_review_refuse(args: &[String]) -> ExitCode {
    let why = "top-level `review` duplicates `pr review`; use `arks hub pr review`";
    if matches!(
        args.first().map(String::as_str),
        Some("-h" | "--help" | "help")
    ) {
        eprintln!(
            "arks review: {why}\nUse: arks hub pr review [<number>] --approve|--comment|--request-changes -b <body>"
        );
        return ExitCode::SUCCESS;
    }
    eprintln!("arks review: {why}");
    usage_exit()
}

/// List items from a local forge endpoint or fall back to an empty JSON array.
fn cmd_out_local_list(name: &str, args: &[String], path_tmpl: &str, needs_repo: bool) -> ExitCode {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    if matches!(sub, "-h" | "--help" | "help") {
        eprintln!("arks hub {name} [list] — list {name} from the configured forge API");
        return ExitCode::SUCCESS;
    }
    if !matches!(sub, "" | "list") {
        eprintln!("arks hub {name} {sub}: only `list` is supported");
        return ExitCode::from(2);
    }
    let path = if needs_repo {
        let (owner, repo) = match repo_slug(args) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("arks hub {name}: {e}");
                return ExitCode::from(2);
            }
        };
        path_tmpl
            .replace("{owner}", &owner)
            .replace("{repo}", &repo)
    } else {
        path_tmpl.to_string()
    };
    let (base, tok) = match require_api() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("arks hub {name} list: {e}");
            println!("[]");
            return ExitCode::SUCCESS;
        }
    };
    match http_exchange(&base, "GET", &path, Some(&tok), None) {
        Ok((code, body)) => {
            if code >= 400 {
                println!("[]");
                ExitCode::SUCCESS
            } else {
                println!("{body}");
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            println!("[]");
            eprintln!("arks hub {name} list: forge request failed ({e})");
            ExitCode::SUCCESS
        }
    }
}

/// Common SPDX license identifiers.
fn cmd_licenses(args: &[String]) -> ExitCode {
    let sub = args.first().map(String::as_str).unwrap_or("list");
    match sub {
        "" | "list" | "-h" | "--help" | "help" => {
            if matches!(sub, "-h" | "--help" | "help") {
                eprintln!("arks hub licenses [list] — print common SPDX license identifiers");
                return ExitCode::SUCCESS;
            }
            const IDS: &[&str] = &[
                "MIT",
                "Apache-2.0",
                "BSD-3-Clause",
                "BSD-2-Clause",
                "GPL-3.0-only",
                "GPL-3.0-or-later",
                "LGPL-3.0-only",
                "MPL-2.0",
                "Unlicense",
                "CC0-1.0",
            ];
            for id in IDS {
                println!("{id}");
            }
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("arks hub licenses {other}: only `list` is supported");
            ExitCode::from(2)
        }
    }
}

fn cmd_forge_config(args: &[String]) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks hub forge-config — show hub client API, token, and data paths (distinct from `arks config` and `arks serve config`)"
        );
        return ExitCode::SUCCESS;
    }
    println!("api={}", api_base());
    println!("token_file={}", token_path().display());
    println!("data_dir={}", store::HubStore::data_dir().display());
    ExitCode::SUCCESS
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct HubClientState {
    #[serde(default)]
    config: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    aliases: std::collections::BTreeMap<String, String>,
    /// Default `owner/name` for repo_slug when env/--repo unset (IW-HUB-STUBS).
    #[serde(default)]
    default_repo: Option<String>,
}

fn hub_client_state_path() -> PathBuf {
    if let Ok(p) = env::var("ARKS_HUB_CLIENT_STATE") {
        return PathBuf::from(p);
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("arks").join("hub-client.json")
}

fn load_hub_client_state() -> HubClientState {
    let p = hub_client_state_path();
    fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_hub_client_state(st: &HubClientState) -> Result<(), String> {
    let p = hub_client_state_path();
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let raw = serde_json::to_string_pretty(st).map_err(|e| e.to_string())?;
    fs::write(&p, raw).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn platform_only_groups_refuse_exit_2() {
        for g in ["attestation", "codespace", "event"] {
            assert!(
                HUB_OUT_GROUPS.contains(&g),
                "{g} missing from HUB_OUT_GROUPS"
            );
            assert!(!GROUPS.contains(&g), "{g} still listed as a hub group");
            assert_eq!(
                run_from_args(&argv(&format!("{g} list --repo local/x"))),
                ExitCode::from(2),
                "{g} list"
            );
        }
        // E2: Actions groups are promoted into GROUPS and respond to --help with exit 0.
        for g in ["run", "workflow", "cache", "secret", "variable"] {
            assert!(!HUB_OUT_GROUPS.contains(&g), "{g} still in HUB_OUT_GROUPS");
            assert!(GROUPS.contains(&g), "{g} missing from GROUPS");
            assert_eq!(
                run_from_args(&argv(&format!("{g} --help"))),
                ExitCode::SUCCESS,
                "{g} --help"
            );
        }
    }

    /// Q18 rule 12c: `review` refuses without a forge call.
    #[test]
    fn review_group_refuses_exit_2() {
        for leaf in ["review", "review list", "review 1 --approve"] {
            assert_eq!(run_from_args(&argv(leaf)), ExitCode::from(2), "{leaf}");
        }
        assert_eq!(run_from_args(&argv("review --help")), ExitCode::SUCCESS);
        assert!(!GROUPS.contains(&"review"), "review is not a hub group");
    }

    /// Q18 rule 12b: transitional serve exits 2 on bad argv before binding.
    #[test]
    fn hub_serve_bad_argv_exit_2() {
        for leaf in [
            "serve --listen",
            "serve --listen nonsense",
            "serve --listen 127.0.0.1",
            "serve --tls-cert x",
            "serve extra",
            "serve --data",
        ] {
            assert_eq!(run_from_args(&argv(leaf)), ExitCode::from(2), "{leaf}");
        }
        assert_eq!(run_from_args(&argv("serve --help")), ExitCode::SUCCESS);
    }

    #[test]
    fn platform_only_leaves_refuse_exit_2() {
        for leaf in ["release verify v1", "release verify-asset v1 a.bin"] {
            assert_eq!(run_from_args(&argv(leaf)), ExitCode::from(2), "{leaf}");
        }
    }

    /// Formerly `later` in-scope rows are wired leaves now (not OUT, not refused).
    #[test]
    fn formerly_later_rows_are_in_scope_groups() {
        for g in ["ruleset", "rs", "browse"] {
            assert!(!HUB_OUT_GROUPS.contains(&g), "{g} still OUT");
            assert!(GROUPS.contains(&g), "{g} missing from GROUPS");
        }
        // Help works without a forge.
        for leaf in [
            "ruleset --help",
            "pr checks --help",
            "repo gitignore --help",
        ] {
            assert_eq!(run_from_args(&argv(leaf)), ExitCode::SUCCESS, "{leaf}");
        }
    }

    #[test]
    fn parse_remote_url_handles_https_http_ssh_and_scp() {
        assert_eq!(
            parse_remote_url("https://github.com/modootoday/arks.git"),
            Some((
                Some("github.com".into()),
                "modootoday".into(),
                "arks".into()
            ))
        );
        assert_eq!(
            parse_remote_url("http://127.0.0.1:3920/local/dogfood.git"),
            Some((Some("127.0.0.1".into()), "local".into(), "dogfood".into()))
        );
        assert_eq!(
            parse_remote_url("git@github.com:modootoday/arks.git"),
            Some((
                Some("github.com".into()),
                "modootoday".into(),
                "arks".into()
            ))
        );
        assert_eq!(
            parse_remote_url("ssh://git@github.com:22/modootoday/arks/"),
            Some((
                Some("github.com".into()),
                "modootoday".into(),
                "arks".into()
            ))
        );
        assert_eq!(parse_remote_url("C:\\local\\repo"), None);
    }

    #[test]
    fn parse_origin_url_from_config_reads_last_origin_url() {
        let cfg = "\
[core]
\trepositoryformatversion = 0
[remote \"upstream\"]
\turl = https://example.com/other/repo.git
[remote \"origin\"]
\turl = https://github.com/modootoday/arks.git
\tfetch = +refs/heads/*:refs/remotes/origin/*
";
        assert_eq!(
            parse_origin_url_from_config(cfg).as_deref(),
            Some("https://github.com/modootoday/arks.git")
        );
    }

    #[test]
    fn hub_command_catalog_has_no_duplicates_and_routes_every_entry() {
        let mut seen = std::collections::BTreeSet::new();
        assert!(!HUB_COMMAND_CATALOG.is_empty());
        for spec in HUB_COMMAND_CATALOG {
            assert!(!spec.name.is_empty(), "catalog entry has empty name");
            assert!(
                !spec.summary.is_empty(),
                "catalog entry `{}` has empty summary",
                spec.name
            );
            assert!(
                seen.insert(spec.name),
                "duplicate command name `{}` in HUB_COMMAND_CATALOG",
                spec.name
            );
            assert!(
                GROUPS.contains(&spec.name) || HUB_OUT_GROUPS.contains(&spec.name),
                "`{}` missing from GROUPS/HUB_OUT_GROUPS",
                spec.name
            );
            assert_eq!(
                run_from_args(&[spec.name.to_string(), "--help".to_string()]),
                ExitCode::SUCCESS,
                "`{} --help` must succeed",
                spec.name
            );
            for &alias in spec.aliases {
                assert!(
                    seen.insert(alias),
                    "duplicate alias `{alias}` in HUB_COMMAND_CATALOG"
                );
                assert!(
                    GROUPS.contains(&alias) || HUB_OUT_GROUPS.contains(&alias),
                    "alias `{alias}` missing from GROUPS/HUB_OUT_GROUPS"
                );
                assert_eq!(
                    run_from_args(&[alias.to_string(), "--help".to_string()]),
                    ExitCode::SUCCESS,
                    "alias `{alias} --help` must succeed"
                );
            }
            let mut sub_seen = std::collections::BTreeSet::new();
            for &sub in spec.subcommands {
                assert!(
                    sub_seen.insert(sub),
                    "duplicate subcommand `{sub}` in `{}`",
                    spec.name
                );
            }
            let mut flag_seen = std::collections::BTreeSet::new();
            for &flag in spec.flags {
                assert!(
                    flag.starts_with('-'),
                    "flag `{flag}` in `{}` must start with '-'",
                    spec.name
                );
                assert!(
                    flag_seen.insert(flag),
                    "duplicate flag `{flag}` in `{}`",
                    spec.name
                );
            }
        }
    }

    #[test]
    fn normalize_forge_host_maps_api_github_to_github_com() {
        assert_eq!(normalize_forge_host("https://api.github.com"), "github.com");
        assert_eq!(normalize_forge_host("https://github.com/"), "github.com");
        assert_eq!(
            normalize_forge_host("http://127.0.0.1:3920"),
            "127.0.0.1:3920"
        );
    }

    #[test]
    fn read_active_host_token_reads_normalized_host_entry() {
        let dir = std::env::temp_dir().join(format!("arks-hub-hosts-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hosts_file = dir.join("hub-hosts.json");
        std::fs::write(
            &hosts_file,
            r#"{"hosts":{"github.com":{"active":"alice","accounts":{"alice":{"token":"tok_gh_123","git_protocol":"https"}}}}}"#,
        )
        .unwrap();
        assert_eq!(
            read_active_host_token(&hosts_file, &normalize_forge_host("https://api.github.com"))
                .as_deref(),
            Some("tok_gh_123")
        );
        assert_eq!(
            read_active_host_token(&hosts_file, "forge.example.com"),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hub_help_documents_implemented_actions_leaves() {
        for cmd in [
            "workflow", "run", "cache", "variable", "secret", "pr", "issue", "release", "api",
        ] {
            assert!(
                HUB_HELP_TEXT.contains(cmd),
                "HUB_HELP_TEXT missing documented command {cmd:?}"
            );
        }
    }
}
