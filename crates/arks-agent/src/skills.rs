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

use arks_config::RepoPolicy;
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
        name: "stacked-pr",
        description: "Decompose multi-layer work into small stacked PRs with --base chaining, Depends on #N, restacking, and v2 ChangeUid bookmarks / arks lane.",
        lines: "v1,v2",
        content: SKILL_STACKED_PR,
    },
    BuiltinSkill {
        name: "parallel-lane",
        description: "Coordinate concurrent AI agent sessions, avoid hot-file collisions, auto-stack overlapping work, and isolate same-checkout edits with v2 arks lane.",
        lines: "v1,v2",
        content: SKILL_PARALLEL_LANE,
    },
    BuiltinSkill {
        name: "change-id",
        description: "Attach and preserve stable Arks-Change-Id commit trailers across amend, rebase, and restacking.",
        lines: "v1,v2",
        content: SKILL_CHANGE_ID,
    },
    BuiltinSkill {
        name: "merge-order",
        description: "Compute conflict-free merge order across stacked PRs and cleanly restack downstream branches.",
        lines: "v1,v2",
        content: SKILL_MERGE_ORDER,
    },
    BuiltinSkill {
        name: "kinetic-flow",
        description: "Opt-in v2 Kinetic daily workflow: Smartlog (sl), virtual lanes (arks lane), bookmarks, draft, amend, absorb, non-blocking conflicts, undo, and history notes.",
        lines: "v2",
        content: SKILL_KINETIC_FLOW,
    },
    BuiltinSkill {
        name: "kinetic-workspaces",
        description: "Isolate concurrent v2 agents with single-path arks lane, Tier 1A in-memory workspaces, Tier 1B CoW --share-cache profiles, unified worktrees, and arks leases.",
        lines: "v2",
        content: SKILL_KINETIC_WORKSPACES,
    },
    BuiltinSkill {
        name: "kinetic-swarm",
        description: "Orchestrate v2 speculative sandboxes, SHA-256 attestations, atomic swarm integrate, revsets, and headless cloud commits.",
        lines: "v2",
        content: SKILL_KINETIC_SWARM,
    },
    BuiltinSkill {
        name: "kinetic-stack-push",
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
    Legacy,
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
/// 8 canonical built-in skills when `selected_skills` is empty so internal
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

/// Render a built-in skill, inserting the active `.arks/policy.toml` banner
/// immediately after YAML frontmatter when `policy` is `Some`.
pub fn render_skill_with_policy(skill: &BuiltinSkill, policy: Option<&RepoPolicy>) -> String {
    let Some(pol) = policy else {
        return skill.content.to_string();
    };
    let banner = pol.render_skill_banner(skill.name);
    if let Some(after_open) = skill.content.strip_prefix("---\n")
        && let Some(end_idx) = after_open.find("\n---\n")
    {
        let split_at = 4 + end_idx + 5;
        let mut out = String::with_capacity(skill.content.len() + banner.len() + 2);
        out.push_str(&skill.content[..split_at]);
        out.push('\n');
        out.push_str(&banner);
        out.push_str(&skill.content[split_at..]);
        return out;
    }
    if let Some(after_open) = skill.content.strip_prefix("---\r\n")
        && let Some(end_idx) = after_open.find("\r\n---\r\n")
    {
        let split_at = 5 + end_idx + 7;
        let mut out = String::with_capacity(skill.content.len() + banner.len() + 2);
        out.push_str(&skill.content[..split_at]);
        out.push('\n');
        out.push_str(&banner);
        out.push_str(&skill.content[split_at..]);
        return out;
    }
    format!("{banner}\n{}", skill.content)
}

/// Install selected built-in skills offline into a destination directory.
pub fn install_skills_offline(
    dest_dir: &Path,
    skills: &[&BuiltinSkill],
    dry_run: bool,
    force: bool,
) -> Result<Vec<InstallOutcome>, String> {
    install_skills_offline_with_policy(dest_dir, skills, dry_run, force, None)
}

/// Install selected built-in skills offline, rendering active `.arks/policy.toml` guidance when present.
pub fn install_skills_offline_with_policy(
    dest_dir: &Path,
    skills: &[&BuiltinSkill],
    dry_run: bool,
    force: bool,
    policy: Option<&RepoPolicy>,
) -> Result<Vec<InstallOutcome>, String> {
    let mut outcomes = Vec::new();
    for skill in skills {
        let rendered = render_skill_with_policy(skill, policy);
        let file_path = dest_dir.join(skill.name).join("SKILL.md");
        if let Ok(existing) = fs::read_to_string(&file_path) {
            if existing == rendered {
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
        fs::write(&file_path, rendered.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", file_path.display()))?;
        outcomes.push(InstallOutcome::Written(file_path));
    }
    Ok(outcomes)
}

/// Inspect installed skills against the compiled-in canonical bytes and flag
/// stale legacy `arks-<canonical>` directories.
pub fn doctor_skills(dest_dir: &Path, skills: &[&BuiltinSkill]) -> Vec<DoctorEntry> {
    doctor_skills_with_policy(dest_dir, skills, None)
}

/// Inspect installed skills against expected rendered bytes (including active `.arks/policy.toml` banner).
pub fn doctor_skills_with_policy(
    dest_dir: &Path,
    skills: &[&BuiltinSkill],
    policy: Option<&RepoPolicy>,
) -> Vec<DoctorEntry> {
    let target = dest_dir.display().to_string();
    let mut entries: Vec<DoctorEntry> = skills
        .iter()
        .map(|skill| {
            let expected = render_skill_with_policy(skill, policy);
            let file_path = dest_dir.join(skill.name).join("SKILL.md");
            let status = match fs::read_to_string(&file_path) {
                Ok(existing) if existing == expected => DoctorStatus::Clean,
                Ok(_) => DoctorStatus::Outdated,
                Err(_) => DoctorStatus::Missing,
            };
            DoctorEntry {
                target: target.clone(),
                skill: skill.name.to_string(),
                path: file_path.display().to_string(),
                status,
            }
        })
        .collect();

    for skill in skills {
        let legacy_name = format!("arks-{}", skill.name);
        let legacy_dir = dest_dir.join(&legacy_name);
        if legacy_dir.exists() {
            entries.push(DoctorEntry {
                target: target.clone(),
                skill: legacy_name,
                path: legacy_dir.display().to_string(),
                status: DoctorStatus::Legacy,
            });
        }
    }

    entries
}

/// Resolve a built-in skill by canonical name (`stacked-pr`), namespaced form
/// (`arks:stacked-pr`), or legacy `arks-` alias (`arks-stacked-pr`).
pub fn find_skill(name: &str) -> Option<&'static BuiltinSkill> {
    let canonical = name
        .strip_prefix("arks:")
        .or_else(|| name.strip_prefix("arks-"))
        .unwrap_or(name);
    BUILTIN_SKILLS.iter().find(|s| s.name == canonical)
}

fn resolve_selected_skills(
    selected_names: &[String],
    line: LineFilter,
) -> Result<(Vec<&'static BuiltinSkill>, Vec<String>), String> {
    if selected_names.is_empty() {
        return Ok((filter_skills_by_line(line), Vec::new()));
    }
    let mut skills: Vec<&'static BuiltinSkill> = Vec::new();
    let mut canonical_names = Vec::new();
    for name in selected_names {
        let skill = find_skill(name).ok_or_else(|| format!("unknown skill `{name}`"))?;
        if !skills.iter().any(|existing| existing.name == skill.name) {
            skills.push(skill);
            canonical_names.push(skill.name.to_string());
        }
    }
    Ok((skills, canonical_names))
}

fn format_doctor_line(entry: &DoctorEntry) -> String {
    let status = match entry.status {
        DoctorStatus::Clean => "clean",
        DoctorStatus::Missing => "missing",
        DoctorStatus::Outdated => "outdated",
        DoctorStatus::Legacy => "legacy",
    };
    match entry.status {
        DoctorStatus::Legacy => format!(
            "{status:<10} {:<20} {} (deprecated; remove legacy dir and run `arks agent skills install`)",
            entry.skill, entry.path
        ),
        _ => format!("{status:<10} {:<20} {}", entry.skill, entry.path),
    }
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
    --no-policy                   Ignore .arks/policy.toml when rendering skills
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
    let mut no_policy = false;
    let mut skill_name: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--no-policy" => no_policy = true,
            "-h" | "--help" => {
                print_skills_help();
                return ExitCode::SUCCESS;
            }
            other if other.starts_with('-') => {
                eprintln!("arks agent skills show: unknown option `{other}`");
                return ExitCode::from(2);
            }
            other if skill_name.is_none() => skill_name = Some(other),
            other => {
                eprintln!("arks agent skills show: unexpected argument `{other}`");
                return ExitCode::from(2);
            }
        }
    }
    let Some(name) = skill_name else {
        eprintln!("arks agent skills show: missing <name>");
        return ExitCode::from(2);
    };
    let policy = if no_policy {
        None
    } else if let Ok(cwd) = std::env::current_dir() {
        match RepoPolicy::discover(&cwd) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("arks agent skills show: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };
    match find_skill(name) {
        Some(skill) => {
            print!("{}", render_skill_with_policy(skill, policy.as_ref()));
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
    let mut no_policy = false;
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
            "--no-policy" => no_policy = true,
            "--json" => as_json = true,
            other => {
                eprintln!("arks agent skills: unknown option `{other}`");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let (skills, canonical_selected) = match resolve_selected_skills(&selected_names, line) {
        Ok(resolved) => resolved,
        Err(err) => {
            eprintln!("arks agent skills: {err}");
            return ExitCode::from(2);
        }
    };

    if !is_doctor && let Some(agent_name) = agent.as_deref() {
        let argv = build_npx_install_args(scope, Some(agent_name), &canonical_selected);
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

    let policy = if !no_policy && scope == InstallScope::Project {
        match RepoPolicy::discover(&cwd) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("arks agent skills: {e}");
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };

    if is_doctor {
        let report = doctor_skills_with_policy(&dest_dir, &skills, policy.as_ref());
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_else(|_| "[]".to_string())
            );
        } else {
            for e in &report {
                println!("{}", format_doctor_line(e));
            }
        }
        return if report.iter().all(|e| e.status == DoctorStatus::Clean) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        };
    }

    match install_skills_offline_with_policy(&dest_dir, &skills, dry_run, force, policy.as_ref()) {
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
    use std::collections::BTreeMap;

    use super::*;
    use crate::cev::contains_hangul;
    use tempfile::tempdir;

    #[derive(Debug, Default)]
    struct YamlFrontmatter {
        scalars: BTreeMap<String, String>,
        nested: BTreeMap<String, BTreeMap<String, String>>,
    }

    fn count_leading_spaces(line: &str) -> Result<usize, String> {
        let mut spaces = 0usize;
        for ch in line.chars() {
            match ch {
                ' ' => spaces += 1,
                '\t' => return Err("YAML indentation must not use tabs".to_string()),
                _ => break,
            }
        }
        Ok(spaces)
    }

    fn strip_yaml_unquoted_comment(raw: &str) -> &str {
        let bytes = raw.as_bytes();
        for (idx, &b) in bytes.iter().enumerate() {
            if b == b'#' && (idx == 0 || bytes[idx - 1] == b' ' || bytes[idx - 1] == b'\t') {
                return raw[..idx].trim_end();
            }
        }
        raw.trim_end()
    }

    fn ensure_trailing_comment_or_empty(rest: &str) -> Result<(), String> {
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            Ok(())
        } else {
            Err(format!(
                "unexpected trailing tokens after quoted scalar: `{trimmed}`"
            ))
        }
    }

    fn parse_double_quoted_scalar(
        lines: &[&str],
        idx: &mut usize,
        initial: &str,
    ) -> Result<String, String> {
        let mut out = String::new();
        let mut current = initial
            .strip_prefix('"')
            .ok_or_else(|| "expected opening double quote".to_string())?;

        loop {
            let mut chars = current.char_indices();
            while let Some((pos, ch)) = chars.next() {
                match ch {
                    '"' => {
                        ensure_trailing_comment_or_empty(&current[pos + 1..])?;
                        return Ok(out);
                    }
                    '\\' => {
                        let Some((_, esc)) = chars.next() else {
                            break;
                        };
                        match esc {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            '/' => out.push('/'),
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            '0' => out.push('\0'),
                            ' ' => out.push(' '),
                            other => return Err(format!("unsupported YAML escape `\\{other}`")),
                        }
                    }
                    other => out.push(other),
                }
            }

            *idx += 1;
            let next_line = lines
                .get(*idx)
                .ok_or_else(|| "unterminated double-quoted YAML string".to_string())?;
            if !out.ends_with('\n') && !current.ends_with('\\') {
                out.push(' ');
            }
            current = next_line.trim_start_matches(' ');
        }
    }

    fn parse_single_quoted_scalar(
        lines: &[&str],
        idx: &mut usize,
        initial: &str,
    ) -> Result<String, String> {
        let mut out = String::new();
        let mut current = initial
            .strip_prefix('\'')
            .ok_or_else(|| "expected opening single quote".to_string())?;

        loop {
            let mut chars = current.char_indices().peekable();
            while let Some((pos, ch)) = chars.next() {
                if ch == '\'' {
                    if let Some(&(_, '\'')) = chars.peek() {
                        chars.next();
                        out.push('\'');
                    } else {
                        ensure_trailing_comment_or_empty(&current[pos + 1..])?;
                        return Ok(out);
                    }
                } else {
                    out.push(ch);
                }
            }

            *idx += 1;
            let next_line = lines
                .get(*idx)
                .ok_or_else(|| "unterminated single-quoted YAML string".to_string())?;
            out.push(' ');
            current = next_line.trim_start_matches(' ');
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum BlockChomp {
        Clip,
        Strip,
        Keep,
    }

    fn parse_block_scalar(
        lines: &[&str],
        idx: &mut usize,
        parent_indent: usize,
        header: &str,
    ) -> Result<String, String> {
        let mut chars = header.chars();
        let style = chars
            .next()
            .ok_or_else(|| "empty block scalar header".to_string())?;
        let folded = match style {
            '>' => true,
            '|' => false,
            _ => return Err(format!("invalid block scalar indicator `{header}`")),
        };

        let mut chomp = BlockChomp::Clip;
        let mut explicit_indent: Option<usize> = None;
        let rest_header: String = chars.collect();
        let header_tokens = strip_yaml_unquoted_comment(&rest_header).trim();
        for ch in header_tokens.chars() {
            match ch {
                '-' if chomp == BlockChomp::Clip => chomp = BlockChomp::Strip,
                '+' if chomp == BlockChomp::Clip => chomp = BlockChomp::Keep,
                '1'..='9' if explicit_indent.is_none() => {
                    explicit_indent = Some((ch as u8 - b'0') as usize);
                }
                _ => {
                    return Err(format!(
                        "invalid block scalar header modifiers `{header_tokens}`"
                    ));
                }
            }
        }

        let mut raw_lines: Vec<&str> = Vec::new();
        while *idx + 1 < lines.len() {
            let next = lines[*idx + 1];
            if next.trim().is_empty() {
                *idx += 1;
                raw_lines.push("");
                continue;
            }
            let next_indent = count_leading_spaces(next)?;
            if next_indent <= parent_indent {
                break;
            }
            *idx += 1;
            raw_lines.push(next);
        }

        let content_indent = match explicit_indent {
            Some(offset) => parent_indent + offset,
            None => raw_lines
                .iter()
                .find(|l| !l.is_empty())
                .map(|l| count_leading_spaces(l))
                .transpose()?
                .unwrap_or(parent_indent + 1),
        };

        let mut stripped: Vec<&str> = Vec::with_capacity(raw_lines.len());
        for line in raw_lines {
            if line.is_empty() {
                stripped.push("");
            } else {
                let indent = count_leading_spaces(line)?;
                if indent < content_indent {
                    return Err(format!(
                        "block scalar line indented less than {content_indent} spaces: `{line}`"
                    ));
                }
                stripped.push(&line[content_indent..]);
            }
        }

        let trailing_empty_count = stripped.iter().rev().take_while(|l| l.is_empty()).count();
        let body_len = stripped.len() - trailing_empty_count;
        let body = &stripped[..body_len];

        let mut out = String::new();
        if folded {
            let mut prev_normal = false;
            let mut pending_blanks = 0usize;
            for line in body {
                if line.is_empty() {
                    pending_blanks += 1;
                    continue;
                }
                let more_indented = line.starts_with(' ');
                if !out.is_empty() {
                    if pending_blanks > 0 {
                        for _ in 0..pending_blanks {
                            out.push('\n');
                        }
                        if more_indented {
                            out.push('\n');
                        }
                    } else if prev_normal && !more_indented {
                        out.push(' ');
                    } else {
                        out.push('\n');
                    }
                }
                pending_blanks = 0;
                out.push_str(line);
                prev_normal = !more_indented;
            }
        } else {
            out = body.join("\n");
        }

        match chomp {
            BlockChomp::Strip => {}
            BlockChomp::Clip => {
                if !out.is_empty() {
                    out.push('\n');
                }
            }
            BlockChomp::Keep => {
                if !out.is_empty() {
                    out.push('\n');
                }
                for _ in 0..trailing_empty_count {
                    out.push('\n');
                }
            }
        }

        Ok(out)
    }

    fn split_yaml_key_val(trimmed: &str) -> Option<(&str, &str)> {
        let (key, rest) = trimmed.split_once(':')?;
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
            Some((key, rest))
        } else {
            None
        }
    }

    fn parse_scalar_value(
        lines: &[&str],
        idx: &mut usize,
        key_indent: usize,
        after_colon: &str,
    ) -> Result<String, String> {
        let trimmed = after_colon.trim_start_matches([' ', '\t']);
        if trimmed.starts_with('"') {
            parse_double_quoted_scalar(lines, idx, trimmed)
        } else if trimmed.starts_with('\'') {
            parse_single_quoted_scalar(lines, idx, trimmed)
        } else if trimmed.starts_with('>') || trimmed.starts_with('|') {
            parse_block_scalar(lines, idx, key_indent, trimmed)
        } else {
            let mut value = strip_yaml_unquoted_comment(trimmed).to_string();
            while *idx + 1 < lines.len() {
                let next = lines[*idx + 1];
                if next.trim().is_empty() || next.trim_start().starts_with('#') {
                    break;
                }
                let next_indent = count_leading_spaces(next)?;
                if next_indent <= key_indent {
                    break;
                }
                let next_trimmed = next.trim_start();
                if next_trimmed.starts_with("- ") || split_yaml_key_val(next_trimmed).is_some() {
                    break;
                }
                *idx += 1;
                let part = strip_yaml_unquoted_comment(next_trimmed);
                if !part.is_empty() {
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(part);
                }
            }
            Ok(value)
        }
    }

    fn parse_yaml_frontmatter(doc: &str) -> Result<YamlFrontmatter, String> {
        let normalized = doc.replace("\r\n", "\n");
        let all_lines: Vec<&str> = normalized.split('\n').collect();
        if all_lines.first().map(|l| l.trim_end()) != Some("---") {
            return Err("missing opening `---` YAML frontmatter fence".to_string());
        }
        let end_idx = all_lines
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, l)| matches!(l.trim_end(), "---" | "..."))
            .map(|(i, _)| i)
            .ok_or_else(|| "missing closing `---` YAML frontmatter fence".to_string())?;

        let fm_lines = &all_lines[1..end_idx];
        let mut result = YamlFrontmatter::default();
        let mut idx = 0usize;

        while idx < fm_lines.len() {
            let line = fm_lines[idx];
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                idx += 1;
                continue;
            }
            let indent = count_leading_spaces(line)?;
            if indent != 0 {
                return Err(format!("unexpected indentation at top level: `{line}`"));
            }
            let (key, rest) = split_yaml_key_val(line)
                .ok_or_else(|| format!("invalid top-level YAML entry: `{line}`"))?;
            let after_colon = rest.trim_start_matches([' ', '\t']);

            if after_colon.is_empty() || after_colon.starts_with('#') {
                let mut child_map = BTreeMap::new();
                let mut child_indent: Option<usize> = None;
                while idx + 1 < fm_lines.len() {
                    let next = fm_lines[idx + 1];
                    if next.trim().is_empty() || next.trim_start().starts_with('#') {
                        idx += 1;
                        continue;
                    }
                    let next_indent = count_leading_spaces(next)?;
                    if next_indent == 0 {
                        break;
                    }
                    if let Some(expected) = child_indent {
                        if next_indent != expected {
                            return Err(format!(
                                "inconsistent nested indentation under `{key}`: `{next}`"
                            ));
                        }
                    } else {
                        child_indent = Some(next_indent);
                    }
                    idx += 1;
                    let (ckey, crest) = split_yaml_key_val(next.trim_start()).ok_or_else(|| {
                        format!("invalid nested YAML entry under `{key}`: `{next}`")
                    })?;
                    let cval = parse_scalar_value(fm_lines, &mut idx, next_indent, crest)?;
                    child_map.insert(ckey.to_string(), cval);
                }
                if child_map.is_empty() {
                    result.scalars.insert(key.to_string(), String::new());
                } else {
                    result.nested.insert(key.to_string(), child_map);
                }
            } else {
                let val = parse_scalar_value(fm_lines, &mut idx, indent, rest)?;
                result.scalars.insert(key.to_string(), val);
            }
            idx += 1;
        }

        Ok(result)
    }

    #[test]
    fn yaml_frontmatter_parser_strips_unquoted_hash_comments_and_handles_block_scalars() {
        let unquoted_comment = "---\nname: stacked-pr\ndescription: foo #bar\n---\n";
        let parsed = parse_yaml_frontmatter(unquoted_comment).unwrap();
        assert_eq!(parsed.scalars.get("description").unwrap(), "foo");

        let unquoted_pr_token =
            "---\nname: stacked-pr\ndescription: Declare Depends on #PR links cleanly\n---\n";
        let parsed_unquoted_pr = parse_yaml_frontmatter(unquoted_pr_token).unwrap();
        assert_eq!(
            parsed_unquoted_pr.scalars.get("description").unwrap(),
            "Declare Depends on"
        );
        assert!(
            !parsed_unquoted_pr
                .scalars
                .get("description")
                .unwrap()
                .contains("#PR")
        );

        let quoted_and_blocks = "\
---
name: \"merge-order\" # inline comment
description: \"Analyze Depends on #N and #PR safely\"
summary: 'Keep ''#N'' inside single quotes'
folded_strip: >- # header comment
  Line one with #PR
  and line two
folded_clip: >
  Paragraph A
literal_strip: |-
  First #PR
  Second #N
literal_clip: |
  Alpha
  Beta
metadata:
  author: modootoday # comment
  arks-lines: \"v1,v2\"
---
# Body
";
        let fm = parse_yaml_frontmatter(quoted_and_blocks).unwrap();
        assert_eq!(fm.scalars.get("name").unwrap(), "merge-order");
        assert_eq!(
            fm.scalars.get("description").unwrap(),
            "Analyze Depends on #N and #PR safely"
        );
        assert_eq!(
            fm.scalars.get("summary").unwrap(),
            "Keep '#N' inside single quotes"
        );
        assert_eq!(
            fm.scalars.get("folded_strip").unwrap(),
            "Line one with #PR and line two"
        );
        assert_eq!(fm.scalars.get("folded_clip").unwrap(), "Paragraph A\n");
        assert_eq!(
            fm.scalars.get("literal_strip").unwrap(),
            "First #PR\nSecond #N"
        );
        assert_eq!(fm.scalars.get("literal_clip").unwrap(), "Alpha\nBeta\n");
        let meta = fm.nested.get("metadata").unwrap();
        assert_eq!(meta.get("author").unwrap(), "modootoday");
        assert_eq!(meta.get("arks-lines").unwrap(), "v1,v2");
    }

    #[test]
    fn embedded_skills_satisfy_agentskills_spec_and_english_only() {
        assert_eq!(BUILTIN_SKILLS.len(), 8);
        for s in BUILTIN_SKILLS {
            assert!(!s.name.is_empty() && s.name.len() <= 64);
            assert!(!s.name.starts_with("arks-"), "{} must be stripped", s.name);
            assert!(
                s.name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            );
            assert!(!s.name.starts_with('-') && !s.name.ends_with('-') && !s.name.contains("--"));
            assert!(!s.description.is_empty() && s.description.len() <= 1024);

            let fm = parse_yaml_frontmatter(s.content)
                .unwrap_or_else(|e| panic!("{} failed YAML frontmatter parse: {e}", s.name));
            assert_eq!(
                fm.scalars.get("name").map(String::as_str),
                Some(s.name),
                "{} frontmatter name mismatch",
                s.name
            );
            let parsed_desc = fm
                .scalars
                .get("description")
                .unwrap_or_else(|| panic!("{} missing description in frontmatter", s.name));
            assert!(
                !parsed_desc.is_empty() && parsed_desc.len() <= 1024,
                "{} parsed description invalid length: {}",
                s.name,
                parsed_desc.len()
            );
            if s.name == "stacked-pr" {
                assert!(
                    parsed_desc.contains("#PR"),
                    "stacked-pr description truncated `#PR`: `{parsed_desc}`"
                );
            }
            if s.name == "merge-order" {
                assert!(
                    parsed_desc.contains("#N"),
                    "merge-order description truncated `#N`: `{parsed_desc}`"
                );
            }
            let meta = fm
                .nested
                .get("metadata")
                .unwrap_or_else(|| panic!("{} missing metadata mapping", s.name));
            assert_eq!(
                meta.get("arks-lines").map(String::as_str),
                Some(s.lines),
                "{} metadata.arks-lines mismatch",
                s.name
            );

            assert!(
                s.content.lines().count() < 500,
                "{} exceeds 500 lines",
                s.name
            );
            assert!(!contains_hangul(s.content), "{} contains Hangul", s.name);
            assert!(!s.content.to_ascii_lowercase().contains("billing"));
            assert!(
                !s.content.contains("C:\\Users\\")
                    && !s.content.contains("/Users/")
                    && !s.content.contains("/home/"),
                "{} contains local user path",
                s.name
            );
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
        assert!(v1_dir.join("stacked-pr/SKILL.md").is_file());
        assert!(!v1_dir.join("kinetic-flow/SKILL.md").exists());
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
        for legacy_hook_file in [
            "hooks.json",
            "hooks/hooks.json",
            "hooks/gemini-hooks.json",
            "scripts/arks-gap-hook.mjs",
        ] {
            assert!(
                !root.join(legacy_hook_file).exists(),
                "default plugin distribution must not bundle legacy hook file {legacy_hook_file}"
            );
        }

        let manifest_paths = [
            "plugin.json",
            "mcp.json",
            "mcp_config.json",
            "gemini-extension.json",
            ".claude-plugin/plugin.json",
            ".claude-plugin/marketplace.json",
            "contrib/runtime-hooks/package.json",
            "contrib/runtime-hooks/antigravity/hooks.json",
            "contrib/runtime-hooks/claude-code/hooks.json",
            "contrib/runtime-hooks/gemini-cli/hooks.json",
        ];

        let mut parsed: BTreeMap<&str, serde_json::Value> = BTreeMap::new();
        for rel in manifest_paths {
            let full = root.join(rel);
            let raw = fs::read_to_string(&full)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", full.display()));
            assert!(!contains_hangul(&raw), "{rel} must not contain Hangul");
            let val: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON in {rel}: {e}"));
            parsed.insert(rel, val);
        }

        let root_plugin = &parsed["plugin.json"];
        let mcp = &parsed["mcp.json"];
        let mcp_config = &parsed["mcp_config.json"];
        let gemini = &parsed["gemini-extension.json"];
        let claude_plugin = &parsed[".claude-plugin/plugin.json"];
        let market = &parsed[".claude-plugin/marketplace.json"];
        let agy_hooks = &parsed["contrib/runtime-hooks/antigravity/hooks.json"];
        let claude_hooks = &parsed["contrib/runtime-hooks/claude-code/hooks.json"];
        let gemini_hooks = &parsed["contrib/runtime-hooks/gemini-cli/hooks.json"];

        assert_eq!(root_plugin["name"], "arks");
        assert_eq!(root_plugin["logo"], "assets/logo.svg");
        assert_eq!(claude_plugin["name"], "arks");
        assert_eq!(claude_plugin["skills"], "./skills");
        assert!(
            claude_plugin.get("hooks").is_none(),
            ".claude-plugin/plugin.json must remain hook-free in default distribution"
        );
        assert_eq!(gemini["name"], "arks");

        let version = root_plugin["version"]
            .as_str()
            .expect("plugin.json version");
        assert_eq!(version, "2.2.1", "plugin.json must be bumped to 2.2.1");
        assert_eq!(claude_plugin["version"].as_str(), Some("2.2.1"));
        assert_eq!(gemini["version"].as_str(), Some("2.2.1"));

        assert_eq!(market["name"], "modootoday-arks");
        assert_eq!(market["metadata"]["version"].as_str(), Some("2.2.1"));
        assert_eq!(market["plugins"][0]["name"], "arks");
        assert_eq!(market["plugins"][0]["source"], "./");
        assert_eq!(market["plugins"][0]["strict"], true);
        assert_eq!(market["plugins"][0]["version"].as_str(), Some("2.2.1"));

        let prompts = root_plugin["suggestedPrompts"]
            .as_array()
            .expect("plugin.json suggestedPrompts");
        assert!(!prompts.is_empty());
        let joined_prompts = prompts
            .iter()
            .filter_map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined_prompts.contains("arks lane"));
        assert!(joined_prompts.contains("arks bookmark"));

        let expected_args = serde_json::json!(["mcp", "serve", "--stdio", "--read-only"]);
        assert_eq!(mcp["mcpServers"]["arks"]["type"], "stdio");
        for (name, doc) in [
            ("mcp.json", mcp),
            ("mcp_config.json", mcp_config),
            (".claude-plugin/plugin.json", claude_plugin),
            ("gemini-extension.json", gemini),
        ] {
            assert_eq!(
                doc["mcpServers"]["arks"]["command"], "arks",
                "{name} mcpServers.arks.command mismatch"
            );
            assert_eq!(
                doc["mcpServers"]["arks"]["args"], expected_args,
                "{name} mcpServers.arks.args mismatch"
            );
        }

        assert!(
            agy_hooks["arks-gap-tracker"]["PreToolUse"][0]["matcher"] == "run_command"
                && agy_hooks["arks-gap-tracker"]["PostToolUse"][0]["matcher"] == "run_command"
                && agy_hooks
                    .to_string()
                    .contains("./scripts/arks-gap-hook.mjs"),
            "antigravity/hooks.json must wire PreToolUse/PostToolUse for run_command"
        );
        assert!(
            claude_hooks["hooks"]["PreToolUse"][0]["matcher"] == "Bash"
                && claude_hooks["hooks"]["PostToolUse"][0]["matcher"] == "Bash"
                && claude_hooks
                    .to_string()
                    .contains("${CLAUDE_PLUGIN_ROOT}/scripts/arks-gap-hook.mjs"),
            "claude-code/hooks.json must wire Bash with ${{CLAUDE_PLUGIN_ROOT}}"
        );
        assert!(
            gemini_hooks["hooks"].get("PreToolUse").is_none()
                && gemini_hooks["hooks"].get("PostToolUse").is_none(),
            "gemini-cli/hooks.json must NOT use Claude event names PreToolUse/PostToolUse"
        );
        assert!(
            gemini_hooks["hooks"]["BeforeTool"][0]["matcher"] == "run_shell_command"
                && gemini_hooks["hooks"]["AfterTool"][0]["matcher"] == "run_shell_command"
                && gemini_hooks
                    .to_string()
                    .contains("./scripts/arks-gap-hook.mjs")
                && !gemini_hooks.to_string().contains("GEMINI_EXTENSION_PATH"),
            "gemini-cli/hooks.json must wire BeforeTool/AfterTool with run_shell_command and ./scripts/arks-gap-hook.mjs"
        );
        for event in ["BeforeTool", "AfterTool"] {
            let timeout_ms = gemini_hooks["hooks"][event][0]["hooks"][0]["timeout"]
                .as_u64()
                .expect("gemini-cli hook timeout must be a positive integer (ms)");
            assert!(
                timeout_ms >= 1000,
                "gemini-cli/hooks.json `{event}` timeout must be in milliseconds (>= 1000), got {timeout_ms}"
            );
        }

        for rel in [
            "assets/logo.svg",
            "rules/AGENTS.md",
            "agents/arks-kinetic-operator.md",
            "contrib/runtime-hooks/README.md",
            "contrib/runtime-hooks/scripts/arks-gap-hook.mjs",
        ] {
            let full = root.join(rel);
            assert!(full.is_file(), "missing bundle path {rel}");
            let content =
                fs::read_to_string(&full).unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
            assert!(!contains_hangul(&content), "{rel} must not contain Hangul");
            assert!(
                !content.contains("C:\\Users\\")
                    && !content.contains("/Users/")
                    && !content.contains("/home/"),
                "{rel} must not contain local user paths"
            );
        }

        let operator_raw = fs::read_to_string(root.join("agents/arks-kinetic-operator.md"))
            .expect("read agents/arks-kinetic-operator.md");
        let operator_fm = parse_yaml_frontmatter(&operator_raw)
            .expect("agents/arks-kinetic-operator.md frontmatter must parse");
        assert_eq!(
            operator_fm.scalars.get("name").map(String::as_str),
            Some("arks-kinetic-operator")
        );
        let operator_desc = operator_fm
            .scalars
            .get("description")
            .expect("arks-kinetic-operator missing description");
        assert!(!operator_desc.is_empty());
        assert_eq!(
            operator_fm.scalars.len(),
            2,
            "agents/arks-kinetic-operator.md must keep ONLY cross-CLI keys (name, description)"
        );
        assert!(
            operator_fm.nested.is_empty(),
            "agents/arks-kinetic-operator.md must not have nested AGY-only keys"
        );
        for forbidden_key in [
            "model",
            "subagent",
            "mainAgent",
            "commandExecutionPolicy",
            "tools",
        ] {
            assert!(
                !operator_fm.scalars.contains_key(forbidden_key),
                "agents/arks-kinetic-operator.md must not contain AGY-only key `{forbidden_key}`"
            );
        }
        assert!(
            operator_raw
                .lines()
                .any(|l| l.starts_with("description: \"") && l.ends_with('"')),
            "agents/arks-kinetic-operator.md description must be double-quoted"
        );
        for required_term in [
            "arks lane",
            "arks bookmark",
            "ARKS_LANE",
            "arks lease acquire",
            "--lane",
            "arks worktree",
            "--share-cache",
        ] {
            assert!(
                operator_raw.contains(required_term),
                "agents/arks-kinetic-operator.md missing `{required_term}`"
            );
        }

        for s in BUILTIN_SKILLS {
            let skill_path = root.join("skills").join(s.name).join("SKILL.md");
            assert!(
                skill_path.is_file(),
                "missing canonical skill file {}",
                skill_path.display()
            );
            let on_disk = fs::read_to_string(&skill_path).unwrap();
            assert_eq!(
                on_disk,
                s.content,
                "embedded skill `{}` out of sync with {}",
                s.name,
                skill_path.display()
            );
        }
    }

    #[test]
    fn find_skill_and_show_resolve_canonical_namespaced_and_legacy_aliases() {
        for s in BUILTIN_SKILLS {
            let by_canonical = find_skill(s.name).expect("canonical lookup");
            let by_namespace = find_skill(&format!("arks:{}", s.name)).expect("arks: lookup");
            let by_legacy = find_skill(&format!("arks-{}", s.name)).expect("arks- lookup");
            assert_eq!(by_canonical.name, s.name);
            assert_eq!(by_namespace.name, s.name);
            assert_eq!(by_legacy.name, s.name);
            assert_eq!(by_canonical.content, by_namespace.content);
            assert_eq!(by_canonical.content, by_legacy.content);
        }

        assert!(find_skill("unknown").is_none());
        assert!(find_skill("arks:unknown").is_none());
        assert!(find_skill("arks-unknown").is_none());
        assert!(find_skill("arks:").is_none());
        assert!(find_skill("arks-").is_none());
        assert!(find_skill("").is_none());

        assert_eq!(
            cmd_skills(&["show".into(), "stacked-pr".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_skills(&["show".into(), "arks:stacked-pr".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_skills(&["show".into(), "arks-stacked-pr".into()]),
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_skills(&["show".into(), "arks:unknown".into()]),
            ExitCode::from(2)
        );
    }

    #[test]
    fn skill_flag_normalizes_aliases_to_canonical_names() {
        let (skills, canonical) = resolve_selected_skills(
            &[
                "arks:stacked-pr".to_string(),
                "arks-change-id".to_string(),
                "stacked-pr".to_string(),
            ],
            LineFilter::All,
        )
        .unwrap();
        assert_eq!(
            skills.iter().map(|s| s.name).collect::<Vec<_>>(),
            vec!["stacked-pr", "change-id"]
        );
        assert_eq!(canonical, vec!["stacked-pr", "change-id"]);

        let argv = build_npx_install_args(InstallScope::Project, Some("cursor"), &canonical);
        assert_eq!(
            argv,
            vec![
                "--yes",
                "skills",
                "add",
                "modootoday/arks",
                "-y",
                "-a",
                "cursor",
                "--skill",
                "stacked-pr",
                "--skill",
                "change-id",
            ]
        );

        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("alias-install");
        assert_eq!(
            cmd_skills(&[
                "install".into(),
                "--skill".into(),
                "arks:stacked-pr".into(),
                "--skill".into(),
                "arks-change-id".into(),
                "--dir".into(),
                dest.display().to_string(),
            ]),
            ExitCode::SUCCESS
        );
        assert!(dest.join("stacked-pr/SKILL.md").is_file());
        assert!(dest.join("change-id/SKILL.md").is_file());
        assert!(!dest.join("arks-stacked-pr").exists());
        assert!(!dest.join("arks-change-id").exists());
    }

    #[test]
    fn doctor_detects_legacy_arks_prefixed_directories_and_exits_nonzero() {
        let tmp = tempdir().unwrap();
        let dest = tmp.path().join("doctor-legacy");
        let all_skills: Vec<&BuiltinSkill> = BUILTIN_SKILLS.iter().collect();
        install_skills_offline(&dest, &all_skills, false, false).unwrap();

        let legacy_dir = dest.join("arks-stacked-pr");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(legacy_dir.join("SKILL.md"), "legacy").unwrap();

        let report = doctor_skills(&dest, &all_skills);
        assert_eq!(report.len(), 9);
        assert!(report[..8].iter().all(|e| e.status == DoctorStatus::Clean));
        let legacy_entry = &report[8];
        assert_eq!(legacy_entry.skill, "arks-stacked-pr");
        assert_eq!(legacy_entry.path, legacy_dir.display().to_string());
        assert_eq!(legacy_entry.status, DoctorStatus::Legacy);

        let json = serde_json::to_value(legacy_entry).unwrap();
        assert_eq!(json["status"], "legacy");

        let line = format_doctor_line(legacy_entry);
        assert!(line.starts_with("legacy     arks-stacked-pr"));
        assert!(
            line.contains("(deprecated; remove legacy dir and run `arks agent skills install`)")
        );

        assert_eq!(
            cmd_skills(&["doctor".into(), "--dir".into(), dest.display().to_string(),]),
            ExitCode::from(1)
        );
    }

    #[test]
    fn builds_npx_skills_add_command_without_hardcoded_ide_paths() {
        let argv = build_npx_install_args(
            InstallScope::User,
            Some("cursor"),
            &["stacked-pr".to_string()],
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
                "stacked-pr"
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
                "stacked-pr",
                "--skill",
                "parallel-lane",
                "--skill",
                "change-id",
                "--skill",
                "merge-order",
                "--skill",
                "kinetic-flow",
                "--skill",
                "kinetic-workspaces",
                "--skill",
                "kinetic-swarm",
                "--skill",
                "kinetic-stack-push",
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
        assert!(!dest.join("stacked-pr/SKILL.md").exists());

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

        let edited = dest.join("stacked-pr/SKILL.md");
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
        assert!(!dest.join("change-id/SKILL.md").exists());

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
