//! End-to-end tests for `#762` (command effect classes + `explain-effects`),
//! `#763` (`.arks/policy.toml` CLI enforcement + policy-aware skills), and
//! `#764` (multi-CLI `arks-gap-hook.mjs` matchers + `ARKS_HOOK_POLICY=enforce`).

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Policy Test")
        .env("GIT_AUTHOR_EMAIL", "policy@example.com")
        .env("GIT_COMMITTER_NAME", "Policy Test")
        .env("GIT_COMMITTER_EMAIL", "policy@example.com")
        .output()
        .expect("spawn arks")
}

fn init_repo(dir: &Path) {
    assert!(
        run_arks(dir, &["init", "-q", "-b", "main"])
            .status
            .success()
    );
    assert!(
        run_arks(dir, &["config", "user.name", "Policy Test"])
            .status
            .success()
    );
    assert!(
        run_arks(dir, &["config", "user.email", "policy@example.com"])
            .status
            .success()
    );
    fs::write(dir.join("README.md"), "init\n").unwrap();
    assert!(run_arks(dir, &["add", "README.md"]).status.success());
    assert!(
        run_arks(dir, &["commit", "-q", "-m", "initial"])
            .status
            .success()
    );
}

#[test]
fn help_json_exposes_effects_and_explain_effects_classifies_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let help_out = run_arks(tmp.path(), &["help", "--json"]);
    assert!(help_out.status.success());
    let help: Value = serde_json::from_slice(&help_out.stdout).expect("valid help json");
    assert_eq!(help["schema"], "arks-cli-help/v1");

    let cmds = help["commands"].as_array().expect("commands array");
    let push_meta = cmds
        .iter()
        .find(|c| c["name"] == "push")
        .expect("push metadata");
    let push_effs: Vec<&str> = push_meta["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(push_effs.contains(&"remote-publish"));
    assert!(push_effs.contains(&"ref-move"));
    assert!(!push_meta["effect_flags"].as_array().unwrap().is_empty());

    let lane_meta = cmds
        .iter()
        .find(|c| c["name"] == "lane")
        .expect("lane metadata");
    let lane_push_tree = lane_meta["subcommand_tree"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "push")
        .expect("lane push subcommand_tree");
    let lane_push_effs: Vec<&str> = lane_push_tree["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(lane_push_effs.contains(&"remote-publish"));

    // `arks explain-effects --json -- push origin --onto main`
    let exp_out = run_arks(
        tmp.path(),
        &[
            "explain-effects",
            "--json",
            "--",
            "push",
            "origin",
            "--onto",
            "main",
        ],
    );
    assert!(
        exp_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&exp_out.stderr)
    );
    let exp: Value = serde_json::from_slice(&exp_out.stdout).expect("valid explain json");
    assert_eq!(exp["schema"], "arks-explain-effects/v1");
    assert_eq!(exp["command"], "push");
    assert_eq!(exp["remote"], "origin");
    assert_eq!(exp["onto"], "main");
    assert_eq!(exp["refs"], serde_json::json!(["refs/heads/main"]));
    let effs: Vec<&str> = exp["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(effs.contains(&"remote-publish"));
    assert!(effs.contains(&"ref-move"));
    assert_eq!(exp["read_only"], false);

    // Read-only vs mutating flag escalations
    for (argv, expect_ro, expect_eff) in [
        (&["sl"][..], true, "read"),
        (&["sl", "--snapshot"][..], false, "sidecar"),
        (&["kinetic", "disable", "--purge"][..], false, "discard"),
        (&["reset", "--hard", "HEAD"][..], false, "discard"),
        (&["bookmark", "delete", "feat"][..], false, "ref-delete"),
    ] {
        let mut full = vec!["explain-effects", "--json", "--"];
        full.extend_from_slice(argv);
        let out = run_arks(tmp.path(), &full);
        assert!(out.status.success());
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["read_only"], expect_ro, "argv={argv:?}");
        let arr: Vec<&str> = parsed["effects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(arr.contains(&expect_eff), "argv={argv:?} -> {arr:?}");
    }
}

#[test]
fn policy_toml_enforces_lander_protected_force_new_branches_and_kinetic_publish() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let remote = tmp.path().join("remote.git");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&remote).unwrap();

    assert!(
        run_arks(&remote, &["init", "--bare", "-q", "-b", "main"])
            .status
            .success()
    );
    init_repo(&repo);
    assert!(run_arks(&repo, &["kinetic", "enable"]).status.success());
    let remote_s = remote.to_string_lossy().replace('\\', "/");
    assert!(
        run_arks(&repo, &["remote", "add", "origin", &remote_s])
            .status
            .success()
    );

    fs::create_dir_all(repo.join(".arks")).unwrap();
    fs::write(
        repo.join(".arks").join("policy.toml"),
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

    // `arks policy show --json`
    let show_out = run_arks(&repo, &["policy", "show", "--json"]);
    assert!(show_out.status.success());
    let show: Value = serde_json::from_slice(&show_out.stdout).unwrap();
    assert_eq!(show["found"], true);
    assert_eq!(show["trunk"]["mode"], "lander");
    assert_eq!(show["trunk"]["land_command"], "./scripts/land <sha>");

    // `arks policy check --json -- push origin --onto main` must exit 1 with violation details
    let chk_out = run_arks(
        &repo,
        &[
            "policy", "check", "--json", "--", "push", "origin", "--onto", "main",
        ],
    );
    assert_eq!(chk_out.status.code(), Some(1));
    let chk: Value = serde_json::from_slice(&chk_out.stdout).unwrap();
    assert_eq!(chk["allowed"], false);
    assert_eq!(chk["land_command"], "./scripts/land <sha>");

    // Mutating commands fail closed at dispatch naming policy key & land_command
    let push_onto = run_arks(&repo, &["push", "origin", "--onto", "main"]);
    assert!(!push_onto.status.success());
    let err_push = String::from_utf8_lossy(&push_onto.stderr);
    assert!(err_push.contains("trunk.mode"), "{err_push}");
    assert!(err_push.contains("./scripts/land <sha>"), "{err_push}");

    let branch_create = run_arks(&repo, &["switch", "-c", "feat/x"]);
    assert!(!branch_create.status.success());
    assert!(String::from_utf8_lossy(&branch_create.stderr).contains("refs.forbid_new_branches"));

    let force_push = run_arks(&repo, &["push", "--force", "origin", "feat"]);
    assert!(!force_push.status.success());
    assert!(String::from_utf8_lossy(&force_push.stderr).contains("refs.forbid_force"));

    let disallowed_swarm = run_arks(&repo, &["swarm", "integrate", "--onto", "main"]);
    assert!(!disallowed_swarm.status.success());
    assert!(String::from_utf8_lossy(&disallowed_swarm.stderr).contains("kinetic.allow"));

    // Allowed Kinetic verb works and `kinetic.publish = false` suppresses `Arks-Change-Id` trailer
    fs::write(repo.join("draft.txt"), "draft change\n").unwrap();
    assert!(run_arks(&repo, &["add", "draft.txt"]).status.success());
    let draft_out = run_arks(&repo, &["draft", "-m", "feat: policy draft"]);
    assert!(
        draft_out.status.success(),
        "draft stderr: {}",
        String::from_utf8_lossy(&draft_out.stderr)
    );
    let log_out = run_arks(&repo, &["log", "-n", "1", "--format=%B"]);
    let commit_msg = String::from_utf8_lossy(&log_out.stdout);
    assert!(
        !commit_msg.contains("Arks-Change-Id:"),
        "kinetic.publish=false must suppress Arks-Change-Id trailer:\n{commit_msg}"
    );

    // Read-only `sl` remains allowed
    assert!(run_arks(&repo, &["sl"]).status.success());

    // `arks agent skills show|install|doctor` reflects active policy
    let skill_show = run_arks(&repo, &["agent", "skills", "show", "stacked-pr"]);
    assert!(skill_show.status.success());
    let skill_text = String::from_utf8_lossy(&skill_show.stdout);
    assert!(skill_text.contains("Active Repository Policy (.arks/policy.toml)"));
    assert!(skill_text.contains("./scripts/land <sha>"));

    let raw_show = run_arks(
        &repo,
        &["agent", "skills", "show", "--no-policy", "stacked-pr"],
    );
    assert!(raw_show.status.success());
    assert!(!String::from_utf8_lossy(&raw_show.stdout).contains("Active Repository Policy"));

    let install_out = run_arks(&repo, &["agent", "skills", "install"]);
    assert!(install_out.status.success());
    let installed_md = fs::read_to_string(repo.join(".agents/skills/stacked-pr/SKILL.md")).unwrap();
    assert!(installed_md.contains("./scripts/land <sha>"));

    let doctor_out = run_arks(&repo, &["agent", "skills", "doctor"]);
    assert!(
        doctor_out.status.success(),
        "doctor stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&doctor_out.stdout),
        String::from_utf8_lossy(&doctor_out.stderr)
    );
}

#[test]
fn policy_toml_enforces_pr_squash_trunk_protection() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_repo(&repo);

    fs::create_dir_all(repo.join(".arks")).unwrap();
    fs::write(
        repo.join(".arks").join("policy.toml"),
        r#"
[trunk]
branch = "main"
mode = "pr-squash"

[refs]
protected = ["refs/heads/main"]
"#,
    )
    .unwrap();

    // Direct push to main is blocked, while pushing a feature branch passes policy check.
    let chk_main = run_arks(
        &repo,
        &["policy", "check", "--json", "--", "push", "origin", "main"],
    );
    assert_eq!(chk_main.status.code(), Some(1));
    let main_json: Value = serde_json::from_slice(&chk_main.stdout).unwrap();
    assert_eq!(main_json["allowed"], false);

    let chk_feat = run_arks(
        &repo,
        &[
            "policy", "check", "--json", "--", "push", "origin", "feat/ok",
        ],
    );
    assert!(chk_feat.status.success());
    let feat_json: Value = serde_json::from_slice(&chk_feat.stdout).unwrap();
    assert_eq!(feat_json["allowed"], true);
}

#[test]
fn multi_cli_gap_hook_matches_all_runtimes_and_enforces_policy() {
    if !Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_repo(&repo);
    fs::create_dir_all(repo.join(".arks")).unwrap();
    fs::write(
        repo.join(".arks").join("policy.toml"),
        r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "./scripts/land <sha>"

[refs]
protected = ["refs/heads/main"]
forbid_force = true
"#,
    )
    .unwrap();

    let hook_script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/arks-gap-hook.mjs");

    let run_hook = |payload: Value, enforce: bool| -> Value {
        let mut cmd = Command::new("node");
        cmd.arg(&hook_script)
            .current_dir(&repo)
            .env("ARKS_BIN", arks_bin())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if enforce {
            cmd.env("ARKS_HOOK_POLICY", "enforce");
        } else {
            cmd.env_remove("ARKS_HOOK_POLICY");
        }
        let mut child = cmd.spawn().expect("spawn node hook");
        if let Some(mut sin) = child.stdin.take() {
            sin.write_all(payload.to_string().as_bytes()).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "hook failed: {:?}", out);
        serde_json::from_slice(&out.stdout).expect("valid hook json")
    };

    // Advisory mode rewrites read-only git across Bash, shell_command, and run_shell_command.
    for (tool_name, args_obj) in [
        (
            "run_command",
            serde_json::json!({ "CommandLine": "git status" }),
        ),
        ("Bash", serde_json::json!({ "command": "git status" })),
        (
            "shell_command",
            serde_json::json!({ "command": "git status" }),
        ),
        (
            "run_shell_command",
            serde_json::json!({ "command": "git status" }),
        ),
    ] {
        let resp = run_hook(
            serde_json::json!({
                "hookEventName": "PreToolUse",
                "toolCall": { "name": tool_name, "args": args_obj }
            }),
            false,
        );
        assert_eq!(resp["decision"], "allow", "tool={tool_name} resp={resp}");
        assert_eq!(
            resp["overwrite"]["CommandLine"], "arks status",
            "tool={tool_name} resp={resp}"
        );
    }

    // Enforcing mode blocks policy-violating `arks push origin --onto main` on Claude Code Bash
    let deny_arks = run_hook(
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "arks push origin --onto main" },
            "cwd": repo.display().to_string()
        }),
        true,
    );
    assert_eq!(deny_arks["decision"], "deny");
    assert_eq!(
        deny_arks["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );
    assert!(
        deny_arks["reason"]
            .as_str()
            .unwrap()
            .contains("./scripts/land <sha>")
    );

    // Enforcing mode also blocks policy-violating `git push --force origin feat` on Gemini CLI
    let deny_git = run_hook(
        serde_json::json!({
            "hookEventName": "PreToolUse",
            "toolCall": { "name": "run_shell_command", "args": { "command": "git push --force origin feat" } }
        }),
        true,
    );
    assert_eq!(deny_git["decision"], "deny");
    assert!(
        deny_git["reason"]
            .as_str()
            .unwrap()
            .contains("refs.forbid_force")
    );
}
