//! v1.0 CLI UX, Adaptive CommandFactory SSOT, Personality Isolation & Governance Suite.
//!
//! Verifies `.spec/sot/arks-cli-personality-factory.sot.md` rules 23-29 on the pure
//! `v1.0` 7-layer domain (zero v2.0 Kinetic infrastructure).

use serde_json::Value;
use std::process::{Command, Output};
use tempfile::TempDir;

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

const FORBIDDEN_SPECFOLD_JARGON: &[&str] = &[
    "[[sot:",
    "[[adr:",
    "Partial; not Claimed",
    "design ≠ Claimed",
    "M13 Cd-1",
    "AGENT-003",
    "B4 Docker receipt",
];

const FORBIDDEN_V2_KINETIC_VERBS: &[&str] = &[
    "kinetic",
    "sl",
    "ws",
    "workspace",
    "sandbox",
    "swarm",
    "fabric",
    "stack",
    "draft",
    "absorb",
    "undo",
    "op",
    "revset",
    "compose",
    "converge",
];

fn run_arks(personality: Option<&str>, cwd: Option<&std::path::Path>, args: &[&str]) -> Output {
    let mut cmd = Command::new(ARKS);
    if let Some(p) = personality {
        cmd.env("ARKS_PERSONALITY", p);
    } else {
        cmd.env_remove("ARKS_PERSONALITY");
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args).output().expect("spawn arks")
}

fn combined_output(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn assert_clean_vocabulary(label: &str, text: &str) {
    for tok in FORBIDDEN_SPECFOLD_JARGON {
        assert!(
            !text.contains(tok),
            "{label} leaked internal Specfold jargon `{tok}`:\n{text}"
        );
    }
    assert!(
        !text.to_ascii_lowercase().contains("kinetic"),
        "{label} leaked v2.0 Kinetic reference into v1.0:\n{text}"
    );
}

#[test]
fn top_level_help_respects_personalities_and_has_zero_jargon_or_kinetic() {
    let arks_out = run_arks(Some("arks"), None, &["--help"]);
    assert!(arks_out.status.success());
    let arks_txt = String::from_utf8_lossy(&arks_out.stdout);
    assert!(arks_txt.contains("Classic Git"));
    assert!(arks_txt.contains("Forge, Self-Hosted Server & Ops"));
    assert!(arks_txt.contains("lease"));
    assert!(arks_txt.contains("doctor"));
    assert!(!arks_txt.contains("--at-op"));
    assert_clean_vocabulary("arks --help", &arks_txt);

    let git_out = run_arks(Some("git"), None, &["--help"]);
    assert!(git_out.status.success());
    let git_txt = String::from_utf8_lossy(&git_out.stdout);
    assert!(git_txt.contains("usage: git"));
    assert!(git_txt.contains("Everyday Git commands"));
    assert!(!git_txt.contains("Forge:"));
    assert_clean_vocabulary("git --help", &git_txt);

    let gh_out = run_arks(Some("gh"), None, &["--help"]);
    assert!(gh_out.status.success());
    let gh_txt = String::from_utf8_lossy(&gh_out.stdout);
    assert!(gh_txt.contains("USAGE"));
    assert!(gh_txt.contains("gh <command> <subcommand> [flags]"));
    assert!(gh_txt.contains("CORE COMMANDS"));
    assert_clean_vocabulary("gh --help", &gh_txt);
}

#[test]
fn help_json_emits_valid_v1_catalog_across_all_personalities() {
    for p in ["arks", "git", "gh"] {
        let out = run_arks(Some(p), None, &["help", "--json"]);
        assert!(out.status.success(), "help --json failed for {p}");
        let raw = String::from_utf8_lossy(&out.stdout);
        assert_clean_vocabulary(&format!("{p} help --json"), &raw);

        let v: Value = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(v["schema"], "arks-cli-help/v1");
        assert_eq!(v["personality"], p);
        assert_eq!(
            v["layers"],
            serde_json::json!([
                "hub-alias",
                "agent",
                "ops",
                "overlap",
                "forge",
                "serve",
                "git"
            ])
        );

        let cmds = v["commands"].as_array().expect("commands array");
        assert!(!cmds.is_empty());

        let names: Vec<&str> = cmds.iter().filter_map(|c| c["name"].as_str()).collect();
        for forbidden in FORBIDDEN_V2_KINETIC_VERBS {
            assert!(
                !names.contains(forbidden),
                "v2.0 Kinetic verb `{forbidden}` leaked into `{p} help --json`"
            );
        }

        match p {
            "arks" => {
                assert!(names.contains(&"status"));
                assert!(names.contains(&"commit"));
                assert!(names.contains(&"lease"));
                assert!(names.contains(&"serve"));
                assert!(names.contains(&"daemon"));
                assert!(names.contains(&"pr"));
                assert!(names.contains(&"doctor"));
                assert!(names.contains(&"agent"));
            }
            "git" => {
                assert!(names.contains(&"status"));
                assert!(names.contains(&"commit"));
                assert!(names.contains(&"lease"));
                assert!(!names.contains(&"pr"));
                assert!(!names.contains(&"doctor"));
            }
            "gh" => {
                assert!(names.contains(&"pr"));
                assert!(names.contains(&"issue"));
                assert!(names.contains(&"status"));
                assert!(!names.contains(&"commit"));
                assert!(!names.contains(&"lease"));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn delegated_subcommand_help_is_clean_and_preserves_nested_usage() {
    let cases: &[(&[&str], &str)] = &[
        (&["lease", "--help"], "grant"),
        (&["serve", "--help"], "arks serve"),
        (&["serve", "config", "--help"], "arks serve config"),
        (&["daemon", "--help"], "--base-path"),
        (&["hub", "--help"], "arks hub"),
        (&["agent", "--help"], "arks agent"),
        (&["help", "lease"], "grant"),
        (&["help", "serve"], "arks serve"),
    ];
    for (args, expected) in cases {
        let out = run_arks(Some("arks"), None, args);
        let text = combined_output(&out);
        assert!(
            out.status.success(),
            "args {args:?} failed ({:?}):\n{text}",
            out.status.code()
        );
        assert!(
            text.contains(expected),
            "args {args:?} missing expected `{expected}`:\n{text}"
        );
        assert_clean_vocabulary(&format!("arks {}", args.join(" ")), &text);
    }
}

#[test]
fn preserve_short_h_keeps_stock_git_grep_and_show_ref_semantics() {
    let dir = TempDir::new().expect("tempdir");
    assert!(
        run_arks(Some("git"), Some(dir.path()), &["init"])
            .status
            .success()
    );
    std::fs::write(dir.path().join("hello.txt"), "needle line\n").expect("write");
    assert!(
        run_arks(Some("git"), Some(dir.path()), &["add", "hello.txt"])
            .status
            .success()
    );
    assert!(
        run_arks(
            Some("git"),
            Some(dir.path()),
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-m",
                "init",
            ],
        )
        .status
        .success()
    );

    // `grep -h` suppresses filename prefix (does NOT print usage help).
    let grep = run_arks(Some("git"), Some(dir.path()), &["grep", "-h", "needle"]);
    assert!(grep.status.success());
    let grep_out = String::from_utf8_lossy(&grep.stdout);
    assert_eq!(grep_out.trim(), "needle line");
    assert!(!grep_out.contains("usage:"));

    // `show-ref -h` prints usage per stock `git-show-ref(1)` (long `--head` lists HEAD).
    let show_ref = run_arks(Some("git"), Some(dir.path()), &["show-ref", "-h"]);
    assert!(show_ref.status.success());
    let sr_out = String::from_utf8_lossy(&show_ref.stdout);
    assert!(
        sr_out.contains("usage: git show-ref"),
        "show-ref -h output:\n{sr_out}"
    );
}

#[test]
fn dynamic_completions_and_personality_filtered_typos_derive_from_ssot() {
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = run_arks(Some("arks"), None, &["completion", shell]);
        assert!(out.status.success(), "completion {shell} failed");
        let txt = String::from_utf8_lossy(&out.stdout);
        for expected in ["commit", "status", "lease", "serve", "pr", "doctor"] {
            assert!(
                txt.contains(expected),
                "{shell} completion missing {expected}"
            );
        }
        for forbidden in ["kinetic", "sandbox", "swarm", "fabric", "absorb"] {
            assert!(
                !txt.contains(forbidden),
                "{shell} completion leaked v2.0 verb {forbidden}"
            );
        }
    }

    let typo_arks = run_arks(Some("arks"), None, &["doctr"]);
    assert!(!typo_arks.status.success());
    let typo_arks_txt = combined_output(&typo_arks);
    assert!(
        typo_arks_txt.contains("doctor"),
        "arks typo:\n{typo_arks_txt}"
    );

    let typo_git = run_arks(Some("git"), None, &["doctr"]);
    assert!(!typo_git.status.success());
    let typo_git_txt = combined_output(&typo_git);
    assert!(
        !typo_git_txt.contains("\tdoctor"),
        "git personality must not suggest arks-only `doctor`:\n{typo_git_txt}"
    );
}

#[test]
fn v2_kinetic_commands_and_at_op_fail_closed_in_v1() {
    for verb in FORBIDDEN_V2_KINETIC_VERBS {
        let out = run_arks(Some("arks"), None, &[verb]);
        assert!(
            !out.status.success(),
            "v2.0 Kinetic verb `{verb}` must fail closed on v1.0"
        );
    }

    let at_op = run_arks(Some("arks"), None, &["--at-op", "1", "status"]);
    assert!(!at_op.status.success(), "--at-op must fail closed on v1.0");
}

#[test]
fn global_options_and_version_banners_match_active_personality() {
    let dir = TempDir::new().expect("tempdir");
    assert!(
        run_arks(
            Some("arks"),
            None,
            &["-C", dir.path().to_str().unwrap(), "init"]
        )
        .status
        .success()
    );
    assert!(dir.path().join(".git").is_dir());

    let v_arks = run_arks(Some("arks"), None, &["--version"]);
    assert!(v_arks.status.success());
    assert!(String::from_utf8_lossy(&v_arks.stdout).starts_with("arks version "));

    let v_git = run_arks(Some("git"), None, &["--version"]);
    assert!(v_git.status.success());
    assert!(String::from_utf8_lossy(&v_git.stdout).starts_with("git version 2.39.5.arks."));

    let v_gh = run_arks(Some("gh"), None, &["--version"]);
    assert!(v_gh.status.success());
    assert!(String::from_utf8_lossy(&v_gh.stdout).starts_with("gh version 2.65.0-arks."));

    let exec_path = run_arks(Some("git"), None, &["--exec-path"]);
    assert!(exec_path.status.success());
    assert!(!String::from_utf8_lossy(&exec_path.stdout).trim().is_empty());
}
