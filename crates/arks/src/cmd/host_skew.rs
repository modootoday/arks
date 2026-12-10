//! Host-skew cmds present on newer Git-for-Windows (2.54+/2.56+) but absent from
//! clean-room pin 2.39.5. Specfold-honest Partial stubs; never spawn git/gh.

use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_store::ObjectStore;
use std::fs;

/// `arks refs` — `list`, `verify`, `migrate` (see [`crate::cmd::refs_cmd`]).
pub fn cmd_refs(args: &[String]) -> CliResult<()> {
    crate::cmd::refs_cmd::cmd_refs(args)
}

/// Host-skew `git repo` body (2.54+): the git rank-0 grammar of the `repo`
/// overlap leaf (`info`, `structure`). Other subcommands fall through to the
/// forge grammar in OverlapFacade.
pub fn cmd_repo(args: &[String]) -> CliResult<()> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!(
            "\
arks repo — repository metadata

Usage:
  arks repo info
  arks repo structure
"
        );
        return Ok(());
    }
    refuse_unknown_flags(
        args,
        &["info", "structure", "--format", "-z", "--all", "--keys"],
    )?;
    let sub = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("info");
    let repo = open_repo()?;
    match sub {
        "info" => {
            println!("layout.bare={}", repo.work_tree().is_none());
            println!("gitdir={}", repo.git_dir().display());
            if let Ok(oid) = repo.head_oid() {
                println!("head.oid={}", oid.to_hex());
            }
            println!("objectformat=sha1");
            Ok(())
        }
        "structure" => {
            let refs_count = repo.refs().list_refs("refs/").map(|v| v.len()).unwrap_or(0);
            let branches = repo
                .refs()
                .list_refs("refs/heads/")
                .map(|v| v.len())
                .unwrap_or(0);
            let tags = repo
                .refs()
                .list_refs("refs/tags/")
                .map(|v| v.len())
                .unwrap_or(0);
            let packs = fs::read_dir(repo.common_dir().join("objects").join("pack"))
                .map(|it| {
                    it.flatten()
                        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("pack"))
                        .count()
                })
                .unwrap_or(0);
            println!("references.total={refs_count}");
            println!("references.branches={branches}");
            println!("references.tags={tags}");
            println!("objects.packs={packs}");
            Ok(())
        }
        other => Err(CliError::Usage(format!("repo: unknown subcommand {other}"))),
    }
}

/// `arks survey` — experimental repo survey counts (host 2.54+; Partial).
pub fn cmd_survey(args: &[String]) -> CliResult<()> {
    refuse_unknown_flags(
        args,
        &[
            "-v",
            "--verbose",
            "--progress",
            "-n",
            "--top",
            "--all-refs",
            "--branches",
            "--tags",
        ],
    )?;
    let repo = open_repo()?;
    let mut refs = 0usize;
    let heads = repo.git_dir().join("refs");
    if heads.is_dir() {
        refs += count_files(&heads)?;
    }
    let mut packs = 0usize;
    let pack_dir = repo.git_dir().join("objects/pack");
    if pack_dir.is_dir() {
        for ent in fs::read_dir(&pack_dir)? {
            if ent?.path().extension().and_then(|s| s.to_str()) == Some("pack") {
                packs += 1;
            }
        }
    }
    println!("survey.refs_loose_approx={refs}");
    println!("survey.packs={packs}");
    println!("note: survey subset — experimental host cmd; not pin 2.39.5");
    Ok(())
}

fn count_files(dir: &std::path::Path) -> CliResult<usize> {
    let mut n = 0usize;
    for ent in fs::read_dir(dir)? {
        let ent = ent?;
        let p = ent.path();
        if p.is_dir() {
            n += count_files(&p)?;
        } else {
            n += 1;
        }
    }
    Ok(n)
}

/// `arks last-modified` — path tip commit oid subset (host 2.54+).
pub fn cmd_last_modified(args: &[String]) -> CliResult<()> {
    refuse_unknown_flags(
        args,
        &[
            "-r",
            "--recursive",
            "-t",
            "--show-trees",
            "--max-depth",
            "-z",
        ],
    )?;
    let path = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| CliError::Usage("last-modified <path>".into()))?;
    let repo = open_repo()?;
    let head = resolve_rev(&repo, "HEAD")?;
    // Subset: print HEAD tip only (full path history walk not claimed).
    println!("{}\t{}", head.to_hex(), path);
    eprintln!("note: last-modified subset — prints HEAD for path; history walk not claimed");
    Ok(())
}

/// `arks history` — host 2.54+ reword/split (help + refuse).
pub fn cmd_history(args: &[String]) -> CliResult<()> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!(
            "\
arks history — rewrite helpers (host-skew; not claimed beyond help)

Usage:
  arks history reword|split …

Full history rewrite not claimed (use rebase/filter carefully outside arks).
"
        );
        return Ok(());
    }
    if args[0] == "reword" {
        if args.iter().skip(1).any(|a| a == "-h" || a == "--help") {
            println!(
                "Usage: arks history reword [<rev>] -m <message> [--allow-empty-message] [--json]"
            );
            return Ok(());
        }
        let mut target_rev: Option<String> = None;
        let mut msg_parts: Vec<String> = Vec::new();
        let mut allow_empty_message = false;
        let mut json_out = false;
        let mut i = 1;
        while i < args.len() {
            if (args[i] == "-m" || args[i] == "--message") && i + 1 < args.len() {
                msg_parts.push(args[i + 1].clone());
                i += 2;
            } else if let Some(m) = args[i].strip_prefix("--message=") {
                msg_parts.push(m.to_string());
                i += 1;
            } else if args[i] == "--allow-empty-message" {
                allow_empty_message = true;
                i += 1;
            } else if args[i] == "--json" {
                json_out = true;
                i += 1;
            } else if args[i] == "--" {
                if let Some(next) = args.get(i + 1)
                    && target_rev.is_none()
                {
                    target_rev = Some(next.clone());
                }
                break;
            } else if !args[i].starts_with('-') && target_rev.is_none() {
                target_rev = Some(args[i].clone());
                i += 1;
            } else if args[i].starts_with('-') {
                return Err(CliError::Usage(format!(
                    "history reword: unknown option `{}`",
                    args[i]
                )));
            } else {
                i += 1;
            }
        }
        if msg_parts.is_empty() {
            return Err(CliError::Usage(
                "history reword: -m <message> is required".into(),
            ));
        }
        let joined = msg_parts.join("\n\n");
        if joined.trim().is_empty() && !allow_empty_message {
            return Err(CliError::Msg(
                "Aborting reword due to empty commit message (pass `--allow-empty-message` to allow)"
                    .into(),
            ));
        }
        let target_rev = target_rev.unwrap_or_else(|| "HEAD".to_string());
        let mut repo = open_repo()?;
        let old_oid = resolve_rev(&repo, &target_rev)?;
        let raw = repo.store().get(&old_oid)?;
        let mut commit = arks_object::Commit::decode(&raw.payload)?;
        let trimmed = joined.trim_end_matches(['\r', '\n']);
        commit.message = if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}\n")
        };
        let encoded = commit.encode()?;
        let fmt = repo.object_format();
        let new_oid = repo.store_mut().put(
            fmt,
            &arks_object::RawObject {
                kind: arks_object::ObjectKind::Commit,
                payload: encoded,
            },
        )?;
        let mut updated_ref: Option<String> = None;
        if let Ok(head_oid) = repo.head_oid()
            && head_oid == old_oid
        {
            let sym_target = match repo.refs().read("HEAD") {
                Ok(arks_refs::RefTarget::Symbolic(refname)) => Some(refname),
                _ => None,
            };
            if let Some(refname) = sym_target {
                repo.refs_mut().update(&refname, &new_oid, Some(&old_oid))?;
                updated_ref = Some(refname);
            }
        }
        let new_hex = new_oid.to_hex();
        let old_hex = old_oid.to_hex();
        let subject = trimmed.lines().next().unwrap_or("");
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "old_oid": old_hex,
                    "new_oid": new_hex,
                    "updated_ref": updated_ref,
                    "subject": subject
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Reworded {} -> {} ({})",
                &old_hex[..8.min(old_hex.len())],
                &new_hex[..8.min(new_hex.len())],
                subject
            );
        }
        return Ok(());
    }
    Err(CliError::Usage(format!(
        "history: unsupported subcommand '{}' (supported: reword)",
        args[0]
    )))
}

/// `arks diff-pairs` — Git 2.49+ plumbing: read raw diff-tree pairs from stdin and emit diffs.
pub fn cmd_diff_pairs(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: arks diff-pairs [-z] (reads raw diff-tree pairs from stdin)");
        return Ok(());
    }
    use std::io::Read as _;
    let repo = open_repo()?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    for line in input.lines() {
        let line = line.trim();
        if !line.starts_with(':') {
            continue;
        }
        let Some((meta, path)) = line.split_once('\t') else {
            continue;
        };
        let cols: Vec<&str> = meta[1..].split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let old_hex = cols[2];
        let new_hex = cols[3];
        let status = cols[4];
        let old_text = if old_hex.chars().all(|c| c == '0') {
            String::new()
        } else if let Ok(oid) = arks_oid::Oid::from_hex(old_hex) {
            repo.store()
                .get(&oid)
                .map(|r| String::from_utf8_lossy(&r.payload).into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let new_text = if new_hex.chars().all(|c| c == '0') {
            String::new()
        } else if let Ok(oid) = arks_oid::Oid::from_hex(new_hex) {
            repo.store()
                .get(&oid)
                .map(|r| String::from_utf8_lossy(&r.payload).into_owned())
                .unwrap_or_default()
        } else {
            String::new()
        };
        println!("diff --git a/{path} b/{path}");
        println!("--- a/{path} ({status})");
        println!("+++ b/{path}");
        for l in old_text.lines() {
            println!("-{l}");
        }
        for l in new_text.lines() {
            println!("+{l}");
        }
    }
    Ok(())
}

/// `arks format-rev` — format commit revision metadata (`%H`, `%h`, `%T`, `%s`, `%an`, `%ae`, `%at`, `%B`).
pub fn cmd_format_rev(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: arks format-rev [--format=<fmt>] [<rev>]");
        return Ok(());
    }
    let mut fmt = "%H %s".to_string();
    let mut rev = "HEAD".to_string();
    let mut i = 0;
    while i < args.len() {
        if let Some(f) = args[i].strip_prefix("--format=") {
            fmt = f.to_string();
        } else if args[i] == "--format" && i + 1 < args.len() {
            i += 1;
            fmt = args[i].clone();
        } else if !args[i].starts_with('-') {
            rev = args[i].clone();
        }
        i += 1;
    }
    let repo = open_repo()?;
    let oid = resolve_rev(&repo, &rev)?;
    let raw = repo.store().get(&oid)?;
    let commit = arks_object::Commit::decode(&raw.payload)?;
    let hex = oid.to_hex();
    let short = &hex[..7.min(hex.len())];
    let subject = commit.message.lines().next().unwrap_or("");
    let rendered = fmt
        .replace("%H", &hex)
        .replace("%h", short)
        .replace("%T", &commit.tree.to_hex())
        .replace("%s", subject)
        .replace("%an", &commit.author.name)
        .replace("%ae", &commit.author.email)
        .replace("%at", &commit.author.timestamp.to_string())
        .replace("%B", commit.message.trim_end());
    println!("{rendered}");
    Ok(())
}

/// `arks url-parse` — host 2.56 plumbing Partial: print scheme/host/path best-effort.
pub fn cmd_url_parse(args: &[String]) -> CliResult<()> {
    refuse_unknown_flags(args, &["-c", "--component"])?;
    let mut component: Option<String> = None;
    let mut url: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-c" || args[i] == "--component" {
            i += 1;
            component = args.get(i).cloned();
        } else if let Some(rest) = args[i].strip_prefix("--component=") {
            component = Some(rest.to_string());
        } else if !args[i].starts_with('-') {
            url = Some(args[i].clone());
        }
        i += 1;
    }
    let url = url.ok_or_else(|| CliError::Usage("url-parse [-c component] <url>".into()))?;
    let (scheme, rest) = if let Some(i) = url.find("://") {
        (&url[..i], &url[i + 3..])
    } else if let Some((userhost, path)) = url.split_once(':') {
        // SCP-like
        let (user, host) = userhost.rsplit_once('@').unwrap_or(("", userhost));
        match component.as_deref() {
            None => {
                println!("scheme=ssh");
                if !user.is_empty() {
                    println!("user={user}");
                }
                println!("host={host}");
                println!("path={path}");
            }
            Some("host") => println!("{host}"),
            Some("path") => println!("{path}"),
            Some("scheme") => println!("ssh"),
            Some("user") => println!("{user}"),
            Some("password") | Some("port") => println!(),
            Some(other) => {
                return Err(CliError::Usage(format!(
                    "url-parse: unknown component '{other}'"
                )));
            }
        }
        return Ok(());
    } else {
        return Err(CliError::Msg("url-parse: unrecognized URL".into()));
    };
    let (authority, path) = rest
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((rest, String::new()));
    let (userinfo, hostport) = authority.rsplit_once('@').unwrap_or(("", authority));
    let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let (host, port) = hostport
        .rsplit_once(':')
        .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
        .unwrap_or((hostport, ""));
    match component.as_deref() {
        None => {
            println!("scheme={scheme}");
            if !user.is_empty() {
                println!("user={user}");
            }
            println!("host={host}");
            if !port.is_empty() {
                println!("port={port}");
            }
            println!("path={path}");
        }
        Some("scheme") => println!("{scheme}"),
        Some("user") => println!("{user}"),
        Some("password") => println!("{password}"),
        Some("host") => println!("{host}"),
        Some("port") => println!("{port}"),
        Some("path") => println!("{path}"),
        Some(other) => {
            return Err(CliError::Usage(format!(
                "url-parse: unknown component '{other}'"
            )));
        }
    }
    Ok(())
}
