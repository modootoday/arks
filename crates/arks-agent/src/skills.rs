//! Built-in Agent Skills catalog and installer (`arks agent skills`).
//!
//! Single canonical source: `<repo-root>/skills/<name>/SKILL.md` embedded at compile time
//! via `include_str!`. By default, `arks agent skills install` delegates to
//! `npx --yes skills add modootoday/arks` so `arks` avoids maintaining fragile per-IDE
//! dot-directory tables. Passing `--offline` or `--dir <path>` writes compiled-in bytes
//! directly to `.agents/skills` (or the specified path) with zero Node.js or network needed.
//!
//! Never spawns `git` or `gh`.
//!
//! Cite: [[sot:root/arks-built-in-agentic-skills]], [[adr:root/20261202120500]]

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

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

/// Canonical built-in skills shipped inside the single `arks` binary (v1 + v2 common).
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
];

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

fn npx_program() -> &'static str {
    if cfg!(windows) { "npx.cmd" } else { "npx" }
}

fn print_skills_help() {
    eprintln!(
        "\
arks agent skills — built-in Agent Skills catalog and installer

USAGE:
    arks agent skills <COMMAND> [OPTIONS]

COMMANDS:
    list [--json]                 List all built-in Agent Skills (v1 + v2 common)
    show <name>                   Print canonical SKILL.md to stdout
    install [OPTIONS]             Install skills via `npx skills add modootoday/arks` (or --offline)
    doctor [OPTIONS]              Verify installed skills in .agents/skills (or --dir)

OPTIONS:
    --agent <name>                Forward `-a <name>` to `npx skills add`
    --scope <project|user>        project (default) or user (`-g` / ~/.agents/skills)
    --skill <name>                Select specific skill (repeatable; default: all)
    --offline                     Skip npx and write compiled-in files to .agents/skills
    --dir <path>                  Write/check explicit directory directly (implies --offline)
    --dry-run                     Print planned command or writes without mutating disk
    --force                       Overwrite locally modified SKILL.md files (--offline)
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
    if args.iter().any(|a| a == "--json") {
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
    let mut agent: Option<String> = None;
    let mut scope = InstallScope::Project;
    let mut explicit_dir: Option<PathBuf> = None;
    let mut selected_names: Vec<String> = Vec::new();
    let mut offline = false;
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
                offline = true;
            }
            "-y" | "--yes" => {}
            "--offline" => offline = true,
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

    if !is_doctor && !offline {
        let argv = build_npx_install_args(scope, agent.as_deref(), &selected_names);
        if dry_run {
            println!("dry-run    {} {}", npx_program(), argv.join(" "));
            return ExitCode::SUCCESS;
        }
        return match Command::new(npx_program()).args(&argv).status() {
            Ok(status) if status.success() => ExitCode::SUCCESS,
            Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                eprintln!(
                    "arks agent skills install: `npx` not found on PATH.\n\
                     Re-run with `--offline` (writes to `.agents/skills`) or `--dir <path>`."
                );
                ExitCode::from(1)
            }
            Err(e) => {
                eprintln!("arks agent skills install: failed to run npx: {e}");
                ExitCode::from(1)
            }
        };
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
    use tempfile::tempdir;

    fn is_hangul_char(c: char) -> bool {
        matches!(
            c as u32,
            0xAC00..=0xD7A3
                | 0x1100..=0x11FF
                | 0x3130..=0x318F
                | 0xA960..=0xA97F
                | 0xD7B0..=0xD7FF
        )
    }

    fn contains_hangul(text: &str) -> bool {
        text.chars().any(is_hangul_char)
    }

    fn strip_unquoted_yaml_comment(val: &str) -> &str {
        let bytes = val.as_bytes();
        for i in 0..bytes.len() {
            if bytes[i] == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
                return val[..i].trim_end();
            }
        }
        val.trim_end()
    }

    fn parse_quoted_yaml_scalar(val: &str, quote: char) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = val.chars();
        let _opening = chars.next();
        while let Some(ch) = chars.next() {
            if quote == '"' && ch == '\\' {
                let nxt = chars
                    .next()
                    .ok_or_else(|| "unterminated escape in double-quoted scalar".to_string())?;
                match nxt {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => out.push(other),
                }
                continue;
            }
            if quote == '\'' && ch == '\'' {
                if chars.as_str().starts_with('\'') {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                let rest = chars.as_str().trim();
                if !rest.is_empty() && !rest.starts_with('#') {
                    return Err(format!(
                        "trailing tokens after single-quoted scalar: {rest}"
                    ));
                }
                return Ok(out);
            }
            if ch == quote {
                let rest = chars.as_str().trim();
                if !rest.is_empty() && !rest.starts_with('#') {
                    return Err(format!(
                        "trailing tokens after double-quoted scalar: {rest}"
                    ));
                }
                return Ok(out);
            }
            out.push(ch);
        }
        Err(format!("unterminated {quote}-quoted YAML scalar"))
    }

    fn parse_yaml_frontmatter(
        content: &str,
    ) -> Result<std::collections::BTreeMap<String, String>, String> {
        let lines: Vec<&str> = content.lines().collect();
        if lines.first().map(|l| l.trim()) != Some("---") {
            return Err("missing opening YAML frontmatter '---'".to_string());
        }
        let end_idx = lines
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, l)| l.trim() == "---")
            .map(|(idx, _)| idx)
            .ok_or_else(|| "missing closing YAML frontmatter '---'".to_string())?;
        let fm = &lines[1..end_idx];
        let mut map = std::collections::BTreeMap::new();
        let mut i = 0usize;
        while i < fm.len() {
            let raw = fm[i];
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                i += 1;
                continue;
            }
            if raw.starts_with(char::is_whitespace) {
                i += 1;
                continue;
            }
            let Some((key_raw, rest)) = raw.split_once(':') else {
                return Err(format!("invalid frontmatter line: {raw}"));
            };
            let key = key_raw.trim().to_string();
            let val = rest.trim_start();
            if matches!(val, ">" | ">-" | "|" | "|-") {
                let fold = val.starts_with('>');
                let mut block = Vec::new();
                i += 1;
                while i < fm.len() {
                    let nxt = fm[i];
                    if nxt.trim().is_empty() || nxt.starts_with(char::is_whitespace) {
                        block.push(nxt.trim());
                        i += 1;
                    } else {
                        break;
                    }
                }
                let joined = if fold {
                    block
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    block.join("\n").trim().to_string()
                };
                map.insert(key, joined);
                continue;
            }
            let parsed = if val.starts_with('"') {
                parse_quoted_yaml_scalar(val, '"')?
            } else if val.starts_with('\'') {
                parse_quoted_yaml_scalar(val, '\'')?
            } else {
                strip_unquoted_yaml_comment(val).to_string()
            };
            map.insert(key, parsed);
            i += 1;
        }
        Ok(map)
    }

    #[test]
    fn yaml_frontmatter_parser_catches_unquoted_hash_truncation() {
        let sample = "---\nname: demo\ndescription: foo #bar\n---\nbody\n";
        let parsed = parse_yaml_frontmatter(sample).unwrap();
        assert_eq!(parsed.get("description").map(String::as_str), Some("foo"));

        let quoted = "---\nname: demo\ndescription: \"foo #bar\"\n---\nbody\n";
        let parsed_q = parse_yaml_frontmatter(quoted).unwrap();
        assert_eq!(
            parsed_q.get("description").map(String::as_str),
            Some("foo #bar")
        );
    }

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
            let fm =
                parse_yaml_frontmatter(s.content).unwrap_or_else(|e| panic!("{}: {e}", s.name));
            assert_eq!(fm.get("name").map(String::as_str), Some(s.name));
            let parsed_desc = fm.get("description").map(String::as_str).unwrap_or("");
            assert!(!parsed_desc.is_empty() && parsed_desc.len() <= 1024);
            if s.name == "arks-stacked-pr" {
                assert!(
                    parsed_desc.contains("#PR"),
                    "stacked-pr description truncated by YAML #: {parsed_desc}"
                );
            }
            if s.name == "arks-merge-order" {
                assert!(
                    parsed_desc.contains("#N"),
                    "merge-order description truncated by YAML #: {parsed_desc}"
                );
            }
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

        // Default (empty selection) explicitly scopes to the 4 canonical built-in skills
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
}
