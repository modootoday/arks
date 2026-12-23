//! Gate `G67` Wave 6B-2 E2E verification for Adaptive CLI Core Phase 2:
//! - Declarative `FlagSpec` & recursive `SubcommandMeta` introspection in `arks help --json`
//!   and `Options:` rendering in subcommand `--help`
//! - Zero silent flag drops across `completion`, `shim`, `doctor`, `migrate`, `help`, `version`, `mcp`
//! - Standardized `--json` error envelope (`{"ok":false,"error":{"code":...,"message":...,"hint":...}}`)
//! - Unified `git_dispatch` & `arks-hub` catalog parity + personality isolation + git exit preservation
//! - Multi-level shell completions (`bash`, `zsh`, `fish`, `powershell`) with level-1 commands,
//!   level-2 subcommands, and per-command `--flags`
//! - User-facing `"Partial"` wording purge audit across forge & core help surfaces

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, personality: &str, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", personality)
        .env("GIT_AUTHOR_NAME", "G67 Tester")
        .env("GIT_AUTHOR_EMAIL", "g67-tester-local")
        .env("GIT_COMMITTER_NAME", "G67 Tester")
        .env("GIT_COMMITTER_EMAIL", "g67-tester-local")
        .env("ARKS_ACTOR", "g67-tester")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (code {:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn combined_text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn g67_declarative_flag_spec_and_recursive_subcommand_tree_introspection() {
    let dir = TempDir::new().unwrap();
    let raw = assert_ok(
        &run_arks(dir.path(), "arks", &["help", "--json"]),
        "arks help --json",
    );
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid help --json");
    assert_eq!(parsed["schema"], "arks-cli-help/v1");
    let cmds = parsed["commands"].as_array().expect("commands array");
    let find_cmd = |name: &str| {
        cmds.iter()
            .find(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("missing command `{name}` in help --json"))
    };

    // Ops commands expose strict_flags=true and declarative FlagSpecs.
    for strict_cmd in [
        "help",
        "version",
        "completion",
        "shim",
        "doctor",
        "migrate",
        "mcp",
    ] {
        let entry = find_cmd(strict_cmd);
        assert_eq!(
            entry["strict_flags"], true,
            "`{strict_cmd}` must declare strict_flags=true"
        );
    }

    let doctor = find_cmd("doctor");
    let doctor_flags = doctor["flags"].as_array().expect("doctor flags");
    assert!(
        doctor_flags
            .iter()
            .any(|f| f["long"] == "--json" && f["arity"] == "bool")
    );
    assert!(
        doctor_flags
            .iter()
            .any(|f| f["long"] == "--fix" && f["arity"] == "bool")
    );
    assert!(
        doctor_flags.iter().any(|f| f["long"] == "--self-host"
            && f["arity"] == "value"
            && f["value_name"] == "url")
    );

    // Recursive SubcommandMeta introspection: `mcp -> serve -> flags`, `serve -> config -> show`.
    let mcp = find_cmd("mcp");
    let mcp_tree = mcp["subcommand_tree"]
        .as_array()
        .expect("mcp subcommand_tree");
    let mcp_serve = mcp_tree
        .iter()
        .find(|s| s["name"] == "serve")
        .expect("mcp serve in subcommand_tree");
    let mcp_serve_flags = mcp_serve["flags"].as_array().expect("mcp serve flags");
    assert!(
        mcp_serve_flags
            .iter()
            .any(|f| f["long"] == "--stdio" && f["arity"] == "bool")
    );
    assert!(
        mcp_serve_flags
            .iter()
            .any(|f| f["long"] == "--http" && f["arity"] == "optional_value")
    );
    assert!(
        mcp_serve_flags
            .iter()
            .any(|f| f["long"] == "--repo" && f["arity"] == "value")
    );

    let serve = find_cmd("serve");
    let serve_tree = serve["subcommand_tree"]
        .as_array()
        .expect("serve subcommand_tree");
    let serve_cfg = serve_tree
        .iter()
        .find(|s| s["name"] == "config")
        .expect("serve config in subcommand_tree");
    let nested_cfg = serve_cfg["subcommands"]
        .as_array()
        .expect("nested serve config subcommands");
    assert!(nested_cfg.iter().any(|s| s["name"] == "show"));
    assert!(nested_cfg.iter().any(|s| s["name"] == "validate"));

    // Kinetic nested subcommand_tree introspection: `workspace -> spawn -> --in-memory`.
    let ws = find_cmd("workspace");
    let ws_tree = ws["subcommand_tree"]
        .as_array()
        .expect("workspace subcommand_tree");
    let ws_spawn = ws_tree
        .iter()
        .find(|s| s["name"] == "spawn")
        .expect("workspace spawn in subcommand_tree");
    assert!(
        ws_spawn["flags"]
            .as_array()
            .expect("spawn flags")
            .iter()
            .any(|f| f["long"] == "--in-memory")
    );

    // CatalogSummary subcommand `--help` renders `Options:` (and `Subcommands:` when present).
    for (cmd, expected_tokens) in [
        (
            "doctor",
            &["Options:", "--json", "--fix", "--self-host"][..],
        ),
        (
            "shim",
            &[
                "Subcommands:",
                "install",
                "Options:",
                "--dir",
                "--only",
                "--force",
            ][..],
        ),
        (
            "completion",
            &["Subcommands:", "bash", "Options:", "--install", "--dest"][..],
        ),
        (
            "migrate",
            &["Options:", "--from", "--from-url", "--token", "--to"][..],
        ),
    ] {
        let out = assert_ok(&run_arks(dir.path(), "arks", &[cmd, "--help"]), cmd);
        for tok in expected_tokens {
            assert!(
                out.contains(tok),
                "`arks {cmd} --help` missing `{tok}`:\n{out}"
            );
        }
    }
}

#[test]
fn g67_zero_silent_flag_drops_across_strict_ops_and_mcp_commands() {
    let dir = TempDir::new().unwrap();
    let cases: &[&[&str]] = &[
        &["completion", "bash", "--nonexistent-flag"],
        &["completion", "--nonexistent-flag"],
        &["completion", "bash", "--dest"],
        &["shim", "status", "--nonexistent-flag"],
        &["shim", "--nonexistent-flag"],
        &["shim", "status", "--dir"],
        &["doctor", "--nonexistent-flag"],
        &["doctor", "--self-host"],
        &["migrate", "--nonexistent-flag"],
        &["migrate", "--from"],
        &["help", "--nonexistent-flag"],
        &["version", "--nonexistent-flag"],
        &["mcp", "--nonexistent-flag"],
        &["mcp", "serve", "--nonexistent-flag"],
        &["mcp", "serve", "--repo"],
    ];

    for args in cases {
        let out = run_arks(dir.path(), "arks", args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "`arks {}` must fail closed with exit code 2 (zero silent flag drops), got {:?}\nstdout: {}\nstderr: {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn g67_standardized_json_error_envelope_across_ops_mcp_and_kinetic() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let assert_json_err = |cwd: &Path, args: &[&str], expected_exit: i32, expected_code: &str| {
        let out = run_arks(cwd, "arks", args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "`arks {}` expected exit {expected_exit}, got {:?}\nstdout: {}\nstderr: {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "`arks {}` stdout must be valid JSON error envelope ({e}):\nstdout: {stdout}\nstderr: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(parsed["ok"], false, "envelope ok must be false: {parsed}");
        assert_eq!(
            parsed["error"]["code"],
            expected_code,
            "unexpected error.code for `arks {}`: {parsed}",
            args.join(" ")
        );
        assert!(
            parsed["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "error.message must be non-empty: {parsed}"
        );
        parsed
    };

    // Strict ops & MCP flag failures emit usage_error envelope with hint on stdout.
    let doc_err = assert_json_err(root, &["doctor", "--json", "--bogus"], 2, "usage_error");
    assert!(doc_err["error"]["hint"].as_str().is_some());

    let help_err = assert_json_err(root, &["help", "--json", "--bogus"], 2, "usage_error");
    assert!(help_err["error"]["hint"].as_str().is_some());

    let mcp_err = assert_json_err(root, &["mcp", "--json", "--bogus"], 2, "usage_error");
    assert!(mcp_err["error"]["hint"].as_str().is_some());

    // Kinetic JSON-capable command errors outside a repository emit `not_a_repo` JSON error envelopes.
    assert_json_err(root, &["sl", "--json"], 128, "not_a_repo");
    assert_json_err(root, &["draft", "--json"], 128, "not_a_repo");

    // Seed a Kinetic repository to test Kinetic syntax/usage & --at-op read-only JSON error envelopes.
    assert_ok(&run_arks(root, "arks", &["init", "-b", "main"]), "init");
    fs::write(root.join("a.txt"), "hello\n").unwrap();
    assert_ok(&run_arks(root, "arks", &["add", "a.txt"]), "add");
    assert_ok(&run_arks(root, "arks", &["commit", "-m", "init"]), "commit");
    assert_ok(
        &run_arks(root, "arks", &["kinetic", "enable", "--json"]),
        "kinetic enable",
    );

    // Missing revset expression (`usage_error`, exit 2) and invalid revset syntax (`error`, exit 1) under `--json`.
    let rev_missing = assert_json_err(root, &["revset", "--json"], 2, "usage_error");
    assert_eq!(rev_missing["ok"], false);
    let rev_err = assert_json_err(root, &["revset", "((unclosed", "--json"], 1, "error");
    assert_eq!(rev_err["ok"], false);
    assert!(
        rev_err["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("revset")
    );

    // Mutating Kinetic command rejected under `--at-op` emits standardized JSON error envelope.
    let at_op_err = assert_json_err(
        root,
        &["--at-op", "HEAD", "draft", "--json"],
        2,
        "usage_error",
    );
    assert!(
        at_op_err["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("--at-op")
    );
}

#[test]
fn g67_unified_registry_matches_hub_catalog_and_preserves_personalities() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // 1. `arks help --json` forge layer matches `arks_hub::HUB_COMMAND_CATALOG` 1:1.
    let raw = assert_ok(
        &run_arks(root, "arks", &["help", "--json"]),
        "arks help --json",
    );
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid help json");
    let cmds = parsed["commands"].as_array().expect("commands array");

    for spec in arks_hub::HUB_COMMAND_CATALOG {
        let entry = cmds
            .iter()
            .find(|c| c["name"] == spec.name && c["layer"] == "forge")
            .unwrap_or_else(|| {
                panic!(
                    "arks help --json missing HUB_COMMAND_CATALOG entry `{}`",
                    spec.name
                )
            });
        assert_eq!(entry["summary"], spec.summary);
        let subs: Vec<&str> = entry["subcommands"]
            .as_array()
            .expect("subcommands array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(
            subs, spec.subcommands,
            "subcommands drift on `{}`",
            spec.name
        );
        let flags: Vec<&str> = entry["flags"]
            .as_array()
            .expect("flags array")
            .iter()
            .filter_map(|f| f["long"].as_str())
            .collect();
        assert_eq!(flags, spec.flags, "flags drift on `{}`", spec.name);
    }

    // 2. `gh` personality isolation: accepts forge commands, rejects git-only and kinetic verbs.
    let gh_help = assert_ok(&run_arks(root, "gh", &["help", "--json"]), "gh help --json");
    let gh_json: serde_json::Value = serde_json::from_str(&gh_help).expect("gh help json");
    assert_eq!(gh_json["personality"], "gh");
    let gh_cmds = gh_json["commands"].as_array().expect("gh commands");
    assert!(gh_cmds.iter().any(|c| c["name"] == "pr"));
    assert!(!gh_cmds.iter().any(|c| c["layer"] == "kinetic"));
    assert!(!gh_cmds.iter().any(|c| c["layer"] == "git"));

    let gh_reject_sl = run_arks(root, "gh", &["sl"]);
    assert_eq!(gh_reject_sl.status.code(), Some(2));

    // 3. `git` personality preserves distinct exit codes (`git config --get missing.key` -> exit 1)
    //    and rejects forge-exclusive leaves (`git pr` -> exit 2).
    assert_ok(&run_arks(root, "git", &["init", "-b", "main"]), "git init");
    let missing_cfg = run_arks(root, "git", &["config", "--get", "arks.nonexistent.key"]);
    assert_eq!(missing_cfg.status.code(), Some(1));
    let git_reject_pr = run_arks(root, "git", &["pr"]);
    assert_eq!(git_reject_pr.status.code(), Some(2));
}

#[test]
fn g67_multi_level_shell_completions_for_all_four_shells() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    for shell in ["bash", "zsh", "fish", "powershell"] {
        let script = assert_ok(
            &run_arks(root, "arks", &["completion", shell]),
            &format!("completion {shell}"),
        );

        // Level-1 commands & aliases
        for top in [
            "arks",
            "ws",
            "workspace",
            "pr",
            "kinetic",
            "completion",
            "doctor",
            "mcp",
            "serve",
        ] {
            assert!(
                script.contains(top),
                "completion {shell} missing level-1 command `{top}`"
            );
        }

        // Level-2 subcommands: ws -> spawn/list, pr -> list/create, kinetic -> sl/draft,
        // completion -> bash/zsh/fish/powershell.
        for sub in [
            "spawn",
            "list",
            "create",
            "sl",
            "draft",
            "bash",
            "zsh",
            "fish",
            "powershell",
        ] {
            assert!(
                script.contains(sub),
                "completion {shell} missing level-2 subcommand `{sub}`"
            );
        }

        // Per-command `--flags` (both FlagSpec and HUB_COMMAND_CATALOG).
        for flag in [
            "--json",
            "--in-memory",
            "--repo",
            "--draft",
            "--install",
            "--dest",
            "--self-host",
            "--stdio",
        ] {
            assert!(
                script.contains(flag),
                "completion {shell} missing per-command flag `{flag}`"
            );
        }

        // Verify shell-specific structural dispatch bindings for ws, pr, kinetic, completion.
        match shell {
            "bash" => {
                assert!(script.contains("case \"$cmd\" in"));
                assert!(script.contains("'ws')"));
                assert!(script.contains("'pr')"));
                assert!(script.contains("'kinetic')"));
                assert!(script.contains("'completion')"));
                // Syntax-check generated Bash script on Unix hosts where `bash` is available
                // (avoids Windows `System32\bash.exe` WSL stub failing when no distro is installed).
                #[cfg(unix)]
                {
                    let syntax = Command::new("bash")
                        .arg("-n")
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn();
                    if let Ok(mut child) = syntax {
                        use std::io::Write as _;
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(script.as_bytes());
                        }
                        let res = child.wait_with_output().expect("wait bash -n");
                        assert!(
                            res.status.success(),
                            "generated bash completion has syntax error: {}",
                            String::from_utf8_lossy(&res.stderr)
                        );
                    }
                }
            }
            "zsh" => {
                assert!(script.contains("#compdef arks"));
                assert!(script.contains("case \"${words[2]}\" in"));
                assert!(script.contains("'ws')"));
                assert!(script.contains("'pr')"));
                assert!(script.contains("'kinetic')"));
                assert!(script.contains("'completion')"));
            }
            "fish" => {
                assert!(script.contains("__fish_seen_subcommand_from ws"));
                assert!(script.contains("__fish_seen_subcommand_from pr"));
                assert!(script.contains("__fish_seen_subcommand_from kinetic"));
                assert!(script.contains("__fish_seen_subcommand_from completion"));
            }
            "powershell" => {
                assert!(script.contains("Register-ArgumentCompleter -Native -CommandName arks"));
                assert!(script.contains("$subcommands = @{"));
                assert!(script.contains("$flags = @{"));
                assert!(script.contains("'ws' = @("));
                assert!(script.contains("'pr' = @("));
                assert!(script.contains("'kinetic' = @("));
                assert!(script.contains("'completion' = @("));
            }
            _ => {}
        }
    }
}

#[test]
fn g67_user_facing_help_surfaces_emit_zero_partial_wording() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let surfaces: &[&[&str]] = &[
        &["pr", "--help"],
        &["issue", "--help"],
        &["repo", "--help"],
        &["release", "--help"],
        &["label", "--help"],
        &["gist", "--help"],
        &["--help"],
        &["help", "--json"],
    ];

    for args in surfaces {
        let out = run_arks(root, "arks", args);
        assert_ok(&out, &format!("arks {}", args.join(" ")));
        let text = combined_text(&out);
        assert!(
            !text.contains("Partial"),
            "`arks {}` leaked user-facing `Partial` wording:\n{text}",
            args.join(" ")
        );
    }
}

#[test]
fn g67_audit_regressions_umbrella_json_migrate_inline_shim_completion_double_dash_and_mcp() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let assert_json_err = |cwd: &Path, args: &[&str], expected_exit: i32, expected_code: &str| {
        let out = run_arks(cwd, "arks", args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "`arks {}` expected exit {expected_exit}, got {:?}\nstdout: {}\nstderr: {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "`arks {}` stdout must be valid JSON error envelope ({e}):\nstdout: {stdout}\nstderr: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        assert_eq!(parsed["ok"], false, "envelope ok must be false: {parsed}");
        assert_eq!(
            parsed["error"]["code"],
            expected_code,
            "unexpected error.code for `arks {}`: {parsed}",
            args.join(" ")
        );
        assert!(
            parsed["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "error.message must be non-empty: {parsed}"
        );
        parsed
    };

    // P0-2: `arks kinetic <subcmd> --json` outside a repo and unknown umbrella subcmd emit JSON error envelopes.
    assert_json_err(root, &["kinetic", "status", "--json"], 128, "not_a_repo");
    assert_json_err(root, &["kinetic", "enable", "--json"], 128, "not_a_repo");
    assert_json_err(
        root,
        &["kinetic", "nonexistent-subcmd", "--json"],
        2,
        "usage_error",
    );

    // P0-3: `arks migrate --from=<path> --to=<repo>` inline `=` syntax works cleanly and empty values fail closed.
    let repo_dir = root.join("mig-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(
        &run_arks(&repo_dir, "arks", &["init", "-b", "main"]),
        "init mig-repo",
    );
    let export_file = root.join("export.json");
    fs::write(
        &export_file,
        r#"{"issues":[{"title":"Inline Flag Issue","body":"migrated via =","state":"open"}]}"#,
    )
    .unwrap();
    let from_arg = format!("--from={}", export_file.display());
    let to_arg = format!("--to={}", repo_dir.display());
    let mig_out = assert_ok(
        &run_arks(root, "arks", &["migrate", &from_arg, &to_arg]),
        "migrate inline --from= --to=",
    );
    assert!(mig_out.contains("issues=1"));
    let store_raw = fs::read_to_string(
        repo_dir
            .join(".git")
            .join("arks")
            .join("forge")
            .join("store.json"),
    )
    .unwrap();
    assert!(store_raw.contains("Inline Flag Issue"));
    let empty_mig = run_arks(root, "arks", &["migrate", "--from=", &to_arg]);
    assert_eq!(empty_mig.status.code(), Some(2));

    // P1-4: `arks shim install --dir -f` fails missing-value instead of creating `./-f`,
    // and empty separate values (`--dir ""`, `--only ""`) fail closed with exit 2.
    let shim_workdir = root.join("shim-work");
    fs::create_dir_all(&shim_workdir).unwrap();
    let shim_short_conflict = run_arks(&shim_workdir, "arks", &["shim", "install", "--dir", "-f"]);
    assert_eq!(shim_short_conflict.status.code(), Some(2));
    assert!(
        !shim_workdir.join("-f").exists(),
        "`arks shim install --dir -f` must not create `./-f`"
    );
    let shim_empty_dir = run_arks(&shim_workdir, "arks", &["shim", "install", "--dir", ""]);
    assert_eq!(shim_empty_dir.status.code(), Some(2));
    let shim_empty_only = run_arks(&shim_workdir, "arks", &["shim", "status", "--only", ""]);
    assert_eq!(shim_empty_only.status.code(), Some(2));

    // P1-5: `arks shim --dir <tmp> status` and `arks shim --force install --dir <tmp>` work,
    // and `arks completion -- bash` stops option parsing at `--`.
    let shim_bin = root.join("shim-bin");
    let shim_status_before = assert_ok(
        &run_arks(
            root,
            "arks",
            &["shim", "--dir", shim_bin.to_str().unwrap(), "status"],
        ),
        "shim --dir <tmp> status",
    );
    assert!(shim_status_before.contains("shim dir:"));
    let shim_force_install = assert_ok(
        &run_arks(
            root,
            "arks",
            &[
                "shim",
                "--force",
                "install",
                "--dir",
                shim_bin.to_str().unwrap(),
            ],
        ),
        "shim --force install --dir <tmp>",
    );
    assert!(shim_force_install.contains("linked ->"));
    let comp_dd = assert_ok(
        &run_arks(root, "arks", &["completion", "--", "bash"]),
        "completion -- bash",
    );
    assert!(comp_dd.contains("complete -F _arks_completions arks"));

    // P1-6: `arks help -- --json` does NOT emit JSON catalog, and `arks log -- --smart` /
    // `arks log -- -r` are NOT intercepted as Kinetic flag extensions.
    let help_dd = assert_ok(
        &run_arks(root, "arks", &["help", "--", "--json"]),
        "help -- --json",
    );
    assert!(
        serde_json::from_str::<serde_json::Value>(help_dd.trim()).is_err(),
        "`arks help -- --json` must not emit JSON catalog:\n{help_dd}"
    );
    assert!(help_dd.contains("arks"));

    let log_repo = root.join("log-dd-repo");
    fs::create_dir_all(&log_repo).unwrap();
    assert_ok(
        &run_arks(&log_repo, "arks", &["init", "-b", "main"]),
        "init",
    );
    fs::write(log_repo.join("hello.txt"), "hello\n").unwrap();
    assert_ok(&run_arks(&log_repo, "arks", &["add", "hello.txt"]), "add");
    assert_ok(
        &run_arks(&log_repo, "arks", &["commit", "-m", "initial commit"]),
        "commit",
    );
    assert_ok(
        &run_arks(&log_repo, "arks", &["kinetic", "enable", "--json"]),
        "kinetic enable",
    );
    let log_smart_dd = assert_ok(
        &run_arks(&log_repo, "arks", &["log", "--", "--smart"]),
        "log -- --smart",
    );
    assert!(
        !log_smart_dd.contains("initial commit"),
        "`arks log -- --smart` must not be intercepted as Kinetic `sl`:\n{log_smart_dd}"
    );
    let log_r_dd = assert_ok(
        &run_arks(&log_repo, "arks", &["log", "--", "-r"]),
        "log -- -r",
    );
    assert!(
        !log_r_dd.contains("initial commit"),
        "`arks log -- -r` must not be intercepted as Kinetic `log -r`:\n{log_r_dd}"
    );

    // P1-7: `arks mcp --json`, `arks mcp serve --json --bogus`, and conflicting flags with `--json`
    // all emit standardized JSON error envelopes cleanly.
    let mcp_no_sub = assert_json_err(root, &["mcp", "--json"], 2, "usage_error");
    assert!(
        mcp_no_sub["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("serve")
    );
    assert_json_err(
        root,
        &["mcp", "serve", "--json", "--bogus"],
        2,
        "usage_error",
    );
    let mcp_conflict = assert_json_err(
        root,
        &["mcp", "serve", "--json", "--read-only", "--allow-write"],
        2,
        "usage_error",
    );
    assert!(
        mcp_conflict["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("--read-only")
    );
}
