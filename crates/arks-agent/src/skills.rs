//! Built-in Agent Skills catalog and offline installer (`arks agent skills`).
//!
//! Single canonical source: `<repo-root>/skills/<name>/SKILL.md` embedded at compile time
//! via `include_str!` so `arks agent skills` works completely offline with zero external
//! dependencies (no Node.js, no `pmcp`, no `git`/`gh` subprocesses).
//!
//! Cite: [[sot:root/arks-built-in-agentic-skills]], [[adr:root/20261202120500]]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;

/// Compile-time embedded built-in skill definition.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct BuiltinSkill {
    pub name: &'static str,
    pub description: &'static str,
    pub lines: &'static str,
    #[serde(skip_serializing)]
    pub content: &'static str,
}

/// Canonical built-in skills shipped inside the single `arks` binary (v1 + v2 common).
pub const BUILTIN_SKILLS: &[BuiltinSkill] = &[
    BuiltinSkill {
        name: "arks-stacked-pr",
        description: "Decompose multi-layer work into small stacked PRs with --base chaining, Depends on #N, and restacking.",
        lines: "v1,v2",
        content: include_str!("../../../skills/arks-stacked-pr/SKILL.md"),
    },
    BuiltinSkill {
        name: "arks-parallel-lane",
        description: "Coordinate concurrent AI agent sessions, avoid hot-file collisions, and auto-stack overlapping work.",
        lines: "v1,v2",
        content: include_str!("../../../skills/arks-parallel-lane/SKILL.md"),
    },
    BuiltinSkill {
        name: "arks-change-id",
        description: "Attach and preserve stable Arks-Change-Id commit trailers across amend, rebase, and restacking.",
        lines: "v1,v2",
        content: include_str!("../../../skills/arks-change-id/SKILL.md"),
    },
    BuiltinSkill {
        name: "arks-merge-order",
        description: "Compute conflict-free merge order across stacked PRs and cleanly restack downstream branches.",
        lines: "v1,v2",
        content: include_str!("../../../skills/arks-merge-order/SKILL.md"),
    },
];

/// Supported installation scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallScope {
    Project,
    User,
}

/// Supported AI coding agent targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentTarget {
    Auto,
    Agents,
    Claude,
    Cursor,
    Codex,
    Copilot,
    Gemini,
    Windsurf,
    All,
}

impl AgentTarget {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "agents" | "open" => Some(Self::Agents),
            "claude" | "claude-code" => Some(Self::Claude),
            "cursor" => Some(Self::Cursor),
            "codex" => Some(Self::Codex),
            "copilot" | "github" => Some(Self::Copilot),
            "gemini" | "antigravity" => Some(Self::Gemini),
            "windsurf" => Some(Self::Windsurf),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Result status for a single skill installation attempt.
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

/// Resolve destination skill root directories for an agent target and scope.
pub fn resolve_target_dirs(
    target: AgentTarget,
    scope: InstallScope,
    project_root: &Path,
    home_dir: Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    let base = match scope {
        InstallScope::Project => project_root.to_path_buf(),
        InstallScope::User => home_dir.map(Path::to_path_buf).ok_or_else(|| {
            "cannot resolve user home directory ($HOME / USERPROFILE)".to_string()
        })?,
    };

    let rel = |sub: &str| base.join(sub);
    let dirs = match target {
        AgentTarget::Agents => vec![rel(".agents/skills")],
        AgentTarget::Claude => vec![rel(".claude/skills")],
        AgentTarget::Cursor => vec![rel(".cursor/skills")],
        AgentTarget::Codex => vec![rel(".codex/skills")],
        AgentTarget::Copilot => vec![match scope {
            InstallScope::Project => rel(".github/skills"),
            InstallScope::User => rel(".copilot/skills"),
        }],
        AgentTarget::Gemini => vec![rel(".gemini/skills")],
        AgentTarget::Windsurf => vec![match scope {
            InstallScope::Project => rel(".windsurf/skills"),
            InstallScope::User => rel(".codeium/windsurf/skills"),
        }],
        AgentTarget::All => vec![
            rel(".agents/skills"),
            rel(".claude/skills"),
            rel(".cursor/skills"),
            rel(".codex/skills"),
            match scope {
                InstallScope::Project => rel(".github/skills"),
                InstallScope::User => rel(".copilot/skills"),
            },
            rel(".gemini/skills"),
            match scope {
                InstallScope::Project => rel(".windsurf/skills"),
                InstallScope::User => rel(".codeium/windsurf/skills"),
            },
        ],
        AgentTarget::Auto => {
            let mut detected = Vec::new();
            let probes: &[(&str, &str)] = match scope {
                InstallScope::Project => &[
                    (".claude", ".claude/skills"),
                    (".cursor", ".cursor/skills"),
                    (".codex", ".codex/skills"),
                    (".github", ".github/skills"),
                    (".gemini", ".gemini/skills"),
                    (".windsurf", ".windsurf/skills"),
                ],
                InstallScope::User => &[
                    (".claude", ".claude/skills"),
                    (".cursor", ".cursor/skills"),
                    (".codex", ".codex/skills"),
                    (".copilot", ".copilot/skills"),
                    (".gemini", ".gemini/skills"),
                    (".codeium/windsurf", ".codeium/windsurf/skills"),
                ],
            };
            for (probe, dest) in probes {
                if base.join(probe).is_dir() {
                    detected.push(rel(dest));
                }
            }
            if detected.is_empty() {
                detected.push(rel(".agents/skills"));
            }
            detected
        }
    };
    Ok(dirs)
}

/// Install selected built-in skills into one or more destination directories.
pub fn install_skills(
    dest_dirs: &[PathBuf],
    skills: &[&BuiltinSkill],
    dry_run: bool,
    force: bool,
) -> Result<Vec<InstallOutcome>, String> {
    let mut outcomes = Vec::new();
    for root in dest_dirs {
        for skill in skills {
            let file_path = root.join(skill.name).join("SKILL.md");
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
    }
    Ok(outcomes)
}

/// Inspect installed skills against the compiled-in canonical bytes.
pub fn doctor_skills(dest_dirs: &[PathBuf], skills: &[&BuiltinSkill]) -> Vec<DoctorEntry> {
    let mut entries = Vec::new();
    for root in dest_dirs {
        for skill in skills {
            let file_path = root.join(skill.name).join("SKILL.md");
            let status = match fs::read_to_string(&file_path) {
                Ok(existing) if existing == skill.content => DoctorStatus::Clean,
                Ok(_) => DoctorStatus::Outdated,
                Err(_) => DoctorStatus::Missing,
            };
            entries.push(DoctorEntry {
                target: root.display().to_string(),
                skill: skill.name.to_string(),
                path: file_path.display().to_string(),
                status,
            });
        }
    }
    entries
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
arks agent skills — built-in Agent Skills catalog and offline installer

USAGE:
    arks agent skills <COMMAND> [OPTIONS]

COMMANDS:
    list [--json]                 List all built-in Agent Skills (v1 + v2 common)
    show <name>                   Print canonical SKILL.md to stdout
    install [OPTIONS]             Install built-in skills offline into agent directories
    doctor [OPTIONS]              Verify installed skills against compiled-in canonical bytes

INSTALL / DOCTOR OPTIONS:
    --agent <target>              auto (default), agents, claude, cursor, codex, copilot, gemini, windsurf, all
    --scope <project|user>        project (default, CWD) or user ($HOME)
    --skill <name>                Install specific skill (repeatable; default: all)
    --dir <path>                  Explicit destination directory override
    --dry-run                     Show planned writes without modifying disk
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
    let as_json = args.iter().any(|a| a == "--json");
    if as_json {
        match serde_json::to_string_pretty(BUILTIN_SKILLS) {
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
        for s in BUILTIN_SKILLS {
            println!("{:<20} [{}]  {}", s.name, s.lines, s.description);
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
    let mut target = AgentTarget::Auto;
    let mut scope = InstallScope::Project;
    let mut explicit_dir: Option<PathBuf> = None;
    let mut selected_names: Vec<String> = Vec::new();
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
            "--agent" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    eprintln!("arks agent skills: --agent requires a value");
                    return ExitCode::from(2);
                };
                match AgentTarget::parse(val) {
                    Some(t) => target = t,
                    None => {
                        eprintln!("arks agent skills: unknown --agent `{val}`");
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
        BUILTIN_SKILLS.iter().collect()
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

    let cwd = match std::env::current_dir() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("arks agent skills: cannot read current directory: {e}");
            return ExitCode::from(1);
        }
    };
    let home = user_home_dir();
    let dest_dirs = match explicit_dir {
        Some(dir) => vec![dir],
        None => match resolve_target_dirs(target, scope, &cwd, home.as_deref()) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("arks agent skills: {e}");
                return ExitCode::from(1);
            }
        },
    };

    if is_doctor {
        let report = doctor_skills(&dest_dirs, &skills);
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
        let all_clean = report.iter().all(|e| e.status == DoctorStatus::Clean);
        return if all_clean {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    match install_skills(&dest_dirs, &skills, dry_run, force) {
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
        assert_eq!(BUILTIN_SKILLS.len(), 4);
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
                s.content.starts_with("---\n"),
                "{} missing YAML frontmatter",
                s.name
            );
            assert!(s.content.contains(&format!("name: {}", s.name)));
            assert!(
                s.content.lines().count() < 500,
                "{} exceeds 500 lines",
                s.name
            );
            assert!(!contains_hangul(s.content), "{} contains Hangul", s.name);
            assert!(
                !s.content.to_ascii_lowercase().contains("billing"),
                "{} must stay vendor-neutral and free of billing copy",
                s.name
            );
        }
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
    fn offline_install_dry_run_force_and_doctor_work_across_targets() {
        let tmp = tempdir().unwrap();
        let proj = tmp.path().join("repo");
        fs::create_dir_all(proj.join(".cursor")).unwrap();
        fs::create_dir_all(proj.join(".claude")).unwrap();

        let auto_dirs =
            resolve_target_dirs(AgentTarget::Auto, InstallScope::Project, &proj, None).unwrap();
        assert_eq!(auto_dirs.len(), 2);

        let all_skills: Vec<&BuiltinSkill> = BUILTIN_SKILLS.iter().collect();
        let dry = install_skills(&auto_dirs, &all_skills, true, false).unwrap();
        assert!(dry.iter().all(|o| matches!(o, InstallOutcome::DryRun(_))));
        assert!(
            !proj
                .join(".cursor/skills/arks-stacked-pr/SKILL.md")
                .exists()
        );

        let installed = install_skills(&auto_dirs, &all_skills, false, false).unwrap();
        assert!(
            installed
                .iter()
                .all(|o| matches!(o, InstallOutcome::Written(_)))
        );

        let clean_report = doctor_skills(&auto_dirs, &all_skills);
        assert!(clean_report.iter().all(|e| e.status == DoctorStatus::Clean));

        let edited = proj.join(".cursor/skills/arks-stacked-pr/SKILL.md");
        fs::write(&edited, "custom local edit").unwrap();
        let skipped = install_skills(
            &[proj.join(".cursor/skills")],
            &[&BUILTIN_SKILLS[0]],
            false,
            false,
        )
        .unwrap();
        assert!(matches!(skipped[0], InstallOutcome::SkippedModified(_)));
        let outdated = doctor_skills(&[proj.join(".cursor/skills")], &[&BUILTIN_SKILLS[0]]);
        assert_eq!(outdated[0].status, DoctorStatus::Outdated);

        let forced = install_skills(
            &[proj.join(".cursor/skills")],
            &[&BUILTIN_SKILLS[0]],
            false,
            true,
        )
        .unwrap();
        assert!(matches!(forced[0], InstallOutcome::Written(_)));
        let restored = doctor_skills(&[proj.join(".cursor/skills")], &[&BUILTIN_SKILLS[0]]);
        assert_eq!(restored[0].status, DoctorStatus::Clean);
    }
}
