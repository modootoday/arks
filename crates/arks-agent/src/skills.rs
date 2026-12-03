//! Built-in Agent Skills catalog and installer (`arks agent skills`).
//!
//! Single canonical source: `<repo-root>/skills/<name>/SKILL.md` embedded at compile time
//! via `include_str!`. By default, `arks agent skills install` writes compiled-in bytes
//! directly to `.agents/skills` (or `--dir <path>`) with zero Node.js or network needed.
//!
//! Never spawns `git`, `gh`, `node`, or `npx`.
//!
//! Cite: [[sot:root/arks-built-in-agentic-skills]], [[adr:root/20261202120500]]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

/// Canonical GitHub repository passed to `npx skills add`.
pub const CANONICAL_SKILLS_REPO: &str = "modootoday/arks";

/// Compile-time embedded built-in skill definition.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct BuiltinSkill {
    pub name: &'static str,
    pub description: &'static str,
    pub lines: &'static str,
    #[serde(skip_serializing)]
    pub content: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/builtin_skills_content.rs"));

/// Canonical built-in skills shipped inside the single `arks` binary (4 Core + 4 v2 Kinetic).
pub const BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        name: "arks-stacked-pr",
        description: "Decompose multi-layer work into small stacked PRs with --base chaining, Depends on #N, and restacking.",
        lines: "v1,v2",
        content: SKILL_STACKED_PR,
    },
    BuiltinSkill {
        name: "arks-parallel-lane",
        description: "Coordinate concurrent AI agent sessions, avoid hot-file collisions, and auto-stack overlapping work.",
        lines: "v1,v2",
        content: SKILL_PARALLEL_LANE,
    },
    BuiltinSkill {
        name: "arks-change-id",
        description: "Attach and preserve stable Arks-Change-Id commit trailers across amend, rebase, and restacking.",
        lines: "v1,v2",
        content: SKILL_CHANGE_ID,
    },
    BuiltinSkill {
        name: "arks-merge-order",
        description: "Compute conflict-free merge order across stacked PRs and cleanly restack downstream branches.",
        lines: "v1,v2",
        content: SKILL_MERGE_ORDER,
    },
    BuiltinSkill {
        name: "arks-kinetic-flow",
        description: "Opt-in v2 Kinetic daily workflow: Smartlog (sl), draft, amend, absorb, non-blocking conflicts, undo, and history notes.",
        lines: "v2",
        content: SKILL_KINETIC_FLOW,
    },
    BuiltinSkill {
        name: "arks-kinetic-workspaces",
        description: "Isolate concurrent v2 agents with Tier 1A in-memory workspaces, Tier 1B CoW sparse profiles, and unified arks leases.",
        lines: "v2",
        content: SKILL_KINETIC_WORKSPACES,
    },
    BuiltinSkill {
        name: "arks-kinetic-swarm",
        description: "Orchestrate v2 speculative sandboxes, SHA-256 attestations, atomic swarm integrate, revsets, and headless cloud commits.",
        lines: "v2",
        content: SKILL_KINETIC_SWARM,
    },
    BuiltinSkill {
        name: "arks-kinetic-stack-push",
        description: "Ship v2 changes contention-free with server-side push --onto, stack submit/sync, Commit Fabric, and Zero-Node arks ui.",
        lines: "v2",
        content: SKILL_KINETIC_STACK_PUSH,
    },
];

/// Line filter for `arks agent skills list|install|doctor --line`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineFilter {
    All,
    V1,
    V2,
}

impl LineFilter {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "all" => Ok(Self::All),
            "v1" => Ok(Self::V1),
            "v2" => Ok(Self::V2),
            other => Err(format!(
                "unknown --line `{other}` (expected `all`, `v1`, or `v2`)"
            )),
        }
    }

    pub fn matches(self, skill: &BuiltinSkill) -> bool {
        match self {
            Self::All => true,
            Self::V1 => skill.lines.split(',').any(|l| l == "v1"),
            Self::V2 => skill.lines.split(',').any(|l| l == "v2"),
        }
    }
}

/// Filter compiled-in built-in skills by release line.
pub fn filter_skills_by_line(line: LineFilter) -> Vec<&'static BuiltinSkill> {
    BUILTIN_SKILLS.iter().filter(|s| line.matches(s)).collect()
}

/// Supported installation scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallScope {
    Project,
    User,
}

/// Result status for a single offline skill write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Written(PathBuf),
    Unchanged(PathBuf),
    DryRun(PathBuf),
    SkippedModified(PathBuf),
}

/// Diagnostic status for a single installed skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorStatus {
    Clean,
    Missing,
    Outdated,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorEntry {
    pub target: String,
    pub skill: String,
    pub path: String,
    pub status: DoctorStatus,
}

/// Build the `npx --yes skills add modootoday/arks ...` argument vector.
///
/// Always passes `-y` for non-interactive shells and explicitly scopes to the
/// 4 canonical built-in skills when `selected_skills` is empty so internal
/// repository-maintainer skills under `.agents/skills/` are never installed.
pub fn build_npx_install_args(
    scope: InstallScope,
    agent: Option<&str>,
    selected_skills: &[String],
) -> Vec<String> {
    let mut argv = vec![
        "--yes".to_string(),
        "skills".to_string(),
        "add".to_string(),
        CANONICAL_SKILLS_REPO.to_string(),
        "-y".to_string(),
    ];
    if scope == InstallScope::User {
        argv.push("-g".to_string());
    }
    if let Some(a) = agent {
        argv.push("-a".to_string());
        argv.push(a.to_string());
    }
    if selected_skills.is_empty() {
        for skill in BUILTIN_SKILLS {
            argv.push("--skill".to_string());
            argv.push(skill.name.to_string());
        }
    } else {
        for name in selected_skills {
            argv.push("--skill".to_string());
            argv.push(name.clone());
        }
    }
    argv
}

/// Resolve the single cross-agent open-standard offline destination (`.agents/skills`).
pub fn resolve_offline_dir(
    scope: InstallScope,
    project_root: &Path,
    home_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    match scope {
        InstallScope::Project => Ok(project_root.join(".agents").join("skills")),
        InstallScope::User => home_dir
            .map(|h| h.join(".agents").join("skills"))
            .ok_or_else(|| "cannot resolve user home directory ($HOME / USERPROFILE)".to_string()),
    }
}

/// Install selected built-in skills offline into a destination directory.
pub fn install_skills_offline(
    dest_dir: &Path,
    skills: &[&BuiltinSkill],
    dry_run: bool,
    force: bool,
) -> Result<Vec<InstallOutcome>, String> {
    let mut outcomes = Vec::new();
    for skill in skills {
        let file_path = dest_dir.join(skill.name).join("SKILL.md");
        if let Ok(existing) = fs::read_to_string(&file_path) {
            if existing == skill.content {
                outcomes.push(InstallOutcome::Unchanged(file_path));
                continue;
            }
            if !force {
                outcomes.push(InstallOutcome::SkippedModified(file_path));
                continue;
            }
        }
        if dry_run {
            outcomes.push(InstallOutcome::DryRun(file_path));
            continue;
        }
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        fs::write(&file_path, skill.content)
            .map_err(|e| format!("failed to write {}: {e}", file_path.display()))?;
        outcomes.push(InstallOutcome::Written(file_path));
    }
    Ok(outcomes)
}

/// Inspect installed skills against the compiled-in canonical bytes.
pub fn doctor_skills(dest_dir: &Path, skills: &[&BuiltinSkill]) -> Vec<DoctorEntry> {
    skills
        .iter()
        .map(|skill| {
            let file_path = dest_dir.join(skill.name).join("SKILL.md");
            let status = match fs::read_to_string(&file_path) {
                Ok(existing) if existing == skill.content => DoctorStatus::Clean,
                Ok(_) => DoctorStatus::Outdated,
                Err(_) => DoctorStatus::Missing,
            };
            DoctorEntry {
                target: dest_dir.display().to_string(),
                skill: skill.name.to_string(),
                path: file_path.display().to_string(),
                status,
            }
        })
        .collect()
}

fn find_skill(name: &str) -> Option<&'static BuiltinSkill> {
    BUILTIN_SKILLS.iter().find(|s| s.name == name)
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn print_skills_help() {
    eprintln!(
        "\
arks agent skills — built-in Agent Skills catalog and installer

USAGE:
    arks agent skills <COMMAND> [OPTIONS]

COMMANDS:
    list [--line <all|v1|v2>] [--json]  List built-in Agent Skills (4 Core + 4 v2 Kinetic)
    show <name>                          Print canonical SKILL.md to stdout
    install [OPTIONS]                    Install built-in skills to .agents/skills (offline; zero Node.js)
    doctor [OPTIONS]                     Verify installed skills in .agents/skills (or --dir)

OPTIONS:
    --agent <name>                Unsupported in built-in installer (fails closed with manual `npx` hint)
    --line <all|v1|v2>            Filter skills by release line (default: all)
    --scope <project|user>        project (default) or user (~/.agents/skills)
    --skill <name>                Select specific skill (repeatable; default: all matching --line)
    --offline                     Default behavior (accepted for compatibility)
    --dir <path>                  Write/check explicit directory directly
    --dry-run                     Print planned writes without mutating disk
    --force                       Overwrite locally modified SKILL.md files
    --json                        Structured JSON output (list / doctor)
"
    );
}

/// Entrypoint for `arks agent skills ...`.
pub fn cmd_skills(args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        print_skills_help();
        return ExitCode::from(2);
    };
    match sub {
        "-h" | "--help" | "help" => {
            print_skills_help();
            ExitCode::SUCCESS
        }
        "list" => cmd_list(&args[1..]),
        "show" => cmd_show(&args[1..]),
        "install" => cmd_install_or_doctor(&args[1..], false),
        "doctor" => cmd_install_or_doctor(&args[1..], true),
        other => {
            eprintln!("arks agent skills: unknown subcommand `{other}`");
            print_skills_help();
            ExitCode::from(2)
        }
    }
}

fn cmd_list(args: &[String]) -> ExitCode {
    let mut as_json = false;
    let mut line = LineFilter::All;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--line" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills list: --line requires `all`, `v1`, or `v2`");
                    return ExitCode::from(2);
                };
                match LineFilter::parse(val) {
                    Ok(parsed) => line = parsed,
                    Err(e) => {
                        eprintln!("arks agent skills list: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            "-h" | "--help" => {
                print_skills_help();
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("arks agent skills list: unknown option `{other}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let selected: Vec<&BuiltinSkill> = filter_skills_by_line(line);
    if as_json {
        match serde_json::to_string_pretty(&selected) {
            Ok(out) => {
                println!("{out}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("arks agent skills list: {e}");
                ExitCode::from(1)
            }
        }
    } else {
        for s in selected {
            println!("{:<25} [{}]  {}", s.name, s.lines, s.description);
        }
        ExitCode::SUCCESS
    }
}

fn cmd_show(args: &[String]) -> ExitCode {
    let Some(name) = args.first() else {
        eprintln!("arks agent skills show: missing <name>");
        return ExitCode::from(2);
    };
    match find_skill(name) {
        Some(skill) => {
            print!("{}", skill.content);
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("arks agent skills show: unknown skill `{name}`");
            ExitCode::from(2)
        }
    }
}

fn cmd_install_or_doctor(args: &[String], is_doctor: bool) -> ExitCode {
    let mut agent: Option<String> = None;
    let mut scope = InstallScope::Project;
    let mut explicit_dir: Option<PathBuf> = None;
    let mut selected_names: Vec<String> = Vec::new();
    let mut line = LineFilter::All;
    let mut dry_run = false;
    let mut force = false;
    let mut as_json = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_skills_help();
                return ExitCode::SUCCESS;
            }
            "--agent" | "-a" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --agent requires a value");
                    return ExitCode::from(2);
                };
                if val.is_empty()
                    || val.starts_with('-')
                    || !val
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    eprintln!("arks agent skills: invalid --agent `{val}`");
                    return ExitCode::from(2);
                }
                agent = Some(val.clone());
            }
            "--line" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --line requires `all`, `v1`, or `v2`");
                    return ExitCode::from(2);
                };
                match LineFilter::parse(val) {
                    Ok(parsed) => line = parsed,
                    Err(e) => {
                        eprintln!("arks agent skills: {e}");
                        return ExitCode::from(2);
                    }
                }
            }
            "--scope" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --scope requires `project` or `user`");
                    return ExitCode::from(2);
                };
                match val.as_str() {
                    "project" => scope = InstallScope::Project,
                    "user" => scope = InstallScope::User,
                    other => {
                        eprintln!("arks agent skills: unknown --scope `{other}`");
                        return ExitCode::from(2);
                    }
                }
            }
            "-g" | "--global" => scope = InstallScope::User,
            "--skill" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --skill requires a skill name");
                    return ExitCode::from(2);
                };
                selected_names.push(val.clone());
            }
            "--dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --dir requires a path");
                    return ExitCode::from(2);
                };
                explicit_dir = Some(PathBuf::from(val));
            }
            "-y" | "--yes" | "--offline" => {}
            "--dry-run" => dry_run = true,
            "--force" => force = true,
            "--json" => as_json = true,
            other => {
                eprintln!("arks agent skills: unknown option `{other}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let skills: Vec<&BuiltinSkill> = if selected_names.is_empty() {
        filter_skills_by_line(line)
    } else {
        let mut out = Vec::new();
        for name in &selected_names {
            match find_skill(name) {
                Some(s) => out.push(s),
                None => {
                    eprintln!("arks agent skills: unknown skill `{name}`");
                    return ExitCode::from(2);
                }
            }
        }
        out
    };

    if !is_doctor && let Some(agent_name) = agent.as_deref() {
        let argv = build_npx_install_args(scope, Some(agent_name), &selected_names);
        eprintln!(
            "arks agent skills install: `--agent {agent_name}` is not supported by the built-in offline installer (never spawns `npx`).\n\
             Run externally if needed:\n  npx {}\n\
             Or omit `--agent` to install offline into `.agents/skills`.",
            argv.join(" ")
        );
        return ExitCode::from(2);
    }

    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("arks agent skills: cannot read current directory: {e}");
            return ExitCode::from(1);
        }
    };
    let home = user_home_dir();
    let dest_dir = match explicit_dir {
        Some(dir) => dir,
        None => match resolve_offline_dir(scope, &cwd, home.as_deref()) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("arks agent skills: {e}");
                return ExitCode::from(1);
            }
        },
    };

    if is_doctor {
        let report = doctor_skills(&dest_dir, &skills);
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_else(|_| "[]".to_string())
            );
        } else {
            for e in &report {
                println!(
                    "{:<10} {:<20} {}",
                    format!("{:?}", e.status).to_lowercase(),
                    e.skill,
                    e.path
                );
            }
        }
        return if report.iter().all(|e| e.status == DoctorStatus::Clean) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    match install_skills_offline(&dest_dir, &skills, dry_run, force) {
        Ok(outcomes) => {
            let mut skipped = 0usize;
            for o in outcomes {
                match o {
                    InstallOutcome::Written(p) => println!("installed  {}", p.display()),
                    InstallOutcome::Unchanged(p) => println!("up-to-date {}", p.display()),
                    InstallOutcome::DryRun(p) => println!("dry-run    {}", p.display()),
                    InstallOutcome::SkippedModified(p) => {
                        skipped += 1;
                        eprintln!(
                            "skipped    {} (locally modified; pass --force to overwrite)",
                            p.display()
                        );
                    }
                }
            }
            if skipped > 0 {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("arks agent skills install: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cev::contains_hangul;
    use tempfile::tempdir;

    #[test]
    fn embedded_skills_satisfy_agentskills_spec_and_english_only() {
        assert_eq!(BUILTIN_SKILLS.len(), 8);
        for s in BUILTIN_SKILLS {
            assert!(!s.name.is_empty() && s.name.len() <= 64);
            assert!(
                s.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            );
            assert!(!s.name.starts_with('-') && !s.name.ends_with('-') && !s.name.contains("--"));
            assert!(!s.description.is_empty() && s.description.len() <= 1024);
            assert!(
                s.content.lines().next() == Some("---"),
                "{} missing frontmatter",
                s.name
            );
            assert!(s.content.contains(&format!("name: {}", s.name)));
            assert!(
                s.content.lines().count() < 500,
                "{} exceeds 500 lines",
                s.name
            );
            assert!(!contains_hangul(s.content), "{} contains Hangul", s.name);
            assert!(!s.content.to_ascii_lowercase().contains("billing"));
        }
    }

    #[test]
    fn line_filter_selects_v1_v2_and_all_cleanly() {
        let all = filter_skills_by_line(LineFilter::All);
        let v1 = filter_skills_by_line(LineFilter::V1);
        let v2 = filter_skills_by_line(LineFilter::V2);
        assert_eq!(all.len(), 8);
        assert_eq!(v1.len(), 4);
        assert_eq!(v2.len(), 8);
        assert!(v1.iter().all(|s| s.lines == "v1,v2"));
        assert!(LineFilter::parse("invalid").is_err());

        let tmp = tempdir().unwrap();
        let v1_dir = tmp.path().join("v1-skills");
        assert_eq!(
            cmd_skills(&[
                "install".into(),
                "--line".into(),
                "v1".into(),
                "--dir".into(),
                v1_dir.display().to_string(),
            ]),
            ExitCode::SUCCESS
        );
        assert!(v1_dir.join("arks-stacked-pr/SKILL.md").is_file());
        assert!(!v1_dir.join("arks-kinetic-flow/SKILL.md").exists());
        assert_eq!(
            cmd_skills(&[
                "doctor".into(),
                "--line".into(),
                "v1".into(),
                "--dir".into(),
                v1_dir.display().to_string(),
            ]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_skills(&["list".into(), "--line".into(), "v2".into(), "--json".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_skills(&["list".into(), "--line".into(), "bogus".into()]),
            ExitCode::from(2)
        );
    }

    #[test]
    fn embedded_marketplace_manifests_are_valid_and_single_source() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let plugin_raw = fs::read_to_string(root.join(".claude-plugin/plugin.json")).unwrap();
        let market_raw = fs::read_to_string(root.join(".claude-plugin/marketplace.json")).unwrap();
        let plugin: serde_json::Value = serde_json::from_str(&plugin_raw).unwrap();
        let market: serde_json::Value = serde_json::from_str(&market_raw).unwrap();
        assert_eq!(plugin["name"], "arks");
        assert_eq!(plugin["skills"], "./skills");
        assert_eq!(market["name"], "modootoday-arks");
        assert_eq!(market["plugins"][0]["name"], "arks");
        assert_eq!(market["plugins"][0]["source"], "./");
    }

    #[test]
    fn builds_npx_skills_add_command_without_hardcoded_ide_paths() {
        let argv = build_npx_install_args(
            InstallScope::User,
            Some("cursor"),
            &["arks-stacked-pr".to_string()],
        );
        assert_eq!(
            argv,
            vec![
                "--yes",
                "skills",
                "add",
                "modootoday/arks",
                "-y",
                "-g",
                "-a",
                "cursor",
                "--skill",
                "arks-stacked-pr"
            ]
        );

        // Default (empty selection) explicitly scopes to the 8 canonical built-in skills
        // so internal repo-maintainer skills under `.agents/skills/` are never installed.
        let default_argv = build_npx_install_args(InstallScope::Project, None, &[]);
        assert_eq!(
            default_argv,
            vec![
                "--yes",
                "skills",
                "add",
                "modootoday/arks",
                "-y",
                "--skill",
                "arks-stacked-pr",
                "--skill",
                "arks-parallel-lane",
                "--skill",
                "arks-change-id",
                "--skill",
                "arks-merge-order",
                "--skill",
                "arks-kinetic-flow",
                "--skill",
                "arks-kinetic-workspaces",
                "--skill",
                "arks-kinetic-swarm",
                "--skill",
                "arks-kinetic-stack-push",
            ]
        );
    }

    #[test]
    fn offline_install_dry_run_force_and_doctor_work_on_agents_skills() {
        let tmp = tempdir().unwrap();
        let dest = resolve_offline_dir(InstallScope::Project, tmp.path(), None).unwrap();
        assert_eq!(dest, tmp.path().join(".agents").join("skills"));

        let all_skills: Vec<&BuiltinSkill> = BUILTIN_SKILLS.iter().collect();
        let dry = install_skills_offline(&dest, &all_skills, true, false).unwrap();
        assert!(dry.iter().all(|o| matches!(o, InstallOutcome::DryRun(_))));
        assert!(!dest.join("arks-stacked-pr/SKILL.md").exists());

        let written = install_skills_offline(&dest, &all_skills, false, false).unwrap();
        assert!(
            written
                .iter()
                .all(|o| matches!(o, InstallOutcome::Written(_)))
        );
        assert!(
            doctor_skills(&dest, &all_skills)
                .iter()
                .all(|e| e.status == DoctorStatus::Clean)
        );

        let edited = dest.join("arks-stacked-pr/SKILL.md");
        fs::write(&edited, "custom local edit").unwrap();
        let skipped = install_skills_offline(&dest, &[&BUILTIN_SKILLS[0]], false, false).unwrap();
        assert!(matches!(skipped[0], InstallOutcome::SkippedModified(_)));
        assert_eq!(
            doctor_skills(&dest, &[&BUILTIN_SKILLS[0]])[0].status,
            DoctorStatus::Outdated
        );

        let forced = install_skills_offline(&dest, &[&BUILTIN_SKILLS[0]], false, true).unwrap();
        assert!(matches!(forced[0], InstallOutcome::Written(_)));
        assert_eq!(
            doctor_skills(&dest, &[&BUILTIN_SKILLS[0]])[0].status,
            DoctorStatus::Clean
        );
    }

    #[test]
    fn skills_install_defaults_to_offline_without_npx_and_rejects_agent_flag() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("custom-skills");
        let dest_str = dest.display().to_string();

        // Default install without --offline or --dir resolves offline path (dry-run avoids disk mutation).
        let default_dry_code = cmd_skills(&["install".into(), "--dry-run".into()]);
        assert_eq!(default_dry_code, ExitCode::SUCCESS);

        // Default install without --offline writes offline via --dir and never spawns npx.
        let dry_code = cmd_skills(&[
            "install".into(),
            "--dir".into(),
            dest_str.clone(),
            "--dry-run".into(),
        ]);
        assert_eq!(dry_code, ExitCode::SUCCESS);
        assert!(!dest.join("arks-change-id/SKILL.md").exists());

        let install_code = cmd_skills(&["install".into(), "--dir".into(), dest_str.clone()]);
        assert_eq!(install_code, ExitCode::SUCCESS);
        for s in BUILTIN_SKILLS {
            assert!(
                dest.join(s.name).join("SKILL.md").is_file(),
                "missing installed skill {}",
                s.name
            );
        }

        // Passing --offline remains accepted as an idempotent compatibility flag.
        let offline_code = cmd_skills(&[
            "install".into(),
            "--dir".into(),
            dest_str.clone(),
            "--offline".into(),
        ]);
        assert_eq!(offline_code, ExitCode::SUCCESS);

        // Passing --agent fails closed with exit code 2 (no npx subprocess spawn).
        let agent_code = cmd_skills(&["install".into(), "--agent".into(), "cursor".into()]);
        assert_eq!(agent_code, ExitCode::from(2));

        // Doctor verifies installed skills cleanly.
        let doctor_code = cmd_skills(&["doctor".into(), "--dir".into(), dest_str, "--json".into()]);
        assert_eq!(doctor_code, ExitCode::SUCCESS);

        // Source guard: zero subprocess-spawn calls anywhere in production skills.rs.
        let src = include_str!("skills.rs");
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        let forbidden = concat!("Command", "::new");
        assert!(
            !prod_src.contains(forbidden),
            "skills.rs must never spawn subprocesses via {forbidden}"
        );
        assert!(
            !prod_src.contains("std::process::Command"),
            "skills.rs must never import std::process::Command"
        );
    }
}
