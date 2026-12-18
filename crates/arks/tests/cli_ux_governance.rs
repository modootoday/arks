//! End-to-end verification of Option C Two-Tier Hybrid CLI UX, Adaptive CommandFactory,
//! `arks help --json` introspection, 100% Kinetic `--json` symmetry, unified `arks lease`,
//! OD-1 read-only safety, ergonomic discovery, strict personality isolation, and zero
//! leaked internal Specfold/governance tokens (`U1..U6`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const FORBIDDEN_INTERNAL_TOKENS: &[&str] = &[
    "[[sot:",
    "[[adr:",
    "M13 Cd-1",
    "AGENT-003",
    "B4 Docker",
    "Partial; not Claimed",
    "Partial local API",
    "Design ≠ Claimed",
    "design ≠ Claimed",
    "arks track",
];

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "UX Tester")
        .env("GIT_AUTHOR_EMAIL", "ux@example.com")
        .env("GIT_COMMITTER_NAME", "UX Tester")
        .env("GIT_COMMITTER_EMAIL", "ux@example.com")
        .env("ARKS_ACTOR", "ux-tester");
    if !envs.iter().any(|(k, _)| *k == "ARKS_PERSONALITY") {
        cmd.env("ARKS_PERSONALITY", "arks");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn combined_text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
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

fn assert_clean_user_text(text: &str, ctx: &str) {
    for tok in FORBIDDEN_INTERNAL_TOKENS {
        assert!(
            !text.contains(tok),
            "{ctx} leaked forbidden internal token `{tok}`:\n{text}"
        );
    }
}

#[test]
fn u1_top_help_kinetic_help_and_all_subcommand_help_never_fallback_to_git_manpage() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // 1. Top-level `arks --help` shows all 5 domains and clear command distinctions.
    let top_arks = assert_ok(&run_arks(root, &["--help"], &[]), "arks --help");
    for expected in [
        "Classic Git",
        "Kinetic Daily Flow & Stacks",
        "Multi-Agent Workspaces & Coordination",
        "Kinetic Admin & Advanced",
        "Forge, Self-Hosted Server & Ops",
        "workspace",
        "sandbox",
        "swarm",
        "lease",
        "arks help [<command> | --json]",
        "gui (terminal git-gui)",
        "not terminal `gui`",
        "distinct from `sandbox`/`swarm`",
    ] {
        assert!(
            top_arks.contains(expected),
            "arks --help missing `{expected}`:\n{top_arks}"
        );
    }
    assert_clean_user_text(&top_arks, "arks --help");

    // 2. Peer personalities stay strictly isolated in `--help`.
    let top_git = assert_ok(
        &run_arks(root, &["--help"], &[("ARKS_PERSONALITY", "git")]),
        "git --help",
    );
    for forbidden in ["Kinetic", "sandbox", "swarm", "revset", "workspace"] {
        assert!(
            !top_git.contains(forbidden),
            "git --help leaked `{forbidden}`:\n{top_git}"
        );
    }
    assert_clean_user_text(&top_git, "git --help");

    let top_gh = assert_ok(
        &run_arks(root, &["--help"], &[("ARKS_PERSONALITY", "gh")]),
        "gh --help",
    );
    for forbidden in ["Kinetic", "sandbox", "swarm", "revset", "workspace"] {
        assert!(
            !top_gh.contains(forbidden),
            "gh --help leaked `{forbidden}`:\n{top_gh}"
        );
    }
    assert_clean_user_text(&top_gh, "gh --help");

    // 3. Canonical `arks kinetic --help` maps the entire v2.0 surface.
    let kin_help = assert_ok(
        &run_arks(root, &["kinetic", "--help"], &[]),
        "kinetic --help",
    );
    for expected in [
        "enable",
        "status",
        "gc-journal",
        "compose",
        "converge",
        "fabric",
        "sl",
        "draft",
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
        "ui",
        "workspace",
        "sandbox",
        "swarm",
        "lease",
        "arks init --kinetic",
        "arks push <remote> --onto <branch>",
        "arks clone --profile <name>",
    ] {
        assert!(
            kin_help.contains(expected),
            "arks kinetic --help missing `{expected}`:\n{kin_help}"
        );
    }
    assert_clean_user_text(&kin_help, "arks kinetic --help");

    // 4. Every Kinetic verb & nested subcommand `--help` returns Usage and NEVER bogus `git-<cmd>(1)`.
    let help_cases: &[&[&str]] = &[
        &["kinetic", "--help"],
        &["kinetic", "enable", "--help"],
        &["kinetic", "disable", "--help"],
        &["kinetic", "status", "--help"],
        &["kinetic", "gc-journal", "--help"],
        &["kinetic", "history", "--help"],
        &["maintenance", "gc-journal", "--help"],
        &["sl", "--help"],
        &["draft", "--help"],
        &["next", "--help"],
        &["prev", "--help"],
        &["amend", "--help"],
        &["absorb", "--help"],
        &["split", "--help"],
        &["fold", "--help"],
        &["compose", "--help"],
        &["converge", "--help"],
        &["undo", "--help"],
        &["redo", "--help"],
        &["op", "--help"],
        &["op", "log", "--help"],
        &["op", "restore", "--help"],
        &["op", "revert", "--help"],
        &["conflict", "--help"],
        &["conflict", "list", "--help"],
        &["conflict", "inspect", "--help"],
        &["conflict", "resolve", "--help"],
        &["revset", "--help"],
        &["stack", "--help"],
        &["stack", "submit", "--help"],
        &["stack", "sync", "--help"],
        &["stack", "status", "--help"],
        &["history", "--help"],
        &["history", "status", "--help"],
        &["history", "export", "--help"],
        &["history", "import", "--help"],
        &["history", "sync", "--help"],
        &["ui", "--help"],
        &["workspace", "--help"],
        &["workspace", "spawn", "--help"],
        &["workspace", "exec", "--help"],
        &["workspace", "list", "--help"],
        &["workspace", "remove", "--help"],
        &["workspace", "scan", "--help"],
        &["ws", "--help"],
        &["ws", "spawn", "--help"],
        &["sandbox", "--help"],
        &["sandbox", "fork", "--help"],
        &["sandbox", "write", "--help"],
        &["sandbox", "commit", "--help"],
        &["sandbox", "eval", "--help"],
        &["sandbox", "promote", "--help"],
        &["sandbox", "discard", "--help"],
        &["sandbox", "list", "--help"],
        &["swarm", "--help"],
        &["swarm", "integrate", "--help"],
        &["fabric", "--help"],
        &["fabric", "sync", "--help"],
        &["fabric", "list", "--help"],
        &["fabric", "recover", "--help"],
        &["lease", "--help"],
        &["lease", "acquire", "--help"],
        &["lease", "grant", "--help"],
        &["lease", "check", "--help"],
        &["lease", "release", "--help"],
        &["lease", "list", "--help"],
        &["lease", "inspect", "--help"],
        &["lease", "expire", "--help"],
        &["init", "--kinetic", "--help"],
        &["clone", "--profile", "core", "--help"],
        &["push", "--onto", "main", "--help"],
        &["log", "--smart", "--help"],
        &["help", "workspace"],
        &["help", "lease"],
        &["help", "sandbox"],
        &["help", "history"],
        &["kinetic", "help", "workspace"],
        &["kinetic", "help", "lease"],
    ];

    for case in help_cases {
        let out = run_arks(root, case, &[]);
        let label = format!("arks {}", case.join(" "));
        assert_ok(&out, &label);
        let text = combined_text(&out);
        assert!(
            !text.contains("git-workspace(1)")
                && !text.contains("git-ws(1)")
                && !text.contains("git-sandbox(1)")
                && !text.contains("git-swarm(1)")
                && !text.contains("git-fabric(1)")
                && !text.contains("git-stack(1)")
                && !text.contains("git-history(1)")
                && !text.contains("git-ui(1)")
                && !text.contains("git-kinetic(1)")
                && !text.contains("git-lease(1)")
                && !text.contains("git-sl(1)"),
            "{label} fell back to bogus git-<cmd>(1):\n{text}"
        );
        assert_clean_user_text(&text, &label);
    }

    for (label, flag, personality) in [
        ("arks help --all", "--all", "arks"),
        ("arks help -a", "-a", "arks"),
        ("git help --all", "--all", "git"),
    ] {
        let out = assert_ok(
            &run_arks(root, &["help", flag], &[("ARKS_PERSONALITY", personality)]),
            label,
        );
        assert!(out.contains("status"), "{label} missing status:\n{out}");
        assert!(out.contains("commit"), "{label} missing commit:\n{out}");
        assert_clean_user_text(&out, label);
    }
}

#[test]
fn u1_u3_help_json_introspection_and_personality_filtering() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // arks personality
    let out_arks = assert_ok(
        &run_arks(root, &["help", "--json"], &[]),
        "arks help --json",
    );
    let v_arks: serde_json::Value = serde_json::from_str(&out_arks).expect("valid arks help json");
    assert_eq!(v_arks["schema"], "arks-cli-help/v1");
    assert_eq!(v_arks["personality"], "arks");
    assert!(
        v_arks["layers"].as_array().unwrap().len() >= 6,
        "layers should be populated"
    );
    let cmds = v_arks["commands"].as_array().unwrap();
    let find_cmd = |name: &str| cmds.iter().find(|c| c["name"] == name);

    let ws = find_cmd("workspace").expect("workspace entry in help --json");
    assert_eq!(ws["umbrella_subcommand"], true);
    assert_eq!(ws["supports_json"], true);
    assert!(ws["aliases"].as_array().unwrap().iter().any(|a| a == "ws"));

    let lease = find_cmd("lease").expect("lease entry in help --json");
    assert_eq!(lease["umbrella_subcommand"], true);
    assert_eq!(lease["supports_json"], true);

    for verb in [
        "sl",
        "draft",
        "next",
        "prev",
        "amend",
        "absorb",
        "split",
        "fold",
        "compose",
        "converge",
        "undo",
        "redo",
        "op",
        "conflict",
        "revset",
        "stack",
        "ui",
        "workspace",
        "sandbox",
        "swarm",
        "fabric",
        "lease",
    ] {
        let entry = find_cmd(verb).unwrap_or_else(|| panic!("missing {verb} in help --json"));
        assert_eq!(entry["umbrella_subcommand"], true, "{verb} umbrella flag");
        assert_eq!(entry["supports_json"], true, "{verb} json flag");
    }

    assert!(
        v_arks["flag_extensions"].as_array().unwrap().len() >= 5,
        "expected >=5 Kinetic flag extensions"
    );

    // git personality: zero Kinetic verbs or flag extensions
    let out_git = assert_ok(
        &run_arks(root, &["help", "--json"], &[("ARKS_PERSONALITY", "git")]),
        "git help --json",
    );
    let v_git: serde_json::Value = serde_json::from_str(&out_git).expect("valid git help json");
    assert_eq!(v_git["personality"], "git");
    assert!(v_git["flag_extensions"].as_array().unwrap().is_empty());
    assert!(
        !v_git["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["layer"] == "kinetic"),
        "git help --json must not expose kinetic layer"
    );

    // gh personality: zero Kinetic verbs or flag extensions
    let out_gh = assert_ok(
        &run_arks(root, &["help", "--json"], &[("ARKS_PERSONALITY", "gh")]),
        "gh help --json",
    );
    let v_gh: serde_json::Value = serde_json::from_str(&out_gh).expect("valid gh help json");
    assert_eq!(v_gh["personality"], "gh");
    assert!(v_gh["flag_extensions"].as_array().unwrap().is_empty());
    assert!(
        !v_gh["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["layer"] == "kinetic"),
        "gh help --json must not expose kinetic layer"
    );
}

#[test]
fn u2_u3_umbrella_forwarding_workspace_equivalence_and_100pct_json_symmetry() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("base.txt"), "base\n").unwrap();
    assert_ok(&run_arks(root, &["add", "base.txt"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "base"], &[]), "commit");

    // 1. Umbrella lifecycle with --json
    let en = assert_ok(
        &run_arks(root, &["kinetic", "enable", "--json"], &[]),
        "kinetic enable --json",
    );
    let v_en: serde_json::Value = serde_json::from_str(&en).unwrap();
    assert_eq!(v_en["ok"], true);
    assert_eq!(v_en["enabled"], true);

    // 2. Draft, amend, split, fold, next/prev, compose, converge, undo/redo, op restore/revert — ALL via `arks kinetic <cmd> --json`!
    let d1 = assert_ok(
        &run_arks(root, &["kinetic", "draft", "-m", "d1", "--json"], &[]),
        "kinetic draft d1 --json",
    );
    let v_d1: serde_json::Value = serde_json::from_str(&d1).unwrap();
    assert_eq!(v_d1["ok"], true);
    assert!(v_d1["commit_oid"].as_str().is_some());

    fs::write(root.join("a.txt"), "alpha\n").unwrap();
    fs::write(root.join("b.txt"), "beta\n").unwrap();
    let am = assert_ok(
        &run_arks(
            root,
            &["kinetic", "amend", "-m", "d1 with a+b", "--json"],
            &[],
        ),
        "kinetic amend --json",
    );
    let v_am: serde_json::Value = serde_json::from_str(&am).unwrap();
    assert_eq!(v_am["ok"], true);

    let sp = assert_ok(
        &run_arks(
            root,
            &[
                "kinetic", "split", "--paths", "a.txt", "-m", "part a", "--json",
            ],
            &[],
        ),
        "kinetic split --json",
    );
    let v_sp: serde_json::Value = serde_json::from_str(&sp).unwrap();
    assert_eq!(v_sp["ok"], true);

    let pv = assert_ok(
        &run_arks(root, &["kinetic", "prev", "--json"], &[]),
        "kinetic prev --json",
    );
    let v_pv: serde_json::Value = serde_json::from_str(&pv).unwrap();
    assert_eq!(v_pv["ok"], true);

    let nx = assert_ok(
        &run_arks(root, &["kinetic", "next", "--json"], &[]),
        "kinetic next --json",
    );
    let v_nx: serde_json::Value = serde_json::from_str(&nx).unwrap();
    assert_eq!(v_nx["ok"], true);

    let fl = assert_ok(
        &run_arks(root, &["kinetic", "fold", "--json"], &[]),
        "kinetic fold --json",
    );
    let v_fl: serde_json::Value = serde_json::from_str(&fl).unwrap();
    assert_eq!(v_fl["ok"], true);
    let folded_oid = v_fl["commit_oid"].as_str().unwrap().to_string();

    // Second branch for compose --json
    let d2 = assert_ok(
        &run_arks(
            root,
            &["kinetic", "draft", "main", "-m", "d2", "--json"],
            &[],
        ),
        "kinetic draft d2 --json",
    );
    let v_d2: serde_json::Value = serde_json::from_str(&d2).unwrap();
    let d2_oid = v_d2["commit_oid"].as_str().unwrap().to_string();
    let cmp = assert_ok(
        &run_arks(
            root,
            &[
                "kinetic",
                "compose",
                &folded_oid,
                &d2_oid,
                "-m",
                "mega",
                "--json",
            ],
            &[],
        ),
        "kinetic compose --json",
    );
    let v_cmp: serde_json::Value = serde_json::from_str(&cmp).unwrap();
    assert_eq!(v_cmp["ok"], true);

    let cnv = assert_ok(
        &run_arks(root, &["kinetic", "converge", "--json"], &[]),
        "kinetic converge --json",
    );
    let v_cnv: serde_json::Value = serde_json::from_str(&cnv).unwrap();
    assert_eq!(v_cnv["ok"], true);

    // Undo / redo / op log / op restore --json
    let un = assert_ok(
        &run_arks(root, &["kinetic", "undo", "--json"], &[]),
        "kinetic undo --json",
    );
    let v_un: serde_json::Value = serde_json::from_str(&un).unwrap();
    assert_eq!(v_un["ok"], true);

    let rd = assert_ok(
        &run_arks(root, &["kinetic", "redo", "--json"], &[]),
        "kinetic redo --json",
    );
    let v_rd: serde_json::Value = serde_json::from_str(&rd).unwrap();
    assert_eq!(v_rd["ok"], true);

    let oplog = assert_ok(
        &run_arks(root, &["kinetic", "op", "log", "--json"], &[]),
        "kinetic op log --json",
    );
    let v_ops: serde_json::Value = serde_json::from_str(&oplog).unwrap();
    let op_id = v_ops.as_array().unwrap()[0]["op_id"]
        .as_str()
        .unwrap()
        .to_string();
    let opr = assert_ok(
        &run_arks(root, &["kinetic", "op", "restore", &op_id, "--json"], &[]),
        "kinetic op restore --json",
    );
    let v_opr: serde_json::Value = serde_json::from_str(&opr).unwrap();
    assert_eq!(v_opr["ok"], true);

    // UI --check --json and gc-journal --json
    let ui_chk = assert_ok(
        &run_arks(root, &["kinetic", "ui", "--check", "--json"], &[]),
        "kinetic ui --check --json",
    );
    let v_ui: serde_json::Value = serde_json::from_str(&ui_chk).unwrap();
    assert_eq!(v_ui["ok"], true);

    let gc = assert_ok(
        &run_arks(
            root,
            &["kinetic", "gc-journal", "--retain", "32", "--json"],
            &[],
        ),
        "kinetic gc-journal --json",
    );
    let v_gc: serde_json::Value = serde_json::from_str(&gc).unwrap();
    assert_eq!(v_gc["ok"], true);

    // 3. `workspace` == `ws` == `arks kinetic workspace` equivalence
    let spw = assert_ok(
        &run_arks(
            root,
            &[
                "workspace",
                "spawn",
                "agent-u2",
                "--in-memory",
                "--from",
                "main",
                "--json",
            ],
            &[],
        ),
        "workspace spawn",
    );
    let _: serde_json::Value = serde_json::from_str(&spw).unwrap();
    let wlist = assert_ok(
        &run_arks(root, &["kinetic", "workspace", "list", "--json"], &[]),
        "kinetic workspace list",
    );
    assert!(
        wlist.contains("agent-u2"),
        "workspace list missing agent-u2: {wlist}"
    );
    let wrm = assert_ok(
        &run_arks(root, &["ws", "remove", "agent-u2", "--json"], &[]),
        "ws remove --json",
    );
    let v_wrm: serde_json::Value = serde_json::from_str(&wrm).unwrap();
    assert_eq!(v_wrm["ok"], true);

    // 4. Umbrella sandbox forwarding
    let sbf = assert_ok(
        &run_arks(
            root,
            &[
                "kinetic",
                "sandbox",
                "fork",
                "--count",
                "1",
                "--from",
                "main",
                "--prefix",
                "u2sb",
                "--in-memory",
                "--json",
            ],
            &[],
        ),
        "kinetic sandbox fork",
    );
    assert!(sbf.contains("u2sb-00"));
    assert_ok(
        &run_arks(
            root,
            &["kinetic", "sandbox", "discard", "u2sb-00", "--json"],
            &[],
        ),
        "kinetic sandbox discard",
    );
}

#[test]
fn u2_u3_u6_unified_lease_and_git_personality_preservation() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("f.txt"), "hello\n").unwrap();
    assert_ok(&run_arks(root, &["add", "f.txt"], &[]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &[]), "commit");
    assert_ok(&run_arks(root, &["kinetic", "enable"], &[]), "enable");

    // v1 durable resource lease via unified `arks lease`
    let gr = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "grant",
                "ref:refs/heads/main",
                "--holder",
                "ops-bot",
                "--ttl",
                "120",
                "--json",
            ],
            &[],
        ),
        "arks lease grant --json",
    );
    let v_gr: serde_json::Value = serde_json::from_str(&gr).unwrap();
    assert_eq!(v_gr["holder"], "ops-bot");

    let ins = assert_ok(
        &run_arks(
            root,
            &["lease", "inspect", "ref:refs/heads/main", "--json"],
            &[],
        ),
        "arks lease inspect --json",
    );
    assert!(ins.contains("ops-bot"));

    // v2 scoped intent lease via BOTH `arks lease` AND `arks kinetic lease`
    let acq = assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "acquire",
                "--path",
                "crates/arks",
                "--holder",
                "agent-01",
                "--ttl",
                "120",
                "--intent",
                "cli refactor",
                "--json",
            ],
            &[],
        ),
        "arks lease acquire --json",
    );
    let v_acq: serde_json::Value = serde_json::from_str(&acq).unwrap();
    assert_eq!(v_acq["holder"], "agent-01");

    // Hierarchical conflict check via `arks kinetic lease`
    let conflict_out = run_arks(
        root,
        &[
            "kinetic",
            "lease",
            "acquire",
            "--path",
            "crates/arks/src",
            "--holder",
            "agent-02",
            "--ttl",
            "60",
        ],
        &[],
    );
    assert!(
        !conflict_out.status.success(),
        "nested path lease held by another agent must fail closed"
    );

    let chk = assert_ok(
        &run_arks(
            root,
            &[
                "kinetic",
                "lease",
                "check",
                "--path",
                "crates/arks",
                "--holder",
                "agent-01",
                "--json",
            ],
            &[],
        ),
        "kinetic lease check --json",
    );
    let v_chk: serde_json::Value = serde_json::from_str(&chk).unwrap();
    assert_eq!(v_chk["ok"], true);
    assert_eq!(v_chk["conflicts"], false);

    let list_both = assert_ok(
        &run_arks(root, &["lease", "list", "--json"], &[]),
        "arks lease list --json",
    );
    let v_both: serde_json::Value = serde_json::from_str(&list_both).unwrap();
    let arr = v_both.as_array().expect("unified lease list JSON array");
    assert!(
        arr.iter()
            .any(|e| e["kind"] == "resource" && e["holder"] == "ops-bot")
    );
    assert!(
        arr.iter()
            .any(|e| e["kind"] == "intent" && e["holder"] == "agent-01")
    );

    assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "release",
                "--path",
                "crates/arks",
                "--holder",
                "agent-01",
                "--json",
            ],
            &[],
        ),
        "lease release intent",
    );
    assert_ok(
        &run_arks(
            root,
            &[
                "lease",
                "release",
                "ref:refs/heads/main",
                "--holder",
                "ops-bot",
                "--json",
            ],
            &[],
        ),
        "lease release resource",
    );
    assert_ok(
        &run_arks(root, &["lease", "expire", "--json"], &[]),
        "lease expire resource",
    );

    // Classic `git` personality keeps v1 durable resource `lease` semantics untouched
    let git_lease = assert_ok(
        &run_arks(root, &["lease", "list"], &[("ARKS_PERSONALITY", "git")]),
        "git lease list",
    );
    assert_clean_user_text(&git_lease, "git lease list");
}

#[test]
fn u4_od1_readonly_kinetic_queries_never_mutate_classic_repo() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(
        &run_arks(root, &["init", "-b", "main"], &[]),
        "classic init",
    );
    fs::write(root.join("readme.txt"), "classic\n").unwrap();
    assert_ok(&run_arks(root, &["add", "readme.txt"], &[]), "add");
    assert_ok(
        &run_arks(root, &["commit", "-m", "classic commit"], &[]),
        "commit",
    );

    let sidecar = root.join(".git/arks/kinetic");
    let legacy_v2 = root.join(".git/arks/v2");
    assert!(
        !sidecar.exists() && !legacy_v2.exists(),
        "classic init must not create .git/arks/kinetic or .git/arks/v2"
    );

    // Execute every read-only Kinetic query + doctor on a classic repo.
    let queries: &[&[&str]] = &[
        &["kinetic", "status"],
        &["kinetic", "status", "--json"],
        &["history", "status", "--json"],
        &["sl"],
        &["sl", "--json"],
        &["revset", "all()", "--json"],
        &["conflict", "list", "--json"],
        &["conflict", "inspect", "--json"],
        &["op", "log", "--json"],
        &["sandbox", "list", "--json"],
        &["doctor", "--json"],
    ];
    for q in queries {
        let out = run_arks(root, q, &[]);
        assert_ok(&out, &format!("readonly arks {}", q.join(" ")));
        assert!(
            !sidecar.exists() && !legacy_v2.exists(),
            "read-only command `arks {}` MUST NOT create `.git/arks/kinetic/` on classic repo (OD-1)",
            q.join(" ")
        );
    }
}

#[test]
fn u4_completion_typos_shim_remove_and_doctor_kinetic_diagnostics() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // 1. Shell completions include Kinetic verbs dynamically from CommandRegistry.
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = assert_ok(&run_arks(root, &["completion", shell], &[]), shell);
        for verb in [
            "kinetic",
            "workspace",
            "ws",
            "sandbox",
            "swarm",
            "undo",
            "revset",
            "lease",
            "sl",
        ] {
            assert!(out.contains(verb), "completion {shell} missing `{verb}`");
        }
    }

    // 2. Fuzzy typo suggestions include Kinetic under `arks` and exclude Kinetic under `git`.
    let typo_arks = run_arks(root, &["kinetik"], &[]);
    assert!(!typo_arks.status.success());
    let typo_arks_txt = combined_text(&typo_arks);
    assert!(
        typo_arks_txt.contains("kinetic"),
        "arks typo suggestion missing `kinetic`:\n{typo_arks_txt}"
    );

    let typo_git = run_arks(root, &["kinetik"], &[("ARKS_PERSONALITY", "git")]);
    assert!(!typo_git.status.success());
    let typo_git_txt = combined_text(&typo_git);
    assert!(
        !typo_git_txt.contains("\tkinetic"),
        "git personality typo suggestion leaked `kinetic`:\n{typo_git_txt}"
    );

    // 3. `arks shim remove` works identically to `arks shim uninstall`.
    let shim_dir = root.join("shims");
    assert_ok(
        &run_arks(
            root,
            &["shim", "install", "--dir", shim_dir.to_str().unwrap()],
            &[],
        ),
        "shim install",
    );
    assert_ok(
        &run_arks(
            root,
            &["shim", "remove", "--dir", shim_dir.to_str().unwrap()],
            &[],
        ),
        "shim remove",
    );

    // 4. `arks doctor --json` reports kinetic state before and after enabling.
    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    let doc_off = assert_ok(&run_arks(root, &["doctor", "--json"], &[]), "doctor off");
    let v_off: serde_json::Value = serde_json::from_str(&doc_off).unwrap();
    assert_eq!(v_off["repository"]["kinetic"]["enabled"], false);

    assert_ok(&run_arks(root, &["kinetic", "enable"], &[]), "enable");
    let doc_on = assert_ok(&run_arks(root, &["doctor", "--json"], &[]), "doctor on");
    let v_on: serde_json::Value = serde_json::from_str(&doc_on).unwrap();
    assert_eq!(v_on["repository"]["kinetic"]["enabled"], true);
    assert!(
        v_on["repository"]["kinetic"]["journal_heads"]
            .as_u64()
            .unwrap()
            >= 1
    );
}

#[test]
fn u5_zero_leaked_internal_governance_tokens_across_cli_surfaces() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    type SurfaceCase<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);
    let surfaces: &[SurfaceCase<'_>] = &[
        (&["hub", "--help"], &[]),
        (&["hub", "extension", "--help"], &[]),
        (&["hub", "review", "--help"], &[]),
        (&["hub", "codespace"], &[]),
        (&["agent", "--help"], &[]),
        (&["agent", "provider", "--help"], &[]),
        (&["agent", "provider", "list"], &[]),
        (&["serve", "--help"], &[]),
        (&["serve", "config", "--help"], &[]),
        (&["daemon", "--help"], &[]),
        (&["gitk"], &[]),
        (&["scalar"], &[]),
        (&["sl"], &[("ARKS_PERSONALITY", "gh")]),
        (&["pr"], &[("ARKS_PERSONALITY", "git")]),
    ];

    for (args, envs) in surfaces {
        let out = run_arks(root, args, envs);
        let text = combined_text(&out);
        assert_clean_user_text(&text, &format!("arks {} (envs={envs:?})", args.join(" ")));
    }
}

#[test]
fn issue_864_872_878_lease_ttl_ownership_grant_inspect_and_list_flags() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let env = [
        ("GIT_AUTHOR_NAME", "p"),
        ("GIT_AUTHOR_EMAIL", "p@example.invalid"),
        ("GIT_COMMITTER_NAME", "p"),
        ("GIT_COMMITTER_EMAIL", "p@example.invalid"),
        ("USER", "p"),
    ];

    assert_ok(&run_arks(root, &["init", "-b", "main"], &env), "init");
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/x.txt"), "1\n").unwrap();
    assert_ok(&run_arks(root, &["add", "-A"], &env), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "init"], &env), "commit");
    assert_ok(&run_arks(root, &["kinetic", "enable"], &env), "enable");
    assert_ok(&run_arks(root, &["lane", "create", "la"], &env), "lane la");

    // #864: --ttl 0 / --ttl-secs 0 rejected with usage exit code 2 across acquire, renew, grant.
    for args in [
        vec![
            "lease", "acquire", "--path", "pkg-a", "--holder", "a", "--ttl", "0",
        ],
        vec![
            "lease",
            "acquire",
            "--path",
            "pkg-a",
            "--holder",
            "a",
            "--ttl-secs",
            "0",
        ],
        vec![
            "lease",
            "grant",
            "ref:refs/heads/main",
            "--holder",
            "a",
            "--ttl",
            "0",
        ],
        vec![
            "lease",
            "grant",
            "ref:refs/heads/main",
            "--holder",
            "a",
            "--ttl-secs",
            "0",
        ],
    ] {
        let out = run_arks(root, &args, &env);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            combined_text(&out)
        );
    }

    // #864 & #872: unified `--ttl` naming and default `--holder` documentation in help.
    let help_out = assert_ok(&run_arks(root, &["lease", "--help"], &env), "lease help");
    assert!(help_out.contains("grant   <resource_id> --holder <name> [--ttl <secs>]"));
    assert!(help_out.contains("When --holder is omitted"));
    let acq_help = assert_ok(
        &run_arks(root, &["lease", "acquire", "--help"], &env),
        "acquire help",
    );
    assert!(acq_help.contains("When --holder is omitted"));

    // Acquire intent lease held by `h-la` on `la`.
    assert_ok(
        &run_arks(
            root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "h-la", "--ttl",
                "600",
            ],
            &env,
        ),
        "acquire h-la",
    );

    // #864: renew --ttl 0 rejected with exit 2.
    let renew_zero = run_arks(
        root,
        &[
            "lease", "renew", "--path", "pkg-a", "--holder", "h-la", "--lane", "la", "--ttl", "0",
        ],
        &env,
    );
    assert_eq!(renew_zero.status.code(), Some(2));

    // #872: release & renew by non-holder name both actual holder and requester without retry-jitter advice.
    let rel_bad = run_arks(
        root,
        &[
            "lease", "release", "--path", "pkg-a", "--holder", "intruder",
        ],
        &env,
    );
    assert!(!rel_bad.status.success());
    let rel_err = String::from_utf8_lossy(&rel_bad.stderr);
    assert!(
        rel_err.contains("is held by h-la, not by intruder"),
        "rel_err={rel_err}"
    );
    assert!(!rel_err.contains("retry with jitter"));

    let rel_default = run_arks(root, &["lease", "release", "--path", "pkg-a"], &env);
    assert!(!rel_default.status.success());
    let rel_def_err = String::from_utf8_lossy(&rel_default.stderr);
    assert!(
        rel_def_err.contains("is held by h-la, not by "),
        "rel_def_err={rel_def_err}"
    );
    assert!(
        !rel_def_err.contains("not by h-la"),
        "rel_def_err={rel_def_err}"
    );

    let ren_bad = run_arks(
        root,
        &[
            "lease", "renew", "--path", "pkg-a", "--holder", "intruder", "--lane", "la", "--ttl",
            "600",
        ],
        &env,
    );
    assert!(!ren_bad.status.success());
    let ren_err = String::from_utf8_lossy(&ren_bad.stderr);
    assert!(
        ren_err.contains("is held by h-la, not by intruder"),
        "ren_err={ren_err}"
    );
    assert!(!ren_err.contains("retry with jitter"));

    // #878: lease inspect (no args) covers intent leases too and suppresses catalog note spam by default.
    let insp = assert_ok(&run_arks(root, &["lease", "inspect"], &env), "inspect");
    assert!(
        insp.contains("path:pkg-a") && insp.contains("h-la"),
        "insp={insp}"
    );
    assert!(!insp.contains("note: AGENT-003"), "insp={insp}");

    // #878: lease grant refuses malformed resource IDs and refuses overlapping intent leases.
    for bad_id in ["garbage id", "nocolon", "unknown:id", "path:../escape"] {
        let g = run_arks(root, &["lease", "grant", bad_id, "--holder", "b"], &env);
        assert_eq!(g.status.code(), Some(2), "{bad_id}: {}", combined_text(&g));
    }
    let grant_overlap = run_arks(
        root,
        &[
            "lease",
            "grant",
            "path:pkg-a",
            "--holder",
            "b",
            "--ttl",
            "60",
        ],
        &env,
    );
    assert!(!grant_overlap.status.success());

    // #862: lease list --bogus rejected with exit 2.
    let bogus_list = run_arks(root, &["lease", "list", "--bogus"], &env);
    assert_eq!(bogus_list.status.code(), Some(2));
}
