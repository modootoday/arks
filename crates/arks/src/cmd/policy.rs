//! Repository workflow policy enforcement and query CLI (`#763`).
//!
//! Enforces `.arks/policy.toml` fail-closed at command dispatch and exposes
//! `arks policy show [--json]` and `arks policy check [--json] -- <argv...>`.

use crate::error::{CliError, CliResult};
use crate::factory::effects::{
    EFF_REF_DELETE, EFF_REF_MOVE, EFF_REMOTE_PUBLISH, ExplainedEffects, explain_argv,
};
use arks_config::{DraftInMainCheckoutPolicy, KineticScopeRules, RepoPolicy, TrunkMode};
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PolicyViolation {
    pub key: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub land_command: Option<String>,
}

#[derive(Debug, Serialize)]
struct PolicyShowJson<'a> {
    schema: &'static str,
    found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trunk: Option<TrunkJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    refs: Option<RefsJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kinetic: Option<KineticJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<WorkspaceJson<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<WorktreeJson>,
    #[serde(rename = "override", skip_serializing_if = "Option::is_none")]
    override_policy: Option<OverrideJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<AgentJson>,
}

#[derive(Debug, Serialize)]
struct TrunkJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    integrate: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attach_head: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    land_command: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct RefsJson<'a> {
    protected: &'a [String],
    forbid_force: bool,
    forbid_new_branches: bool,
}

fn slice_is_empty(s: &&[String]) -> bool {
    s.is_empty()
}

#[derive(Debug, Serialize)]
struct KineticScopeJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    allow: Option<&'a [String]>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    deny: &'a [String],
}

impl<'a> KineticScopeJson<'a> {
    fn from_rules(rules: &'a KineticScopeRules) -> Self {
        Self {
            allow: rules.allow.as_deref(),
            deny: &rules.deny,
        }
    }

    fn is_empty(&self) -> bool {
        self.allow.is_none() && self.deny.is_empty()
    }
}

#[derive(Debug, Serialize)]
struct KineticJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    allow: Option<&'a [String]>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    deny: &'a [String],
    #[serde(skip_serializing_if = "KineticScopeJson::is_empty")]
    main_checkout: KineticScopeJson<'a>,
    #[serde(skip_serializing_if = "KineticScopeJson::is_empty")]
    workspace: KineticScopeJson<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    publish: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    require_lease: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    draft_in_main_checkout: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct WorkspaceJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    root: Option<&'a str>,
}

#[derive(Debug, Serialize)]
struct WorktreeJson {
    forbid_discard: bool,
    forbid_stage_all: bool,
    forbid_no_verify: bool,
}

#[derive(Debug, Serialize)]
struct OverrideJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    allow_non_tty: bool,
}

#[derive(Debug, Serialize)]
struct AgentJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    rewrite_git_reads: Option<bool>,
}

#[derive(Debug, Serialize)]
struct PolicyCheckJson {
    schema: &'static str,
    allowed: bool,
    override_applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    land_command: Option<String>,
    explained: ExplainedEffects,
    violations: Vec<PolicyViolation>,
}

/// Return `true` when the command creates or advances an anonymous `@` draft commit.
pub fn is_draft_creating_command(explained: &ExplainedEffects) -> bool {
    explained.command == "draft"
        || (explained.command == "kinetic" && explained.subcommand.as_deref() == Some("draft"))
        || (explained.command == "sl" && explained.flags.iter().any(|f| f == "--snapshot"))
}

/// Runtime context captured around a policy evaluation or check (`#786`, `#789`).
#[derive(Debug, Clone, Default)]
pub struct PolicyEvalContext {
    pub current_branch: Option<String>,
    pub is_main_checkout: bool,
    pub is_linked_workspace: bool,
    pub kinetic_enabled: bool,
    pub lander_env: bool,
    pub override_reason: Option<String>,
    pub is_tty: bool,
}

impl PolicyEvalContext {
    pub fn from_cwd(work_dir: &Path) -> Self {
        let repo_opt = arks_repo::Repository::discover(work_dir).ok();
        let current_branch = repo_opt.as_ref().and_then(|r| {
            fs::read_to_string(r.git_dir().join("HEAD"))
                .ok()
                .and_then(|s| s.trim().strip_prefix("ref: ").map(str::to_string))
        });
        let (is_main_checkout, is_linked_workspace, kinetic_enabled) = match &repo_opt {
            Some(r) => (
                r.kind() == arks_repo::GitDirKind::DotGitDir && r.git_dir() == r.common_dir(),
                r.kind() == arks_repo::GitDirKind::DotGitFile || r.git_dir() != r.common_dir(),
                arks_kinetic::is_kinetic_enabled(r.common_dir()),
            ),
            None => (false, false, false),
        };
        let lander_env = std::env::var("ARKS_LAND").ok().as_deref() == Some("1");
        let override_reason = std::env::var("ARKS_POLICY_OVERRIDE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let is_tty = std::io::stdin().is_terminal();
        Self {
            current_branch,
            is_main_checkout,
            is_linked_workspace,
            kinetic_enabled,
            lander_env,
            override_reason,
            is_tty,
        }
    }
}

/// Evaluate one concrete command against `policy` assuming a shared main checkout context.
#[cfg(test)]
fn evaluate_policy(
    policy: &RepoPolicy,
    explained: &ExplainedEffects,
    current_branch: Option<&str>,
) -> Vec<PolicyViolation> {
    let ctx = PolicyEvalContext {
        current_branch: current_branch.map(str::to_string),
        is_main_checkout: true,
        is_linked_workspace: false,
        kinetic_enabled: true,
        lander_env: false,
        override_reason: None,
        is_tty: false,
    };
    evaluate_policy_with_context(policy, explained, &ctx)
}

fn check_override_eligibility<'a>(
    policy: &RepoPolicy,
    ctx: &'a PolicyEvalContext,
) -> Result<Option<&'a str>, String> {
    let Some(reason) = ctx.override_reason.as_deref() else {
        return Ok(None);
    };
    if policy.override_policy.enabled == Some(false) {
        return Err(
            "policy override rejected because `[override].enabled = false` in `.arks/policy.toml`"
                .to_string(),
        );
    }
    if !ctx.is_tty && !policy.override_policy.allow_non_tty {
        return Err(
            "policy override rejected: `ARKS_POLICY_OVERRIDE` requires an interactive TTY (set `[override] allow_non_tty = true` for controlled automation)".to_string(),
        );
    }
    Ok(Some(reason))
}

/// Record an audited operator override inside `.git/arks/policy-overrides.jsonl` (`#789`).
pub fn record_policy_override_audit_file(
    work_dir: &Path,
    reason: &str,
    argv: &[String],
    bypassed_keys: &[String],
) {
    let Ok(repo) = arks_repo::Repository::discover(work_dir) else {
        return;
    };
    let arks_dir = repo.common_dir().join("arks");
    if fs::create_dir_all(&arks_dir).is_err() {
        return;
    }
    let path = arks_dir.join("policy-overrides.jsonl");
    let entry = serde_json::json!({
        "ts_ms": arks_kinetic::atomic::now_ms(),
        "actor": crate::cmd::kinetic::default_actor(),
        "reason": reason,
        "argv": argv,
        "bypassed": bypassed_keys,
    });
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{entry}");
    }
}

/// Record an audited operator override operation in `K-Journal` so it appears in `arks op log` (`#789`).
pub fn record_policy_override_in_journal(
    repo: &arks_repo::Repository,
    kstore: &arks_kinetic::KineticStore,
    reason: &str,
    argv: &[String],
    bypassed_keys: &[String],
) -> CliResult<()> {
    let (heads, view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let ws_id = crate::cmd::kinetic::colocated::workspace_id_for_repo(repo);
    let actor = crate::cmd::kinetic::default_actor();
    let bypassed = if bypassed_keys.is_empty() {
        String::from("policy")
    } else {
        bypassed_keys.join(",")
    };
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            actor,
            &ws_id,
            argv.to_vec(),
            format!("policy-override [{bypassed}]: {reason}"),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// Evaluate one concrete command against `policy` using checkout, lifecycle, and env context.
pub fn evaluate_policy_with_context(
    policy: &RepoPolicy,
    explained: &ExplainedEffects,
    ctx: &PolicyEvalContext,
) -> Vec<PolicyViolation> {
    let mut violations = Vec::new();
    let land_cmd = policy.trunk.land_command.clone();
    let current_branch = ctx.current_branch.as_deref();

    if explained.flags.iter().any(|f| f == "--help") {
        return violations;
    }

    // 0. `[kinetic].draft_in_main_checkout = "deny"` (#786)
    if ctx.is_main_checkout
        && is_draft_creating_command(explained)
        && policy.draft_in_main_checkout() == DraftInMainCheckoutPolicy::Deny
    {
        violations.push(PolicyViolation {
            key: "kinetic.draft_in_main_checkout".into(),
            message: format!(
                "creating an anonymous draft via `{}` in the shared main checkout is forbidden by `kinetic.draft_in_main_checkout = \"deny\"` (spawn a workspace via `arks ws spawn --cow --dir <ignored-path>` or use `arks lane`)",
                explained.command
            ),
            land_command: land_cmd.clone(),
        });
    }

    // 1. `[kinetic]` subcommand / scoped `allow` & `deny` (#763, #789)
    let mut had_kinetic_rule_violation = false;
    if let Some(kv) = explained.kinetic_verb.as_deref() {
        let (k_verb, k_sub): (&str, Option<&str>) = if kv == "kinetic enable" {
            ("kinetic", Some("enable"))
        } else if explained.command == "kinetic" {
            ("kinetic", explained.subcommand.as_deref())
        } else {
            (kv, explained.subcommand.as_deref())
        };
        if let Err((key, invoked)) = policy.evaluate_kinetic_command(
            k_verb,
            k_sub,
            ctx.is_main_checkout,
            ctx.is_linked_workspace,
        ) && !(explained.read_only && key.ends_with(".allow"))
        {
            had_kinetic_rule_violation = true;
            violations.push(PolicyViolation {
                key: key.into(),
                message: format!(
                    "Kinetic command `{invoked}` is disallowed by `{key}` in `.arks/policy.toml`"
                ),
                land_command: land_cmd.clone(),
            });
        }
    }

    // 1b. Implicit Kinetic enablement via `ws spawn` / `sandbox fork` on classic repos (#787, #789)
    let is_implicit_enable_cmd = ((explained.command == "ws" || explained.command == "workspace")
        && explained.subcommand.as_deref() == Some("spawn"))
        || (explained.command == "sandbox" && explained.subcommand.as_deref() == Some("fork"));
    if !had_kinetic_rule_violation
        && !ctx.kinetic_enabled
        && is_implicit_enable_cmd
        && let Err((key, _)) = policy.evaluate_kinetic_command(
            "kinetic",
            Some("enable"),
            ctx.is_main_checkout,
            ctx.is_linked_workspace,
        )
    {
        violations.push(PolicyViolation {
            key: key.into(),
            message: format!(
                "`{} {}` would implicitly enable Kinetic mode, which is disallowed by `{key}` (`kinetic enable` forbidden)",
                explained.command,
                explained.subcommand.as_deref().unwrap_or("")
            ),
            land_command: land_cmd.clone(),
        });
    }

    // 2. `[kinetic].publish = false`
    if !policy.allows_kinetic_publish() {
        let publishes_kinetic_notes = explained
            .refs
            .iter()
            .any(|r| r.starts_with("refs/notes/arks/") || r.starts_with("refs/arks/"));
        let is_kinetic_remote_sync = matches!(explained.command.as_str(), "history" | "fabric")
            && explained.subcommand.as_deref() == Some("sync")
            && explained.effects.iter().any(|e| e == EFF_REMOTE_PUBLISH);
        if publishes_kinetic_notes || is_kinetic_remote_sync {
            violations.push(PolicyViolation {
                key: "kinetic.publish".into(),
                message: "publishing Kinetic metadata (`refs/notes/arks/*` / `refs/arks/*`) is forbidden by `kinetic.publish = false`".into(),
                land_command: land_cmd.clone(),
            });
        }
    }

    // Resolve push target refs once so `[trunk].mode` lander exemption and `[refs].protected` agree.
    let trunk_ref = RepoPolicy::normalize_ref(policy.trunk.branch.as_deref().unwrap_or("main"));
    let mut push_target_refs = explained.refs.clone();
    if push_target_refs.is_empty()
        && (explained.command == "push"
            || (explained.command == "lane" && explained.subcommand.as_deref() == Some("push")))
        && let Some(br) = current_branch
    {
        push_target_refs.push(RepoPolicy::normalize_ref(br));
    }
    let is_lander_ff_trunk_push = policy.trunk.mode == Some(TrunkMode::Lander)
        && ctx.lander_env
        && explained.command == "push"
        && !explained.force
        && !explained.effects.iter().any(|e| e == EFF_REF_DELETE)
        && !push_target_refs.is_empty()
        && push_target_refs.iter().all(|r| r == &trunk_ref);

    // 3. `[trunk].mode`
    let is_push_like = !explained.read_only
        && (explained.command == "push"
            || (explained.command == "lane" && explained.subcommand.as_deref() == Some("push"))
            || (explained.command == "stack" && explained.subcommand.as_deref() == Some("submit")));
    if is_push_like && let Some(mode) = policy.trunk.mode {
        match mode {
            TrunkMode::Lander => {
                if !is_lander_ff_trunk_push {
                    let hint = land_cmd
                        .as_deref()
                        .map(|c| format!("; land changes with `{c}` instead"))
                        .unwrap_or_default();
                    violations.push(PolicyViolation {
                        key: "trunk.mode".into(),
                        message: format!(
                            "`{}` is blocked when `trunk.mode = \"lander\"`{hint}",
                            explained.command
                        ),
                        land_command: land_cmd.clone(),
                    });
                }
            }
            TrunkMode::PrSquash => {
                let targets_trunk = push_target_refs.iter().any(|r| r == &trunk_ref);
                if targets_trunk && explained.command != "stack" {
                    let hint = land_cmd
                        .as_deref()
                        .map(|c| format!(" (land via `{c}`)"))
                        .unwrap_or_else(|| " (open a pull request instead)".into());
                    violations.push(PolicyViolation {
                        key: "trunk.mode".into(),
                        message: format!(
                            "direct push to trunk `{trunk_ref}` is blocked when `trunk.mode = \"pr-squash\"`{hint}"
                        ),
                        land_command: land_cmd.clone(),
                    });
                }
            }
            TrunkMode::Direct => {}
        }
    }

    // 4. `[refs].protected`
    let mutates_or_publishes_refs = !explained.read_only
        && explained.effects.iter().any(|e| {
            matches!(
                e.as_str(),
                EFF_REF_MOVE | EFF_REF_DELETE | EFF_REMOTE_PUBLISH
            )
        });
    if mutates_or_publishes_refs && !policy.refs.protected.is_empty() {
        for r in &push_target_refs {
            if is_lander_ff_trunk_push && r == &trunk_ref {
                continue;
            }
            if policy.is_ref_protected(r) {
                let hint = land_cmd
                    .as_deref()
                    .map(|c| format!("; use `{c}`"))
                    .unwrap_or_default();
                violations.push(PolicyViolation {
                    key: "refs.protected".into(),
                    message: format!("ref `{r}` is protected by `refs.protected`{hint}"),
                    land_command: land_cmd.clone(),
                });
                break;
            }
        }
    }

    // 5. `[refs].forbid_force`
    if policy.refs.forbid_force && explained.force {
        violations.push(PolicyViolation {
            key: "refs.forbid_force".into(),
            message: format!(
                "force operation on `{}` is forbidden by `refs.forbid_force = true`",
                explained.command
            ),
            land_command: land_cmd.clone(),
        });
    }

    // 6. `[refs].forbid_new_branches`
    if policy.refs.forbid_new_branches && explained.creates_branch {
        let hint = land_cmd
            .as_deref()
            .map(|c| format!("; land changes with `{c}`"))
            .unwrap_or_default();
        violations.push(PolicyViolation {
            key: "refs.forbid_new_branches".into(),
            message: format!(
                "creating a new branch via `{}` is forbidden by `refs.forbid_new_branches = true`{hint}",
                explained.command
            ),
            land_command: land_cmd.clone(),
        });
    }

    // 7. `[worktree]` destructive / broad-staging / gate-bypass guards (#789)
    if !explained.read_only {
        if policy.worktree.forbid_discard && explained.discards_worktree {
            violations.push(PolicyViolation {
                key: "worktree.forbid_discard".into(),
                message: format!(
                    "working-tree discarding command `{}` is forbidden by `worktree.forbid_discard = true`",
                    explained.command
                ),
                land_command: land_cmd.clone(),
            });
        }
        if policy.worktree.forbid_stage_all && explained.stages_all {
            violations.push(PolicyViolation {
                key: "worktree.forbid_stage_all".into(),
                message: format!(
                    "broad staging via `{}` is forbidden by `worktree.forbid_stage_all = true` (stage explicit file paths instead)",
                    explained.command
                ),
                land_command: land_cmd.clone(),
            });
        }
        if policy.trunk.require_hooks
            && explained.no_verify
            && matches!(explained.command.as_str(), "commit" | "lane" | "swarm")
        {
            violations.push(PolicyViolation {
                key: "trunk.require_hooks".into(),
                message: format!(
                    "skipping hooks via `--no-verify` / `-n` on `{}` is forbidden by `trunk.require_hooks = true`",
                    explained.command
                ),
                land_command: land_cmd.clone(),
            });
        }
        if policy.worktree.forbid_no_verify && explained.no_verify {
            violations.push(PolicyViolation {
                key: "worktree.forbid_no_verify".into(),
                message: format!(
                    "skipping hooks via `--no-verify` / `-n` on `{}` is forbidden by `worktree.forbid_no_verify = true`",
                    explained.command
                ),
                land_command: land_cmd,
            });
        }
    }

    violations
}

/// Enforce `[trunk] require_hooks = true` when hooks were explicitly disabled via
/// `arks.hooks = off|false|none` on `lane commit` or `swarm integrate` (honoring `ARKS_POLICY_OVERRIDE`).
pub fn enforce_require_hooks_runtime(
    work_dir: &Path,
    cmd_label: &str,
    hooks_disabled_in_cfg: bool,
) -> CliResult<()> {
    if !hooks_disabled_in_cfg {
        return Ok(());
    }
    let Some(policy) = RepoPolicy::discover(work_dir).map_err(CliError::fatal)? else {
        return Ok(());
    };
    if !policy.trunk.require_hooks {
        return Ok(());
    }
    let ctx = PolicyEvalContext::from_cwd(work_dir);
    let violated_key = vec!["trunk.require_hooks".to_string()];
    let argv = vec![cmd_label.to_string()];
    match check_override_eligibility(&policy, &ctx) {
        Ok(Some(reason)) => {
            record_policy_override_audit_file(work_dir, reason, &argv, &violated_key);
            eprintln!(
                "warning: policy override applied (reason: {reason}, bypassed: trunk.require_hooks)"
            );
            Ok(())
        }
        Err(refusal) => Err(CliError::Exit(
            1,
            format!(
                "policy denied by `.arks/policy.toml` ({refusal}):\n  - [trunk.require_hooks] `arks.hooks` cannot disable commit hooks on `{cmd_label}` when `trunk.require_hooks = true`"
            ),
        )),
        Ok(None) => Err(CliError::Exit(
            1,
            format!(
                "policy denied by `.arks/policy.toml`:\n  - [trunk.require_hooks] `arks.hooks` cannot disable commit hooks on `{cmd_label}` when `trunk.require_hooks = true`"
            ),
        )),
    }
}

/// Fail-closed policy check executed by `CommandRegistry` prior to command dispatch.
pub fn enforce_active_policy(cmd: &str, args: &[String], work_dir: &Path) -> CliResult<()> {
    if matches!(cmd, "help" | "version" | "explain-effects" | "policy") {
        return Ok(());
    }
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(cmd.to_string());
    argv.extend(args.iter().cloned());
    let explained = explain_argv(&argv);
    if explained.read_only && explained.kinetic_verb.is_none() {
        return Ok(());
    }

    let Some(policy) = RepoPolicy::discover(work_dir).map_err(CliError::fatal)? else {
        return Ok(());
    };
    let ctx = PolicyEvalContext::from_cwd(work_dir);
    let violations = evaluate_policy_with_context(&policy, &explained, &ctx);
    if violations.is_empty() {
        if ctx.is_main_checkout
            && is_draft_creating_command(&explained)
            && policy.draft_in_main_checkout() == DraftInMainCheckoutPolicy::Warn
        {
            eprintln!(
                "warning: `{}` creates an anonymous draft on a detached HEAD in the shared main checkout (`kinetic.draft_in_main_checkout = \"warn\"`); use `arks ws spawn` for isolated drafts or `arks swarm integrate --onto <branch> --attach-head` after integrating",
                explained.command
            );
        }
        return Ok(());
    }

    let bypassed: Vec<String> = violations.iter().map(|v| v.key.clone()).collect();
    match check_override_eligibility(&policy, &ctx) {
        Ok(Some(reason)) => {
            record_policy_override_audit_file(work_dir, reason, &argv, &bypassed);
            if ctx.kinetic_enabled
                && let Ok(repo) = arks_repo::Repository::discover(work_dir)
                && let Ok(kstore) = arks_kinetic::KineticStore::open_readonly(repo.common_dir())
                    .and_then(|opt| match opt {
                        Some(k) => Ok(k),
                        None => arks_kinetic::KineticStore::open(repo.common_dir()),
                    })
            {
                let _ = record_policy_override_in_journal(&repo, &kstore, reason, &argv, &bypassed);
            }
            eprintln!(
                "warning: policy override applied (reason: {reason}, bypassed: {})",
                bypassed.join(", ")
            );
            return Ok(());
        }
        Err(refusal) => {
            let mut msg = format!("policy denied by `.arks/policy.toml` ({refusal}):");
            for v in &violations {
                msg.push_str(&format!("\n  - [{}] {}", v.key, v.message));
            }
            if let Some(land) = &policy.trunk.land_command {
                msg.push_str(&format!("\nconfigured trunk.land_command: {land}"));
            }
            return Err(CliError::Exit(1, msg));
        }
        Ok(None) => {}
    }

    let mut msg = String::from("policy denied by `.arks/policy.toml`:");
    for v in &violations {
        msg.push_str(&format!("\n  - [{}] {}", v.key, v.message));
    }
    if let Some(land) = &policy.trunk.land_command {
        msg.push_str(&format!("\nconfigured trunk.land_command: {land}"));
    }
    Err(CliError::Exit(1, msg))
}

/// CLI entrypoint for `arks land [<args...>]` (`#789`): run `[trunk].land_command` with `ARKS_LAND=1`.
pub fn cmd_land(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: arks land [<sha|args...>]\n\n\
             Execute the repository's configured `[trunk].land_command` with `ARKS_LAND=1`."
        );
        return Ok(());
    }
    let cwd = std::env::current_dir().map_err(|e| CliError::Msg(e.to_string()))?;
    let policy = RepoPolicy::discover(&cwd)
        .map_err(CliError::fatal)?
        .ok_or_else(|| CliError::Msg("no `.arks/policy.toml` found in this repository".into()))?;
    let template = policy.trunk.land_command.ok_or_else(|| {
        CliError::Msg("`trunk.land_command` is not configured in `.arks/policy.toml`".into())
    })?;

    let has_placeholder =
        template.contains("<sha>") || template.contains("<rev>") || template.contains("<args>");
    let resolved_cmd = if has_placeholder {
        if args.is_empty() {
            return Err(CliError::Usage(format!(
                "`trunk.land_command` (`{template}`) requires an argument: `arks land <sha>`"
            )));
        }
        let joined = args.join(" ");
        template
            .replace("<sha>", &joined)
            .replace("<rev>", &joined)
            .replace("<args>", &joined)
    } else if args.is_empty() {
        template
    } else {
        format!("{template} {}", args.join(" "))
    };

    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(&resolved_cmd);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(&resolved_cmd);
        c
    };
    cmd.env("ARKS_LAND", "1");
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin_dir) = exe.parent()
    {
        let mut paths = vec![bin_dir.to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }
    let status = cmd
        .status()
        .map_err(|e| CliError::Msg(format!("failed to run `{resolved_cmd}`: {e}")))?;
    if !status.success() {
        let code = u8::try_from(status.code().unwrap_or(1)).unwrap_or(1);
        return Err(CliError::silent(code));
    }
    Ok(())
}

/// CLI entrypoint for `arks policy <show|check>`.
pub fn cmd_policy(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "usage: arks policy <show|check> [--json]".into(),
        ));
    };
    match sub {
        "-h" | "--help" | "help" => {
            println!(
                "arks policy <show|check>\n\n\
                 SUBCOMMANDS:\n\
                   show [--json]                  Print the active .arks/policy.toml rules\n\
                   check [--json] -- <argv...>    Evaluate a command against .arks/policy.toml"
            );
            Ok(())
        }
        "show" => cmd_policy_show(&args[1..]),
        "check" => cmd_policy_check(&args[1..]),
        other => Err(CliError::Usage(format!(
            "policy: unknown subcommand `{other}` (expected `show` or `check`)"
        ))),
    }
}

/// Build the machine-readable JSON representation of `.arks/policy.toml` (`arks-policy/v1`).
pub fn policy_show_value(repo_dir: &Path) -> CliResult<serde_json::Value> {
    let policy = RepoPolicy::discover(repo_dir).map_err(CliError::fatal)?;
    let payload = match &policy {
        Some(p) => PolicyShowJson {
            schema: "arks-policy/v1",
            found: true,
            path: p.path.as_ref().map(|path| path.display().to_string()),
            trunk: Some(TrunkJson {
                branch: p.trunk.branch.as_deref(),
                mode: p.trunk.mode.map(TrunkMode::as_str),
                integrate: p.trunk.integrate.as_deref(),
                attach_head: p.trunk.attach_head,
                land_command: p.trunk.land_command.as_deref(),
            }),
            refs: Some(RefsJson {
                protected: &p.refs.protected,
                forbid_force: p.refs.forbid_force,
                forbid_new_branches: p.refs.forbid_new_branches,
            }),
            kinetic: Some(KineticJson {
                allow: p.kinetic.allow.as_deref(),
                deny: &p.kinetic.deny,
                main_checkout: KineticScopeJson::from_rules(&p.kinetic.main_checkout),
                workspace: KineticScopeJson::from_rules(&p.kinetic.workspace),
                publish: p.kinetic.publish,
                require_lease: p.kinetic.require_lease,
                draft_in_main_checkout: p
                    .kinetic
                    .draft_in_main_checkout
                    .map(DraftInMainCheckoutPolicy::as_str),
            }),
            workspace: Some(WorkspaceJson {
                root: p.workspace.root.as_deref(),
            }),
            worktree: (p.worktree.forbid_discard
                || p.worktree.forbid_stage_all
                || p.worktree.forbid_no_verify)
                .then_some(WorktreeJson {
                    forbid_discard: p.worktree.forbid_discard,
                    forbid_stage_all: p.worktree.forbid_stage_all,
                    forbid_no_verify: p.worktree.forbid_no_verify,
                }),
            override_policy: (p.override_policy.enabled.is_some()
                || p.override_policy.allow_non_tty)
                .then_some(OverrideJson {
                    enabled: p.override_policy.enabled,
                    allow_non_tty: p.override_policy.allow_non_tty,
                }),
            agent: p
                .agent
                .rewrite_git_reads
                .map(|rewrite_git_reads| AgentJson {
                    rewrite_git_reads: Some(rewrite_git_reads),
                }),
        },
        None => PolicyShowJson {
            schema: "arks-policy/v1",
            found: false,
            path: None,
            trunk: None,
            refs: None,
            kinetic: None,
            workspace: None,
            worktree: None,
            override_policy: None,
            agent: None,
        },
    };
    serde_json::to_value(&payload).map_err(|e| CliError::Msg(format!("policy show json: {e}")))
}

fn cmd_policy_show(args: &[String]) -> CliResult<()> {
    let mut as_json = false;
    for a in args {
        match a.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!("arks policy show [--json]");
                return Ok(());
            }
            other => {
                return Err(CliError::Usage(format!(
                    "policy show: unknown flag `{other}`"
                )));
            }
        }
    }
    let cwd = std::env::current_dir().map_err(|e| CliError::Msg(e.to_string()))?;

    if as_json {
        let payload = policy_show_value(&cwd)?;
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| CliError::Msg(format!("policy show json: {e}")))?;
        println!("{out}");
        return Ok(());
    }
    let policy = RepoPolicy::discover(&cwd).map_err(CliError::fatal)?;

    match policy {
        Some(p) => {
            if let Some(path) = &p.path {
                println!("policy: {}", path.display());
            }
            print!("{}", p.render_skill_banner("policy"));
        }
        None => println!("No `.arks/policy.toml` found in this repository."),
    }
    Ok(())
}

fn cmd_policy_check(args: &[String]) -> CliResult<()> {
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
                println!("arks policy check [--json] -- <command> [args...]");
                return Ok(());
            }
            other if !other.starts_with('-') => {
                target_start = Some(i);
                break;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "policy check: unknown flag `{other}` (place target command after `--`)"
                )));
            }
        }
        i += 1;
    }

    let target = match target_start {
        Some(idx) if idx < args.len() => &args[idx..],
        _ => {
            return Err(CliError::Usage(
                "usage: arks policy check [--json] -- <command> [args...]".into(),
            ));
        }
    };

    let cwd = std::env::current_dir().map_err(|e| CliError::Msg(e.to_string()))?;
    let explained = explain_argv(target);
    let policy = RepoPolicy::discover(&cwd).map_err(CliError::fatal)?;
    let ctx = PolicyEvalContext::from_cwd(&cwd);

    let (policy_path, land_command, raw_violations) = match &policy {
        Some(p) => (
            p.path.as_ref().map(|path| path.display().to_string()),
            p.trunk.land_command.clone(),
            evaluate_policy_with_context(p, &explained, &ctx),
        ),
        None => (None, None, Vec::new()),
    };

    let mut override_applied = false;
    let mut violations = raw_violations;
    if !violations.is_empty()
        && let Some(p) = &policy
    {
        match check_override_eligibility(p, &ctx) {
            Ok(Some(_)) => {
                override_applied = true;
                violations.clear();
            }
            Err(refusal) => {
                violations.push(PolicyViolation {
                    key: "override".into(),
                    message: refusal,
                    land_command: land_command.clone(),
                });
            }
            Ok(None) => {}
        }
    }
    let allowed = violations.is_empty();

    if as_json {
        let payload = PolicyCheckJson {
            schema: "arks-policy-check/v1",
            allowed,
            override_applied,
            policy_path,
            land_command,
            explained,
            violations: violations.clone(),
        };
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| CliError::Msg(format!("policy check json: {e}")))?;
        println!("{out}");
        if allowed {
            Ok(())
        } else {
            Err(CliError::silent(1))
        }
    } else if allowed {
        println!(
            "allowed: `{}` complies with repository policy",
            explained.command
        );
        Ok(())
    } else {
        let mut msg = String::from("policy denied:");
        for v in &violations {
            msg.push_str(&format!("\n  - [{}] {}", v.key, v.message));
        }
        Err(CliError::Exit(1, msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn evaluate_policy_enforces_lander_protected_force_new_branches_and_kinetic() {
        let policy = RepoPolicy::parse(
            r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "./scripts/land <sha>"

[refs]
protected = ["refs/heads/main", "refs/tags/*"]
forbid_force = true
forbid_new_branches = true

[kinetic]
allow = ["sl", "draft", "amend", "absorb", "undo", "lane"]
publish = false
"#,
        )
        .unwrap();

        let onto_main = explain_argv(&vecs(&["push", "origin", "--onto", "main"]));
        let vs = evaluate_policy(&policy, &onto_main, Some("refs/heads/main"));
        assert!(vs.iter().any(|v| v.key == "trunk.mode"));
        assert!(vs.iter().any(|v| v.key == "refs.protected"));
        assert!(
            vs.iter()
                .all(|v| v.land_command.as_deref() == Some("./scripts/land <sha>"))
        );

        let force_push = explain_argv(&vecs(&["push", "--force", "origin", "feat"]));
        let vs_force = evaluate_policy(&policy, &force_push, Some("refs/heads/feat"));
        assert!(vs_force.iter().any(|v| v.key == "refs.forbid_force"));

        let new_branch = explain_argv(&vecs(&["switch", "-c", "feat"]));
        let vs_branch = evaluate_policy(&policy, &new_branch, Some("refs/heads/main"));
        assert!(
            vs_branch
                .iter()
                .any(|v| v.key == "refs.forbid_new_branches")
        );

        let disallowed_kinetic = explain_argv(&vecs(&["swarm", "integrate", "--onto", "main"]));
        let vs_kin = evaluate_policy(&policy, &disallowed_kinetic, Some("refs/heads/main"));
        assert!(vs_kin.iter().any(|v| v.key == "kinetic.allow"));

        let hist_sync = explain_argv(&vecs(&["history", "sync"]));
        let vs_hist = evaluate_policy(&policy, &hist_sync, Some("refs/heads/main"));
        assert!(vs_hist.iter().any(|v| v.key == "kinetic.allow"));
        assert!(vs_hist.iter().any(|v| v.key == "kinetic.publish"));

        let sl_ok = explain_argv(&vecs(&["sl"]));
        assert!(evaluate_policy(&policy, &sl_ok, Some("refs/heads/main")).is_empty());

        let draft_deny = RepoPolicy::parse(
            "[kinetic]\ndraft_in_main_checkout = \"deny\"\n[trunk]\nattach_head = false\n",
        )
        .unwrap();
        let draft_cmd = explain_argv(&vecs(&["draft"]));
        let main_ctx = PolicyEvalContext {
            current_branch: Some("refs/heads/main".into()),
            is_main_checkout: true,
            is_linked_workspace: false,
            kinetic_enabled: true,
            lander_env: false,
            override_reason: None,
            is_tty: false,
        };
        let ws_ctx = PolicyEvalContext {
            is_main_checkout: false,
            is_linked_workspace: true,
            ..main_ctx.clone()
        };
        assert!(
            evaluate_policy_with_context(&draft_deny, &draft_cmd, &main_ctx)
                .iter()
                .any(|v| v.key == "kinetic.draft_in_main_checkout")
        );
        assert!(evaluate_policy_with_context(&draft_deny, &draft_cmd, &ws_ctx).is_empty());

        // `#789` unit checks: init --kinetic, subcommand deny, implicit ws enable, lander env, worktree
        let g_policy = RepoPolicy::parse(
            r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "./scripts/land <sha>"
[refs]
protected = ["main"]
forbid_force = true
[kinetic]
allow = ["kinetic status", "ws spawn"]
deny = ["kinetic enable", "ws remove"]
[worktree]
forbid_discard = true
forbid_stage_all = true
forbid_no_verify = true
"#,
        )
        .unwrap();
        let classic_main = PolicyEvalContext {
            kinetic_enabled: false,
            ..main_ctx.clone()
        };
        assert!(
            evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["init", "--kinetic", "sub"])),
                &classic_main,
            )
            .iter()
            .any(|v| v.key == "kinetic.deny")
        );
        assert!(
            evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["ws", "spawn", "w1"])),
                &classic_main,
            )
            .iter()
            .any(|v| v.key == "kinetic.deny")
        );
        assert!(
            evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["ws", "spawn", "w1"])),
                &main_ctx,
            )
            .is_empty()
        );
        let land_ctx = PolicyEvalContext {
            lander_env: true,
            ..main_ctx.clone()
        };
        assert!(
            evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["push", "origin", "main"])),
                &land_ctx,
            )
            .is_empty()
        );
        assert!(
            !evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["push", "--force", "origin", "main"])),
                &land_ctx,
            )
            .is_empty()
        );
        assert!(
            evaluate_policy_with_context(
                &g_policy,
                &explain_argv(&vecs(&["reset", "--hard", "HEAD~1"])),
                &main_ctx,
            )
            .iter()
            .any(|v| v.key == "worktree.forbid_discard")
        );
    }
}
