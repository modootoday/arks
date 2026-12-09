//! Repository workflow policy enforcement and query CLI (`#763`).
//!
//! Enforces `.arks/policy.toml` fail-closed at command dispatch and exposes
//! `arks policy show [--json]` and `arks policy check [--json] -- <argv...>`.

use crate::error::{CliError, CliResult};
use crate::factory::effects::{
    EFF_REF_DELETE, EFF_REF_MOVE, EFF_REMOTE_PUBLISH, ExplainedEffects, explain_argv,
};
use arks_config::{DraftInMainCheckoutPolicy, RepoPolicy, TrunkMode};
use serde::Serialize;
use std::path::Path;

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

#[derive(Debug, Serialize)]
struct KineticJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    allow: Option<&'a [String]>,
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
struct PolicyCheckJson {
    schema: &'static str,
    allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    land_command: Option<String>,
    explained: ExplainedEffects,
    violations: Vec<PolicyViolation>,
}

/// Discover active `.git/HEAD` symbolic branch target without mutating repository state.
pub fn current_branch_ref(work_dir: &Path) -> Option<String> {
    let repo = arks_repo::Repository::discover(work_dir).ok()?;
    let head = std::fs::read_to_string(repo.git_dir().join("HEAD")).ok()?;
    head.trim().strip_prefix("ref: ").map(str::to_string)
}

/// Return `true` when `work_dir` resolves inside the shared primary checkout
/// (`GitDirKind::DotGitDir`) rather than a linked `arks ws` / Git worktree.
pub fn is_main_checkout(work_dir: &Path) -> bool {
    arks_repo::Repository::discover(work_dir)
        .ok()
        .is_some_and(|r| {
            r.kind() == arks_repo::GitDirKind::DotGitDir && r.git_dir() == r.common_dir()
        })
}

/// Return `true` when the command creates or advances an anonymous `@` draft commit.
pub fn is_draft_creating_command(explained: &ExplainedEffects) -> bool {
    explained.command == "draft"
        || (explained.command == "kinetic" && explained.subcommand.as_deref() == Some("draft"))
        || (explained.command == "sl" && explained.flags.iter().any(|f| f == "--snapshot"))
}

/// Evaluate one concrete command against `policy` assuming a shared main checkout context.
#[cfg(test)]
fn evaluate_policy(
    policy: &RepoPolicy,
    explained: &ExplainedEffects,
    current_branch: Option<&str>,
) -> Vec<PolicyViolation> {
    evaluate_policy_with_context(policy, explained, current_branch, true)
}

/// Evaluate one concrete command against `policy` with checkout context (`in_main_checkout`).
pub fn evaluate_policy_with_context(
    policy: &RepoPolicy,
    explained: &ExplainedEffects,
    current_branch: Option<&str>,
    in_main_checkout: bool,
) -> Vec<PolicyViolation> {
    let mut violations = Vec::new();
    let land_cmd = policy.trunk.land_command.clone();

    if explained.flags.iter().any(|f| f == "--help") {
        return violations;
    }

    // 0. `[kinetic].draft_in_main_checkout = "deny"` (#786)
    if in_main_checkout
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

    // 1. `[kinetic].allow`
    let is_kinetic_status_or_help = explained.command == "kinetic"
        && matches!(
            explained.subcommand.as_deref(),
            None | Some("status" | "help")
        );
    if !is_kinetic_status_or_help
        && let Some(verb) = &explained.kinetic_verb
        && !policy.is_kinetic_verb_allowed(verb)
    {
        violations.push(PolicyViolation {
            key: "kinetic.allow".into(),
            message: format!(
                "Kinetic command `{verb}` is disallowed by `kinetic.allow` in `.arks/policy.toml`"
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

    // 3. `[trunk].mode`
    let is_push_like = !explained.read_only
        && (explained.command == "push"
            || (explained.command == "lane" && explained.subcommand.as_deref() == Some("push"))
            || (explained.command == "stack" && explained.subcommand.as_deref() == Some("submit")));
    if is_push_like && let Some(mode) = policy.trunk.mode {
        match mode {
            TrunkMode::Lander => {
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
            TrunkMode::PrSquash => {
                let trunk_ref =
                    RepoPolicy::normalize_ref(policy.trunk.branch.as_deref().unwrap_or("main"));
                let targets_trunk = if !explained.refs.is_empty() {
                    explained.refs.iter().any(|r| r == &trunk_ref)
                } else {
                    current_branch
                        .map(RepoPolicy::normalize_ref)
                        .is_some_and(|r| r == trunk_ref)
                };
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
        let mut target_refs = explained.refs.clone();
        if target_refs.is_empty()
            && (explained.command == "push"
                || (explained.command == "lane" && explained.subcommand.as_deref() == Some("push")))
            && let Some(br) = current_branch
        {
            target_refs.push(RepoPolicy::normalize_ref(br));
        }
        for r in &target_refs {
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
            land_command: land_cmd,
        });
    }

    violations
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
    let branch = current_branch_ref(work_dir);
    let in_main = is_main_checkout(work_dir);
    let violations = evaluate_policy_with_context(&policy, &explained, branch.as_deref(), in_main);
    if violations.is_empty() {
        if in_main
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
    let mut msg = String::from("policy denied by `.arks/policy.toml`:");
    for v in &violations {
        msg.push_str(&format!("\n  - [{}] {}", v.key, v.message));
    }
    if let Some(land) = &policy.trunk.land_command {
        msg.push_str(&format!("\nconfigured trunk.land_command: {land}"));
    }
    Err(CliError::Exit(1, msg))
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
    let policy = RepoPolicy::discover(&cwd).map_err(CliError::fatal)?;

    if as_json {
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
            },
            None => PolicyShowJson {
                schema: "arks-policy/v1",
                found: false,
                path: None,
                trunk: None,
                refs: None,
                kinetic: None,
                workspace: None,
            },
        };
        let out = serde_json::to_string_pretty(&payload)
            .map_err(|e| CliError::Msg(format!("policy show json: {e}")))?;
        println!("{out}");
        return Ok(());
    }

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
    let branch = current_branch_ref(&cwd);

    let in_main = is_main_checkout(&cwd);

    let (policy_path, land_command, violations) = match &policy {
        Some(p) => (
            p.path.as_ref().map(|path| path.display().to_string()),
            p.trunk.land_command.clone(),
            evaluate_policy_with_context(p, &explained, branch.as_deref(), in_main),
        ),
        None => (None, None, Vec::new()),
    };
    let allowed = violations.is_empty();

    if as_json {
        let payload = PolicyCheckJson {
            schema: "arks-policy-check/v1",
            allowed,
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
        assert!(
            evaluate_policy_with_context(&draft_deny, &draft_cmd, Some("refs/heads/main"), true)
                .iter()
                .any(|v| v.key == "kinetic.draft_in_main_checkout")
        );
        assert!(
            evaluate_policy_with_context(&draft_deny, &draft_cmd, Some("refs/heads/main"), false)
                .is_empty()
        );
    }
}
