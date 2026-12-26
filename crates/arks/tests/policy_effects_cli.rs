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
    let plain_repo = tmp.path().join("plain_repo");
    fs::create_dir_all(&plain_repo).unwrap();
    init_repo(&plain_repo);

    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_repo(&repo);
    fs::create_dir_all(repo.join(".arks")).unwrap();
    let base_policy = r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "./scripts/land <sha>"

[refs]
protected = ["refs/heads/main"]
forbid_force = true
"#;
    fs::write(repo.join(".arks").join("policy.toml"), base_policy).unwrap();

    let hook_script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../contrib/runtime-hooks/scripts/arks-gap-hook.mjs");

    let run_hook_raw =
        |cwd: &Path, payload: Value, enforce: bool, auto_rewrite: Option<&str>| -> String {
            let mut cmd = Command::new("node");
            cmd.arg(&hook_script)
                .current_dir(cwd)
                .env("ARKS_BIN", arks_bin())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if enforce {
                cmd.env("ARKS_HOOK_POLICY", "enforce");
            } else {
                cmd.env_remove("ARKS_HOOK_POLICY");
            }
            match auto_rewrite {
                Some(v) => {
                    cmd.env("ARKS_AUTO_REWRITE", v);
                }
                None => {
                    cmd.env_remove("ARKS_AUTO_REWRITE");
                }
            }
            let mut child = cmd.spawn().expect("spawn node hook");
            if let Some(mut sin) = child.stdin.take() {
                sin.write_all(payload.to_string().as_bytes()).unwrap();
            }
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "hook failed: {:?}", out);
            String::from_utf8(out.stdout).expect("utf8 hook stdout")
        };

    // 1. Unconfigured stock-Git repo: silent exit 0 (empty stdout, no decision=allow)
    for (tool_name, args_obj) in [
        ("Bash", serde_json::json!({ "command": "git status" })),
        (
            "run_command",
            serde_json::json!({ "CommandLine": "git status" }),
        ),
        ("Bash", serde_json::json!({ "command": "ls -la" })),
        (
            "run_command",
            serde_json::json!({ "CommandLine": "ls -la" }),
        ),
    ] {
        let stdout = run_hook_raw(
            &plain_repo,
            serde_json::json!({
                "hookEventName": "PreToolUse",
                "cwd": plain_repo.display().to_string(),
                "toolCall": { "name": tool_name, "args": args_obj }
            }),
            false,
            None,
        );
        assert!(
            stdout.is_empty(),
            "expected empty stdout for plain repo tool={tool_name}, got: {stdout}"
        );
    }

    // 2. `.arks/policy.toml` without `[agent]` and Kinetic disabled: does not rewrite git reads
    let no_agent_stdout = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" },
            "cwd": repo.display().to_string()
        }),
        false,
        None,
    );
    assert!(
        no_agent_stdout.is_empty(),
        "expected empty stdout without [agent].rewrite_git_reads, got: {no_agent_stdout}"
    );

    // 3. `[agent] rewrite_git_reads = true`: schema-accurate rewrite + pipeline exclusion
    fs::write(
        repo.join(".arks").join("policy.toml"),
        format!("{base_policy}\n[agent]\nrewrite_git_reads = true\n"),
    )
    .unwrap();
    let show_out = run_arks(&repo, &["policy", "show", "--json"]);
    assert!(show_out.status.success());
    let show_json: Value = serde_json::from_slice(&show_out.stdout).expect("policy show json");
    assert_eq!(show_json["agent"]["rewrite_git_reads"], true);

    // 3a. Antigravity `run_command` gets decision=allow + overwrite.CommandLine
    let agy_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hookEventName": "PreToolUse",
            "cwd": repo.display().to_string(),
            "toolCall": { "name": "run_command", "args": { "CommandLine": "git status" } }
        }),
        false,
        None,
    );
    let agy_resp: Value = serde_json::from_str(&agy_raw).expect("valid agy json");
    assert_eq!(agy_resp["decision"], "allow", "resp={agy_resp}");
    assert_eq!(
        agy_resp["overwrite"]["CommandLine"], "arks status",
        "resp={agy_resp}"
    );

    // 3b. Claude Code `Bash` gets hookSpecificOutput.updatedInput preserving extra fields (no overwrite/decision)
    let claude_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status", "timeout": 5000 },
            "cwd": repo.display().to_string()
        }),
        false,
        None,
    );
    let claude_resp: Value = serde_json::from_str(&claude_raw).expect("valid claude json");
    assert!(
        claude_resp.get("decision").is_none(),
        "Bash rewrite must not emit top-level decision: {claude_resp}"
    );
    assert!(
        claude_resp.get("overwrite").is_none(),
        "Bash rewrite must not emit Antigravity overwrite: {claude_resp}"
    );
    assert_eq!(
        claude_resp["hookSpecificOutput"]["hookEventName"], "PreToolUse",
        "resp={claude_resp}"
    );
    assert_eq!(
        claude_resp["hookSpecificOutput"]["updatedInput"]["command"], "arks status",
        "resp={claude_resp}"
    );
    assert_eq!(
        claude_resp["hookSpecificOutput"]["updatedInput"]["timeout"], 5000,
        "resp={claude_resp}"
    );

    // 3c. run_shell_command / shell_command without verified rewrite field exit silently
    for tool_name in ["run_shell_command", "shell_command"] {
        let other_raw = run_hook_raw(
            &repo,
            serde_json::json!({
                "hookEventName": "PreToolUse",
                "cwd": repo.display().to_string(),
                "toolCall": { "name": tool_name, "args": { "command": "git status" } }
            }),
            false,
            None,
        );
        assert!(
            other_raw.is_empty(),
            "tool={tool_name} must not emit ignored overwrite payload, got: {other_raw}"
        );
    }

    // 3d. Pipelines, redirects, command substitutions, and ARKS_AUTO_REWRITE=0 are not rewritten
    for cmd in [
        "git log -n 5 | head -n 1",
        "git diff < /dev/null",
        "git log $(echo HEAD)",
        "git log `echo HEAD`",
    ] {
        let pipe_raw = run_hook_raw(
            &repo,
            serde_json::json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": cmd },
                "cwd": repo.display().to_string()
            }),
            false,
            None,
        );
        assert!(
            pipe_raw.is_empty(),
            "shell operator/subshell `{cmd}` must not rewrite, got: {pipe_raw}"
        );
    }
    let disabled_env_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" },
            "cwd": repo.display().to_string()
        }),
        false,
        Some("0"),
    );
    assert!(
        disabled_env_raw.is_empty(),
        "ARKS_AUTO_REWRITE=0 must suppress rewrite, got: {disabled_env_raw}"
    );

    // 4. Rewriting is OFF by default even on Kinetic-enabled repos; requires `[agent] rewrite_git_reads = true` or `ARKS_AUTO_REWRITE=1`
    let kin_repo = tmp.path().join("kin_repo");
    fs::create_dir_all(&kin_repo).unwrap();
    init_repo(&kin_repo);
    assert!(run_arks(&kin_repo, &["kinetic", "enable"]).status.success());
    let kin_default_raw = run_hook_raw(
        &kin_repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" },
            "cwd": kin_repo.display().to_string()
        }),
        false,
        None,
    );
    assert!(
        kin_default_raw.is_empty(),
        "Kinetic-enabled repo must NOT rewrite by default, got: {kin_default_raw}"
    );
    let kin_env_raw = run_hook_raw(
        &kin_repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" },
            "cwd": kin_repo.display().to_string()
        }),
        false,
        Some("1"),
    );
    let kin_resp: Value = serde_json::from_str(&kin_env_raw).expect("valid kinetic json");
    assert_eq!(
        kin_resp["hookSpecificOutput"]["updatedInput"]["command"],
        "arks status"
    );

    fs::create_dir_all(kin_repo.join(".arks")).unwrap();
    fs::write(
        kin_repo.join(".arks").join("policy.toml"),
        "[agent]\nrewrite_git_reads = false\n",
    )
    .unwrap();
    let kin_opt_out_raw = run_hook_raw(
        &kin_repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" },
            "cwd": kin_repo.display().to_string()
        }),
        false,
        Some("1"),
    );
    assert!(
        kin_opt_out_raw.is_empty(),
        "rewrite_git_reads=false must override ARKS_AUTO_REWRITE=1, got: {kin_opt_out_raw}"
    );

    // 5. Enforcing mode blocks policy-violating `arks push origin --onto main` on Claude Code Bash
    let deny_arks_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": "arks push origin --onto main" },
            "cwd": repo.display().to_string()
        }),
        true,
        None,
    );
    let deny_arks: Value = serde_json::from_str(&deny_arks_raw).expect("valid deny_arks json");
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

    // Enforcing mode blocks policy-violating `git push --force origin feat` on Gemini CLI `BeforeTool`
    let deny_git_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "BeforeTool",
            "tool_name": "run_shell_command",
            "tool_input": { "command": "git push --force origin feat" }
        }),
        true,
        None,
    );
    let deny_git: Value = serde_json::from_str(&deny_git_raw).expect("valid deny_git json");
    assert_eq!(deny_git["decision"], "deny");
    assert!(
        deny_git["reason"]
            .as_str()
            .unwrap()
            .contains("refs.forbid_force")
    );

    // Gemini `BeforeTool` never rewrites read-only commands even with `ARKS_AUTO_REWRITE=1`
    let gem_readonly_raw = run_hook_raw(
        &repo,
        serde_json::json!({
            "hook_event_name": "BeforeTool",
            "tool_name": "run_shell_command",
            "tool_input": { "command": "git status" }
        }),
        false,
        Some("1"),
    );
    assert!(
        gem_readonly_raw.is_empty(),
        "Gemini run_shell_command must stay silent without rewrite payload, got: {gem_readonly_raw}"
    );
}

#[test]
fn issue_787_measured_mutations_match_help_json_and_explain_effects() {
    use std::collections::{BTreeMap, BTreeSet};

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RepoSnapshot {
        config_lines: Vec<String>,
        branch_and_tag_refs: Vec<String>,
        head_raw: String,
        head_oid: String,
        index_lines: Vec<String>,
        worktree_files: BTreeMap<String, Vec<u8>>,
        sidecar_entries: BTreeSet<String>,
    }

    fn run_git_oracle(cwd: &Path, args: &[&str]) -> Output {
        // arks-oracle: inspect repository state with stock Git for differential effect validation.
        Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "maintenance.auto")
            .env("GIT_CONFIG_VALUE_0", "false")
            .output()
            .expect("spawn git oracle")
    }

    fn collect_tree_files(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            if path.is_dir() {
                collect_tree_files(base, &path, out);
            } else if path.is_file() {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, fs::read(&path).unwrap_or_default());
            }
        }
    }

    fn collect_sidecar_paths(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.insert(format!("{rel}/"));
                collect_sidecar_paths(base, &path, out);
            } else {
                out.insert(rel);
            }
        }
    }

    fn snapshot_repo(repo: &Path) -> RepoSnapshot {
        let cfg_out = run_git_oracle(repo, &["config", "--local", "-l"]);
        let mut config_lines: Vec<String> = String::from_utf8_lossy(&cfg_out.stdout)
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        config_lines.sort();

        let ref_out = run_git_oracle(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let mut branch_and_tag_refs = Vec::new();
        let mut sidecar_entries = BTreeSet::new();
        for line in String::from_utf8_lossy(&ref_out.stdout).lines() {
            if line.starts_with("refs/arks/") || line.starts_with("refs/notes/arks/") {
                sidecar_entries.insert(format!("ref:{line}"));
            } else {
                branch_and_tag_refs.push(line.to_string());
            }
        }
        branch_and_tag_refs.sort();

        let head_raw = fs::read_to_string(repo.join(".git").join("HEAD"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let head_oid_out = run_git_oracle(repo, &["rev-parse", "--verify", "HEAD"]);
        let head_oid = String::from_utf8_lossy(&head_oid_out.stdout)
            .trim()
            .to_string();

        let idx_out = run_git_oracle(repo, &["ls-files", "--stage"]);
        let index_lines: Vec<String> = String::from_utf8_lossy(&idx_out.stdout)
            .lines()
            .map(ToOwned::to_owned)
            .collect();

        let mut worktree_files = BTreeMap::new();
        collect_tree_files(repo, repo, &mut worktree_files);
        collect_sidecar_paths(
            &repo.join(".git"),
            &repo.join(".git").join("arks"),
            &mut sidecar_entries,
        );

        RepoSnapshot {
            config_lines,
            branch_and_tag_refs,
            head_raw,
            head_oid,
            index_lines,
            worktree_files,
            sidecar_entries,
        }
    }

    fn help_effects_for_argv(help: &Value, argv: &[&str]) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let cmds = help["commands"].as_array().expect("commands array");
        let find_cmd = |name: &str| {
            cmds.iter().find(|c| {
                c["name"] == name
                    || c["aliases"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == name))
            })
        };

        let mut cmd_name = argv[0];
        let mut rest = &argv[1..];
        if cmd_name == "kinetic"
            && let Some(&sub) = rest.first()
            && !sub.starts_with('-')
            && !matches!(sub, "enable" | "disable" | "status" | "gc-journal" | "help")
            && let Some(forwarded) = find_cmd(sub)
            && forwarded["umbrella_subcommand"] == true
        {
            cmd_name = sub;
            rest = &rest[1..];
        }

        let meta =
            find_cmd(cmd_name).unwrap_or_else(|| panic!("missing `{cmd_name}` in help --json"));

        let first_pos = rest.iter().find(|a| !a.starts_with('-')).copied();
        let mut used_sub = false;
        if let Some(sub) = first_pos
            && let Some(tree) = meta["subcommand_tree"].as_array()
            && let Some(node) = tree.iter().find(|n| n["name"] == sub)
        {
            for eff in node["effects"].as_array().unwrap() {
                out.insert(eff.as_str().unwrap().to_string());
            }
            used_sub = true;
        }
        if !used_sub {
            for eff in meta["effects"].as_array().unwrap() {
                out.insert(eff.as_str().unwrap().to_string());
            }
        }
        if let Some(eflags) = meta["effect_flags"].as_array() {
            for ef in eflags {
                let flag = ef["flag"].as_str().unwrap();
                if rest.contains(&flag) {
                    for eff in ef["adds"].as_array().unwrap() {
                        out.insert(eff.as_str().unwrap().to_string());
                    }
                }
            }
        }
        out
    }

    fn assert_measured_matches_declared(
        repo: &Path,
        argv: &[&str],
        help: &Value,
    ) -> (Output, RepoSnapshot, RepoSnapshot) {
        let mut exp_args = vec!["explain-effects", "--json", "--"];
        exp_args.extend_from_slice(argv);
        let exp_out = run_arks(repo, &exp_args);
        assert!(
            exp_out.status.success(),
            "explain-effects failed for {argv:?}: {}",
            String::from_utf8_lossy(&exp_out.stderr)
        );
        let exp: Value = serde_json::from_slice(&exp_out.stdout).expect("valid explain json");
        let exp_effs: BTreeSet<String> = exp["effects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let help_effs = help_effects_for_argv(help, argv);

        let before = snapshot_repo(repo);
        let cmd_out = run_arks(repo, argv);
        assert!(
            cmd_out.status.success(),
            "command {argv:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&cmd_out.stdout),
            String::from_utf8_lossy(&cmd_out.stderr)
        );
        let after = snapshot_repo(repo);

        let mut observed: Vec<&'static str> = Vec::new();
        if before.config_lines != after.config_lines {
            observed.push("config");
        }
        if before.branch_and_tag_refs != after.branch_and_tag_refs {
            observed.push("ref-move");
        }
        if before.head_raw != after.head_raw || before.head_oid != after.head_oid {
            observed.push("head-move");
        }
        if before.index_lines != after.index_lines {
            observed.push("index");
        }
        if before.worktree_files != after.worktree_files {
            observed.push("worktree");
        }
        if before.sidecar_entries != after.sidecar_entries {
            observed.push("sidecar");
        }

        for eff in &observed {
            assert!(
                exp_effs.contains(*eff),
                "command {argv:?} mutated `{eff}` without declaring it in explain-effects: {exp_effs:?}"
            );
            assert!(
                help_effs.contains(*eff),
                "command {argv:?} mutated `{eff}` without declaring it in help --json: {help_effs:?}"
            );
        }
        (cmd_out, before, after)
    }

    let tmp = tempfile::tempdir().unwrap();
    let help_raw = run_arks(tmp.path(), &["help", "--json"]);
    assert!(help_raw.status.success());
    let help: Value = serde_json::from_slice(&help_raw.stdout).expect("help json");

    // 1. Read-only queries produce zero mutations across all 6 dimensions.
    let ro_repo = tmp.path().join("ro");
    fs::create_dir_all(&ro_repo).unwrap();
    init_repo(&ro_repo);
    for ro_argv in [
        &["status"][..],
        &["sl"][..],
        &["log", "-n", "1"][..],
        &["kinetic", "status"][..],
    ] {
        let (_, before, after) = assert_measured_matches_declared(&ro_repo, ro_argv, &help);
        assert_eq!(before, after, "read-only command {ro_argv:?} mutated repo");
        let help_effs = help_effects_for_argv(&help, ro_argv);
        assert_eq!(
            help_effs,
            BTreeSet::from(["read".to_string()]),
            "{ro_argv:?}"
        );
    }

    // 2. `init --kinetic` declares `sidecar` + `config` in effect_flags and writes the 5 config keys.
    let init_kin_dir = tmp.path().join("init-kin");
    let init_help_effs = help_effects_for_argv(&help, &["init", "--kinetic", "init-kin"]);
    assert!(init_help_effs.contains("config"));
    assert!(init_help_effs.contains("sidecar"));
    assert!(init_help_effs.contains("head-move"));
    let init_exp: Value = serde_json::from_slice(
        &run_arks(
            tmp.path(),
            &[
                "explain-effects",
                "--json",
                "--",
                "init",
                "--kinetic",
                "init-kin",
            ],
        )
        .stdout,
    )
    .unwrap();
    let init_exp_effs: Vec<&str> = init_exp["effects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(init_exp_effs.contains(&"config"));
    assert!(init_exp_effs.contains(&"sidecar"));
    assert!(init_exp_effs.contains(&"head-move"));
    assert!(
        run_arks(
            tmp.path(),
            &[
                "init",
                "--kinetic",
                "-b",
                "main",
                init_kin_dir.to_str().unwrap()
            ]
        )
        .status
        .success()
    );
    let init_snap = snapshot_repo(&init_kin_dir);
    for expected_key in [
        "log.excludedecoration=refs/arks/",
        "notes.rewrite.amend=true",
        "notes.rewrite.rebase=true",
        "notes.rewriteref=refs/notes/arks/*",
        "transfer.hiderefs=refs/arks/",
    ] {
        assert!(
            init_snap.config_lines.contains(&expected_key.to_string()),
            "init --kinetic missing config `{expected_key}`: {:?}",
            init_snap.config_lines
        );
    }

    // 3. `kinetic enable`, soft `kinetic disable` (documents & keeps config), and `--purge` (cleans config + sidecar).
    let lifecycle_repo = tmp.path().join("lifecycle");
    fs::create_dir_all(&lifecycle_repo).unwrap();
    init_repo(&lifecycle_repo);

    let (_, _, after_enable) =
        assert_measured_matches_declared(&lifecycle_repo, &["kinetic", "enable"], &help);
    for expected_key in [
        "log.excludedecoration=refs/arks/",
        "notes.rewrite.amend=true",
        "notes.rewrite.rebase=true",
        "notes.rewriteref=refs/notes/arks/*",
        "transfer.hiderefs=refs/arks/",
    ] {
        assert!(
            after_enable
                .config_lines
                .contains(&expected_key.to_string()),
            "kinetic enable missing config `{expected_key}`: {:?}",
            after_enable.config_lines
        );
    }

    let disable_help = run_arks(&lifecycle_repo, &["kinetic", "disable", "--help"]);
    assert!(disable_help.status.success());
    let disable_help_txt = String::from_utf8_lossy(&disable_help.stdout);
    assert!(
        disable_help_txt.contains("soft disable") && disable_help_txt.contains("--purge"),
        "kinetic disable --help must explain soft disable vs --purge:\n{disable_help_txt}"
    );

    let (_, before_soft, after_soft) =
        assert_measured_matches_declared(&lifecycle_repo, &["kinetic", "disable"], &help);
    assert_eq!(
        before_soft.config_lines, after_soft.config_lines,
        "soft disable keeps config"
    );
    assert!(lifecycle_repo.join(".git/arks/kinetic").is_dir());
    let soft_status: Value =
        serde_json::from_slice(&run_arks(&lifecycle_repo, &["kinetic", "status", "--json"]).stdout)
            .expect("kinetic status json after soft disable");
    assert_eq!(soft_status["enabled"], false);

    let (_, _, after_purge) = assert_measured_matches_declared(
        &lifecycle_repo,
        &["kinetic", "disable", "--purge"],
        &help,
    );
    assert!(!lifecycle_repo.join(".git/arks/kinetic").exists());
    for removed_key in [
        "log.excludedecoration=refs/arks/",
        "notes.rewrite.amend=true",
        "notes.rewrite.rebase=true",
        "notes.rewriteref=refs/notes/arks/*",
        "transfer.hiderefs=refs/arks/",
    ] {
        assert!(
            !after_purge.config_lines.contains(&removed_key.to_string()),
            "kinetic disable --purge left `{removed_key}` in config: {:?}",
            after_purge.config_lines
        );
    }

    // 4. `ws spawn` and `sandbox fork` on classic repos implicitly enable Kinetic WITH the same 5 config keys.
    let ws_repo = tmp.path().join("ws-implicit");
    let ws_outside = tmp.path().join("ws-outside-w1");
    fs::create_dir_all(&ws_repo).unwrap();
    init_repo(&ws_repo);
    let (_, _, after_ws) = assert_measured_matches_declared(
        &ws_repo,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            ws_outside.to_str().unwrap(),
            "--json",
        ],
        &help,
    );
    for expected_key in [
        "log.excludedecoration=refs/arks/",
        "notes.rewrite.amend=true",
        "notes.rewrite.rebase=true",
        "notes.rewriteref=refs/notes/arks/*",
        "transfer.hiderefs=refs/arks/",
    ] {
        assert!(
            after_ws.config_lines.contains(&expected_key.to_string()),
            "ws spawn missing `{expected_key}`: {:?}",
            after_ws.config_lines
        );
    }

    let sbx_repo = tmp.path().join("sbx-implicit");
    fs::create_dir_all(&sbx_repo).unwrap();
    init_repo(&sbx_repo);
    let (_, _, after_sbx) = assert_measured_matches_declared(
        &sbx_repo,
        &["sandbox", "fork", "--count", "1", "--json"],
        &help,
    );
    for expected_key in [
        "log.excludedecoration=refs/arks/",
        "notes.rewrite.amend=true",
        "notes.rewrite.rebase=true",
        "notes.rewriteref=refs/notes/arks/*",
        "transfer.hiderefs=refs/arks/",
    ] {
        assert!(
            after_sbx.config_lines.contains(&expected_key.to_string()),
            "sandbox fork missing `{expected_key}`: {:?}",
            after_sbx.config_lines
        );
    }

    // 5. `draft` declares `head-move`, detaches HEAD, and writes a stock-Git HEAD reflog entry.
    let draft_repo = tmp.path().join("draft-reflog");
    fs::create_dir_all(&draft_repo).unwrap();
    init_repo(&draft_repo);
    assert!(
        run_arks(&draft_repo, &["kinetic", "enable"])
            .status
            .success()
    );
    let kinetic_draft_effs = help_effects_for_argv(&help, &["kinetic", "draft", "-m", "wip"]);
    assert!(
        kinetic_draft_effs.contains("head-move"),
        "help --json kinetic subcommand_tree draft must include head-move: {kinetic_draft_effs:?}"
    );
    let (_, _, after_draft) =
        assert_measured_matches_declared(&draft_repo, &["draft", "-m", "wip"], &help);
    assert!(
        !after_draft.head_raw.starts_with("ref: "),
        "draft must detach HEAD: {}",
        after_draft.head_raw
    );
    let reflog_out = run_git_oracle(&draft_repo, &["reflog", "-1", "HEAD"]);
    assert!(reflog_out.status.success());
    let reflog_line = String::from_utf8_lossy(&reflog_out.stdout);
    assert!(
        reflog_line.contains("arks kinetic: detaching HEAD"),
        "expected HEAD reflog entry for detached draft, got: {reflog_line}"
    );
    assert!(
        run_arks(&draft_repo, &["fsck", "--full", "--strict"])
            .status
            .success(),
        "arks fsck must pass after draft"
    );
    assert!(
        run_git_oracle(&draft_repo, &["fsck", "--full", "--strict"])
            .status
            .success(),
        "git fsck oracle must pass after draft"
    );
}

#[test]
fn issue_789_policy_subcommands_scopes_override_lander_and_worktree() {
    fn run_arks_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut cmd = Command::new(arks_bin());
        cmd.args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Policy Test")
            .env("GIT_AUTHOR_EMAIL", "policy@example.com")
            .env("GIT_COMMITTER_NAME", "Policy Test")
            .env("GIT_COMMITTER_EMAIL", "policy@example.com");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().expect("spawn arks")
    }

    fn policy_check(cwd: &Path, target: &[&str], envs: &[(&str, &str)]) -> (bool, Value) {
        let mut argv = vec!["policy", "check", "--json", "--"];
        argv.extend_from_slice(target);
        let out = run_arks_env(cwd, &argv, envs);
        let parsed: Value = serde_json::from_slice(&out.stdout).expect("valid policy check json");
        (out.status.success(), parsed)
    }

    let tmp = tempfile::tempdir().unwrap();

    // Gaps 1, 2, 3: init --kinetic bypass, subcommand allow/deny, and classic-repo ws spawn refusal
    let repo1 = tmp.path().join("gaps123");
    fs::create_dir_all(&repo1).unwrap();
    init_repo(&repo1);
    fs::create_dir_all(repo1.join(".arks")).unwrap();
    fs::write(
        repo1.join(".arks/policy.toml"),
        r#"
[kinetic]
allow = ["kinetic status", "ws spawn"]
deny = ["kinetic enable", "kinetic disable"]
"#,
    )
    .unwrap();

    // Gap 1: `init --kinetic` and `init-db --kinetic` are checked as `kinetic enable`
    for init_bin in ["init", "init-db"] {
        let (ok, chk) = policy_check(&repo1, &[init_bin, "--kinetic", "sub"], &[]);
        assert!(!ok, "{init_bin} --kinetic must be denied: {chk}");
        assert_eq!(chk["explained"]["kinetic_verb"], "kinetic enable");
        assert_eq!(chk["violations"][0]["key"], "kinetic.deny");
    }
    let init_real = run_arks_env(&repo1, &["init", "--kinetic", "sub"], &[]);
    assert!(!init_real.status.success());
    assert!(!repo1.join("sub/.git/arks/kinetic").exists());

    // Gap 2: subcommand granularity (`kinetic status` allowed, `kinetic enable|disable` denied, `ws remove` denied)
    assert!(policy_check(&repo1, &["kinetic", "status"], &[]).0);
    let (_, chk_dis) = policy_check(&repo1, &["kinetic", "disable"], &[]);
    assert_eq!(chk_dis["violations"][0]["key"], "kinetic.deny");
    let (_, chk_ws_rm) = policy_check(&repo1, &["ws", "remove", "w1"], &[]);
    assert_eq!(chk_ws_rm["violations"][0]["key"], "kinetic.allow");

    // Gap 3: on a classic repo without Kinetic, `ws spawn` & `sandbox fork` fail closed with `kinetic.deny`
    let (_, chk_ws_spawn) = policy_check(&repo1, &["ws", "spawn", "w1", "--cow"], &[]);
    assert_eq!(chk_ws_spawn["allowed"], false);
    assert_eq!(chk_ws_spawn["violations"][0]["key"], "kinetic.deny");
    let outside_ws = tmp.path().join("denied-ws-w1");
    let ws_real = run_arks_env(
        &repo1,
        &[
            "ws",
            "spawn",
            "w1",
            "--cow",
            "--dir",
            outside_ws.to_str().unwrap(),
        ],
        &[],
    );
    assert!(!ws_real.status.success());
    assert!(!repo1.join(".git/arks/kinetic").exists());
    let sbx_real = run_arks_env(&repo1, &["sandbox", "fork", "--count", "1"], &[]);
    assert!(!sbx_real.status.success());
    assert!(!repo1.join(".git/arks/kinetic").exists());

    // Gap 5 (part A): non-TTY ARKS_POLICY_OVERRIDE is refused without `[override] allow_non_tty = true`
    let refused_ovr = run_arks_env(
        &repo1,
        &["kinetic", "enable"],
        &[("ARKS_POLICY_OVERRIDE", "agent attempt")],
    );
    assert!(!refused_ovr.status.success());
    assert!(
        String::from_utf8_lossy(&refused_ovr.stderr).contains("interactive TTY"),
        "expected non-TTY refusal, stderr: {}",
        String::from_utf8_lossy(&refused_ovr.stderr)
    );
    assert!(!repo1.join(".git/arks/kinetic").exists());

    // Gap 5 (part B): with `[override] allow_non_tty = true`, override works and is audited in JSONL + `op log`
    fs::write(
        repo1.join(".arks/policy.toml"),
        r#"
[kinetic]
allow = ["kinetic status", "ws spawn"]
deny = ["kinetic enable", "kinetic disable"]
[override]
enabled = true
allow_non_tty = true
"#,
    )
    .unwrap();
    let granted_ovr = run_arks_env(
        &repo1,
        &["kinetic", "enable"],
        &[("ARKS_POLICY_OVERRIDE", "ops bootstrap")],
    );
    assert!(
        granted_ovr.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&granted_ovr.stderr)
    );
    let jsonl = fs::read_to_string(repo1.join(".git/arks/policy-overrides.jsonl"))
        .expect("override jsonl audit file");
    assert!(jsonl.contains("ops bootstrap"), "{jsonl}");
    let oplog = run_arks_env(&repo1, &["op", "log", "--json"], &[]);
    assert!(oplog.status.success());
    let oplog_txt = String::from_utf8_lossy(&oplog.stdout);
    assert!(oplog_txt.contains("ops bootstrap"), "{oplog_txt}");

    // Gap 4: checkout-scoped `[kinetic.main_checkout]` vs `[kinetic.workspace]`
    let repo_scope = tmp.path().join("scopes");
    let scope_ws = tmp.path().join("scopes-ws-w1");
    fs::create_dir_all(&repo_scope).unwrap();
    init_repo(&repo_scope);
    fs::create_dir_all(repo_scope.join(".arks")).unwrap();
    fs::write(
        repo_scope.join(".arks/policy.toml"),
        r#"
[kinetic.main_checkout]
deny = ["draft", "absorb", "undo"]

[kinetic.workspace]
allow = ["draft", "absorb", "undo", "lane", "lease"]
"#,
    )
    .unwrap();
    assert!(
        run_arks(&repo_scope, &["add", ".arks/policy.toml"])
            .status
            .success()
    );
    assert!(
        run_arks(&repo_scope, &["commit", "-q", "-m", "add scope policy"])
            .status
            .success()
    );
    assert!(
        run_arks(&repo_scope, &["kinetic", "enable"])
            .status
            .success()
    );
    assert!(
        run_arks_env(
            &repo_scope,
            &[
                "ws",
                "spawn",
                "w1",
                "--cow",
                "--dir",
                scope_ws.to_str().unwrap()
            ],
            &[],
        )
        .status
        .success()
    );
    let draft_main_denied = run_arks(&repo_scope, &["draft", "-m", "main wip"]);
    assert!(!draft_main_denied.status.success());
    assert!(
        String::from_utf8_lossy(&draft_main_denied.stderr).contains("kinetic.main_checkout.deny"),
        "{}",
        String::from_utf8_lossy(&draft_main_denied.stderr)
    );
    let draft_ws_ok = run_arks(&scope_ws, &["draft", "-m", "ws wip"]);
    assert!(
        draft_ws_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&draft_ws_ok.stderr)
    );
    let swarm_ws_denied = run_arks(&scope_ws, &["swarm", "integrate", "--onto", "main"]);
    assert!(!swarm_ws_denied.status.success());
    assert!(
        String::from_utf8_lossy(&swarm_ws_denied.stderr).contains("kinetic.workspace.allow"),
        "{}",
        String::from_utf8_lossy(&swarm_ws_denied.stderr)
    );

    // Gap 6: `trunk.mode = "lander"` exemption under `ARKS_LAND=1` + `arks land`
    let repo_land = tmp.path().join("lander");
    let remote_land = tmp.path().join("lander-remote.git");
    fs::create_dir_all(&repo_land).unwrap();
    fs::create_dir_all(&remote_land).unwrap();
    assert!(
        run_arks(&remote_land, &["init", "--bare", "-q", "-b", "main"])
            .status
            .success()
    );
    init_repo(&repo_land);
    let remote_s = remote_land.to_string_lossy().replace('\\', "/");
    assert!(
        run_arks(&repo_land, &["remote", "add", "origin", &remote_s])
            .status
            .success()
    );
    assert!(
        run_arks(&repo_land, &["push", "-u", "origin", "main"])
            .status
            .success()
    );
    fs::create_dir_all(repo_land.join(".arks")).unwrap();
    fs::write(
        repo_land.join(".arks/policy.toml"),
        r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "arks push origin main"

[refs]
protected = ["main"]
forbid_force = true
"#,
    )
    .unwrap();
    assert!(
        run_arks(&repo_land, &["add", ".arks/policy.toml"])
            .status
            .success()
    );
    assert!(
        run_arks(&repo_land, &["commit", "-q", "-m", "add policy"])
            .status
            .success()
    );

    assert!(
        !run_arks(&repo_land, &["push", "origin", "main"])
            .status
            .success()
    );
    assert!(
        !run_arks_env(
            &repo_land,
            &["push", "--force", "origin", "main"],
            &[("ARKS_LAND", "1")],
        )
        .status
        .success()
    );
    assert!(
        !run_arks_env(
            &repo_land,
            &["push", "origin", "HEAD:refs/heads/feat"],
            &[("ARKS_LAND", "1")],
        )
        .status
        .success()
    );
    let land_ok = run_arks(&repo_land, &["land"]);
    assert!(
        land_ok.status.success(),
        "arks land failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&land_ok.stdout),
        String::from_utf8_lossy(&land_ok.stderr)
    );

    // Gap 7: `[worktree]` forbid_discard, forbid_stage_all, and forbid_no_verify
    let repo_wt = tmp.path().join("wt-guards");
    fs::create_dir_all(&repo_wt).unwrap();
    init_repo(&repo_wt);
    fs::create_dir_all(repo_wt.join(".arks")).unwrap();
    fs::write(
        repo_wt.join(".arks/policy.toml"),
        r#"
[worktree]
forbid_discard = true
forbid_stage_all = true
forbid_no_verify = true
"#,
    )
    .unwrap();

    for (args, expected_key) in [
        (&["reset", "--hard", "HEAD"][..], "worktree.forbid_discard"),
        (
            &["checkout", "--", "README.md"][..],
            "worktree.forbid_discard",
        ),
        (&["restore", "README.md"][..], "worktree.forbid_discard"),
        (&["clean", "-fd"][..], "worktree.forbid_discard"),
        (&["stash"][..], "worktree.forbid_discard"),
        (&["add", "-A"][..], "worktree.forbid_stage_all"),
        (&["add", "."][..], "worktree.forbid_stage_all"),
        (&["commit", "-am", "msg"][..], "worktree.forbid_stage_all"),
        (
            &["commit", "--no-verify", "-m", "msg"][..],
            "worktree.forbid_no_verify",
        ),
        (&["commit", "-nm", "msg"][..], "worktree.forbid_no_verify"),
        (
            &["push", "--no-verify", "origin", "main"][..],
            "worktree.forbid_no_verify",
        ),
    ] {
        let (ok, chk) = policy_check(&repo_wt, args, &[]);
        assert!(!ok, "expected {args:?} to be denied: {chk}");
        assert!(
            chk["violations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["key"] == expected_key),
            "expected key {expected_key} for {args:?}: {chk}"
        );
    }

    for allowed_args in [
        &["stash", "list"][..],
        &["restore", "--staged", "README.md"][..],
        &["add", "README.md"][..],
        &["push", "-n", "origin", "main"][..],
    ] {
        let (ok, chk) = policy_check(&repo_wt, allowed_args, &[]);
        assert!(ok, "expected {allowed_args:?} to be allowed: {chk}");
    }

    // Real command execution also fails closed on destructive working-tree commands.
    fs::write(repo_wt.join("README.md"), "dirty edit\n").unwrap();
    let reset_real = run_arks(&repo_wt, &["reset", "--hard", "HEAD"]);
    assert!(!reset_real.status.success());
    assert_eq!(
        fs::read_to_string(repo_wt.join("README.md")).unwrap(),
        "dirty edit\n"
    );
}

#[test]
fn issue_796_undo_rejects_unknown_flags_supports_dry_run_and_audited_kinetic_commands_fail_closed()
{
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    init_repo(root);

    assert!(run_arks(root, &["kinetic", "enable"]).status.success());
    assert!(run_arks(root, &["lane", "create", "la"]).status.success());
    assert!(run_arks(root, &["lane", "create", "lb"]).status.success());

    let op_log_before = String::from_utf8_lossy(&run_arks(root, &["op", "log"]).stdout).to_string();
    let head_before = op_log_before.lines().next().unwrap_or("").to_string();

    // Unknown flags must fail with exit code 2 (`unexpected argument`) and never mutate state.
    let bad = run_arks(root, &["undo", "--no-such-flag"]);
    assert_eq!(
        bad.status.code(),
        Some(2),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("unexpected argument"),
        "stderr: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    // `--dry-run` and `-n` preview without mutating K-Journal.
    for flag in ["--dry-run", "-n"] {
        let dry = run_arks(root, &["undo", flag]);
        assert!(
            dry.status.success(),
            "undo {flag} failed: {}",
            String::from_utf8_lossy(&dry.stderr)
        );
        let out = String::from_utf8_lossy(&dry.stdout);
        assert!(out.contains("Undo preview"), "undo {flag} stdout: {out}");

        let exp = run_arks(root, &["explain-effects", "--json", "--", "undo", flag]);
        assert!(exp.status.success());
        let exp_json: Value = serde_json::from_slice(&exp.stdout).expect("explain json");
        assert_eq!(exp_json["read_only"], true, "{flag}: {exp_json}");
    }

    let op_log_after = String::from_utf8_lossy(&run_arks(root, &["op", "log"]).stdout).to_string();
    let head_after = op_log_after.lines().next().unwrap_or("").to_string();
    assert_eq!(
        head_before, head_after,
        "preview/bad flags mutated K-Journal"
    );

    // Audited Kinetic commands also reject unknown flags with exit code 2 without mutating.
    for bad_args in [
        &["sl", "--no-such-flag"][..],
        &["draft", "--no-such-flag"][..],
        &["amend", "--no-such-flag"][..],
        &["op", "log", "--no-such-flag"][..],
        &["sandbox", "discard", "--no-such-flag"][..],
        &["ws", "exec", "ws1", "--no-such-flag"][..],
    ] {
        let res = run_arks(root, bad_args);
        assert_eq!(
            res.status.code(),
            Some(2),
            "{bad_args:?} stderr: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        assert!(
            String::from_utf8_lossy(&res.stderr).contains("unexpected argument"),
            "{bad_args:?} stderr: {}",
            String::from_utf8_lossy(&res.stderr)
        );
    }
}
