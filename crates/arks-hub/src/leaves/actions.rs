//! GitHub Actions REST API v3 client leaves (`workflow`, `run`, `cache`, `secret`, `variable`).
//!
//! Implements **E2** from `sot:root/v0-2-0-scope-expansion`:
//! - `workflow`: `list`, `view`, `run`, `enable`, `disable`
//! - `run`: `list`, `view`, `watch`, `rerun`, `cancel`, `delete`, `download` (with zip-slip rejection)
//! - `cache`: `list`, `delete`
//! - `variable`: `list`, `get`, `set`, `delete` (repo / env / org)
//! - `secret`: `list`, `set` (pure-Rust NaCl sealed box), `delete` (repo / env / org)
//!
//! Never spawns `git` or `gh`.

use super::common::enc;
use super::{Args, Ctx, Fail, Res, arr, emit, json_out, n, s, usage};
use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

pub(crate) const WORKFLOW_HELP: &str = "\
arks workflow — GitHub Actions workflows (E2)

USAGE:
  arks workflow list [-R owner/repo] [-a | --all] [-L <limit>] [--json <fields>]
  arks workflow view <workflow-id|filename> [-R owner/repo] [--json <fields>]
  arks workflow run <workflow-id|filename> [-R owner/repo] [-r <ref>] [-f key=value]...
  arks workflow enable <workflow-id|filename> [-R owner/repo]
  arks workflow disable <workflow-id|filename> [-R owner/repo]";

pub(crate) const RUN_HELP: &str = "\
arks run — GitHub Actions workflow runs (E2)

USAGE:
  arks run list [-R owner/repo] [-w <workflow>] [-b <branch>] [-s <status>] [-L <limit>] [--json <fields>]
  arks run view <run-id> [-R owner/repo] [--log | --log-failed] [--json <fields>]
  arks run watch <run-id> [-R owner/repo] [-i <seconds>] [--exit-status]
  arks run rerun <run-id> [-R owner/repo] [--failed]
  arks run cancel <run-id> [-R owner/repo]
  arks run delete <run-id> [-R owner/repo]
  arks run download <run-id> [-R owner/repo] [-n <name>] [-D <dir>]";

pub(crate) const CACHE_HELP: &str = "\
arks cache — GitHub Actions caches (E2)

USAGE:
  arks cache list [-R owner/repo] [-k <key-prefix>] [-r <ref>] [-L <limit>] [--json <fields>]
  arks cache delete <cache-id|key> [-R owner/repo]";

pub(crate) const VARIABLE_HELP: &str = "\
arks variable — GitHub Actions variables (E2)

USAGE:
  arks variable list [-R owner/repo] [-e <env> | -o <org>] [--json <fields>]
  arks variable get <name> [-R owner/repo] [-e <env> | -o <org>]
  arks variable set <name> [-b <body>] [-R owner/repo] [-e <env> | -o <org> [-v <all|private|selected>] [-r <repo1,repo2>]]
  arks variable delete <name> [-R owner/repo] [-e <env> | -o <org>]";

pub(crate) const SECRET_HELP: &str = "\
arks secret — GitHub Actions secrets with client-side libsodium SealedBox encryption (E2)

USAGE:
  arks secret list [-R owner/repo] [-e <env> | -o <org>] [--json <fields>]
  arks secret set <name> [-b <body>] [-R owner/repo] [-e <env> | -o <org> [-v <all|private|selected>] [-r <repo1,repo2>]]
  arks secret delete <name> [-R owner/repo] [-e <env> | -o <org>]";

pub(crate) fn workflow(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    match sub {
        "" | "-h" | "--help" | "help" => Err(Fail::Help),
        "list" | "ls" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-L",
                    "--limit",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &["-a", "--all"],
            )?;
            let (o, r) = ctx.repo(&a)?;
            let limit = parse_limit(a.get(&["-L", "--limit"]), 50)?;
            let v = ctx.api(
                "GET",
                &format!("/repos/{o}/{r}/actions/workflows?per_page={limit}"),
                None,
            )?;
            let mut items: Vec<Value> = arr(v.get("workflows").unwrap_or(&v)).to_vec();
            if !a.has(&["-a", "--all"]) {
                items.retain(|w| s(w, "state") == "active");
            }
            if emit_if_json(&a, &Value::Array(items.clone()), out)? {
                return Ok(());
            }
            for w in &items {
                writeln!(out, "{}\t{}\t{}", s(w, "name"), s(w, "state"), n(w, "id"))?;
            }
            Ok(())
        }
        "view" => {
            let a = Args::parse(
                raw,
                &["-R", "--repo", "--json", "-q", "--jq", "-t", "--template"],
                &["-w", "--web"],
            )?;
            let id = a.pos.first().ok_or_else(|| {
                Fail::Usage("workflow view requires <workflow-id|filename>".into())
            })?;
            let (o, r) = ctx.repo(&a)?;
            let v = ctx.api(
                "GET",
                &format!("/repos/{o}/{r}/actions/workflows/{}", enc(id)),
                None,
            )?;
            if emit_if_json(&a, &v, out)? {
                return Ok(());
            }
            writeln!(out, "{} - {}", s(&v, "name"), s(&v, "path"))?;
            writeln!(out, "ID: {}", n(&v, "id"))?;
            writeln!(out, "State: {}", s(&v, "state"))?;
            Ok(())
        }
        "run" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-r",
                    "--ref",
                    "-f",
                    "--raw-field",
                    "-F",
                    "--field",
                ],
                &[],
            )?;
            let id = a.pos.first().ok_or_else(|| {
                Fail::Usage("workflow run requires <workflow-id|filename>".into())
            })?;
            let (o, r) = ctx.repo(&a)?;
            let git_ref = a.get(&["-r", "--ref"]).unwrap_or("main");
            let mut inputs = serde_json::Map::new();
            for kv in a.get_all(&["-f", "--raw-field", "-F", "--field"]) {
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| Fail::Usage(format!("expected key=value, got {kv:?}")))?;
                inputs.insert(k.to_string(), Value::String(v.to_string()));
            }
            let body = if inputs.is_empty() {
                json!({ "ref": git_ref })
            } else {
                json!({ "ref": git_ref, "inputs": Value::Object(inputs) })
            };
            ctx.api(
                "POST",
                &format!("/repos/{o}/{r}/actions/workflows/{}/dispatches", enc(id)),
                Some(&body),
            )?;
            writeln!(
                out,
                "✓ Created workflow_dispatch event for {id} at {git_ref}"
            )?;
            Ok(())
        }
        "enable" | "disable" => {
            let a = Args::parse(raw, &["-R", "--repo"], &[])?;
            let id = a.pos.first().ok_or_else(|| {
                Fail::Usage(format!("workflow {sub} requires <workflow-id|filename>"))
            })?;
            let (o, r) = ctx.repo(&a)?;
            ctx.api(
                "PUT",
                &format!("/repos/{o}/{r}/actions/workflows/{}/{sub}", enc(id)),
                None,
            )?;
            writeln!(out, "✓ {sub}d workflow {id}")?;
            Ok(())
        }
        other => usage(format!("unknown workflow subcommand {other:?}")),
    }
}

pub(crate) fn run(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    match sub {
        "" | "-h" | "--help" | "help" => Err(Fail::Help),
        "list" | "ls" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-w",
                    "--workflow",
                    "-b",
                    "--branch",
                    "-s",
                    "--status",
                    "-L",
                    "--limit",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &[],
            )?;
            let (o, r) = ctx.repo(&a)?;
            let limit = parse_limit(a.get(&["-L", "--limit"]), 20)?;
            let mut qs = vec![format!("per_page={limit}")];
            if let Some(b) = a.get(&["-b", "--branch"]) {
                qs.push(format!("branch={}", enc(b)));
            }
            if let Some(st) = a.get(&["-s", "--status"]) {
                qs.push(format!("status={}", enc(st)));
            }
            let base_path = match a.get(&["-w", "--workflow"]) {
                Some(wf) => format!("/repos/{o}/{r}/actions/workflows/{}/runs", enc(wf)),
                None => format!("/repos/{o}/{r}/actions/runs"),
            };
            let v = ctx.api("GET", &format!("{base_path}?{}", qs.join("&")), None)?;
            let items: Vec<Value> = arr(v.get("workflow_runs").unwrap_or(&v)).to_vec();
            if emit_run_if_json(&a, &items, out)? {
                return Ok(());
            }
            for item in &items {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    s(item, "status"),
                    s(item, "conclusion"),
                    s(item, "name"),
                    s(item, "head_branch"),
                    s(item, "event"),
                    n(item, "id")
                )?;
            }
            Ok(())
        }
        "view" => {
            let a = Args::parse(
                raw,
                &["-R", "--repo", "--json", "-q", "--jq", "-t", "--template"],
                &["--log", "--log-failed", "-v", "--verbose"],
            )?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run view requires <run-id>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            if a.has(&["--log-failed"]) {
                return emit_failed_run_logs(ctx, &o, &r, id, out);
            }
            if a.has(&["--log"]) {
                let bytes = ctx.raw(
                    "GET",
                    &format!("/repos/{o}/{r}/actions/runs/{}/logs", enc(id)),
                    None,
                    "application/octet-stream",
                    "*/*",
                )?;
                return emit_run_logs_bytes(&bytes, out);
            }
            let v = ctx.api(
                "GET",
                &format!("/repos/{o}/{r}/actions/runs/{}", enc(id)),
                None,
            )?;
            if emit_single_run_if_json(ctx, &o, &r, id, &a, &v, out)? {
                return Ok(());
            }
            writeln!(
                out,
                "{} #{} ({}) — status={} conclusion={}",
                s(&v, "name"),
                n(&v, "run_number"),
                n(&v, "id"),
                s(&v, "status"),
                s(&v, "conclusion")
            )?;
            Ok(())
        }
        "watch" => {
            let a = Args::parse(
                raw,
                &["-R", "--repo", "-i", "--interval"],
                &["--exit-status"],
            )?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run watch requires <run-id>".into()))?;
            let interval_secs: u64 = match a.get(&["-i", "--interval"]) {
                Some(v) => v
                    .parse()
                    .map_err(|_| Fail::Usage(format!("invalid --interval {v:?}")))?,
                None => 3,
            };
            let (o, r) = ctx.repo(&a)?;
            let path = format!("/repos/{o}/{r}/actions/runs/{}", enc(id));
            loop {
                let v = ctx.api("GET", &path, None)?;
                let status = s(&v, "status");
                let conclusion = s(&v, "conclusion");
                if status == "completed" {
                    writeln!(out, "✓ Run {id} completed with conclusion: {conclusion}")?;
                    if a.has(&["--exit-status"]) && conclusion != "success" {
                        return Err(Fail::Exit(1));
                    }
                    return Ok(());
                }
                if interval_secs > 0 {
                    std::thread::sleep(Duration::from_secs(interval_secs));
                }
            }
        }
        "rerun" => {
            let a = Args::parse(raw, &["-R", "--repo"], &["--failed", "-d", "--debug"])?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run rerun requires <run-id>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            let suffix = if a.has(&["--failed"]) {
                "rerun-failed-jobs"
            } else {
                "rerun"
            };
            ctx.api(
                "POST",
                &format!("/repos/{o}/{r}/actions/runs/{}/{suffix}", enc(id)),
                None,
            )?;
            writeln!(out, "✓ Requested {suffix} for run {id}")?;
            Ok(())
        }
        "cancel" => {
            let a = Args::parse(raw, &["-R", "--repo"], &[])?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run cancel requires <run-id>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            ctx.api(
                "POST",
                &format!("/repos/{o}/{r}/actions/runs/{}/cancel", enc(id)),
                None,
            )?;
            writeln!(out, "✓ Request to cancel workflow run {id} submitted.")?;
            Ok(())
        }
        "delete" => {
            let a = Args::parse(raw, &["-R", "--repo"], &[])?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run delete requires <run-id>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            ctx.api(
                "DELETE",
                &format!("/repos/{o}/{r}/actions/runs/{}", enc(id)),
                None,
            )?;
            writeln!(out, "✓ Deleted workflow run {id}")?;
            Ok(())
        }
        "download" => {
            let a = Args::parse(raw, &["-R", "--repo", "-n", "--name", "-D", "--dir"], &[])?;
            let id = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("run download requires <run-id>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            let dest_root = PathBuf::from(a.get(&["-D", "--dir"]).unwrap_or("."));
            let name_filter = a.get(&["-n", "--name"]);
            let list = ctx.api(
                "GET",
                &format!("/repos/{o}/{r}/actions/runs/{}/artifacts", enc(id)),
                None,
            )?;
            let artifacts = arr(list.get("artifacts").unwrap_or(&list));
            let mut downloaded = 0usize;
            for art in artifacts {
                let art_name = s(art, "name");
                if let Some(want) = name_filter {
                    if art_name != want {
                        continue;
                    }
                }
                let art_id = n(art, "id");
                let zip_bytes = ctx.raw(
                    "GET",
                    &format!("/repos/{o}/{r}/actions/artifacts/{art_id}/zip"),
                    None,
                    "application/octet-stream",
                    "*/*",
                )?;
                let target_dir = if name_filter.is_some() {
                    dest_root.clone()
                } else {
                    let safe_name = validate_archive_entry_path(art_name).map_err(Fail::Api)?;
                    dest_root.join(safe_name)
                };
                extract_zip_safe(&zip_bytes, &target_dir).map_err(Fail::Api)?;
                downloaded += 1;
            }
            if downloaded == 0 {
                return Err(Fail::Api("no matching artifacts found for run".into()));
            }
            writeln!(
                out,
                "✓ Downloaded {downloaded} artifact(s) to {}",
                dest_root.display()
            )?;
            Ok(())
        }
        other => usage(format!("unknown run subcommand {other:?}")),
    }
}

pub(crate) fn cache(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    match sub {
        "" | "-h" | "--help" | "help" => Err(Fail::Help),
        "list" | "ls" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-k",
                    "--key",
                    "-r",
                    "--ref",
                    "-L",
                    "--limit",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &[],
            )?;
            let (o, r) = ctx.repo(&a)?;
            let limit = parse_limit(a.get(&["-L", "--limit"]), 30)?;
            let mut qs = vec![format!("per_page={limit}")];
            if let Some(k) = a.get(&["-k", "--key"]) {
                qs.push(format!("key={}", enc(k)));
            }
            if let Some(rf) = a.get(&["-r", "--ref"]) {
                qs.push(format!("ref={}", enc(rf)));
            }
            let v = ctx.api(
                "GET",
                &format!("/repos/{o}/{r}/actions/caches?{}", qs.join("&")),
                None,
            )?;
            let items: Vec<Value> = arr(v.get("actions_caches").unwrap_or(&v)).to_vec();
            if emit_if_json(&a, &Value::Array(items.clone()), out)? {
                return Ok(());
            }
            for item in &items {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}",
                    n(item, "id"),
                    s(item, "key"),
                    n(item, "size_in_bytes"),
                    s(item, "ref")
                )?;
            }
            Ok(())
        }
        "delete" => {
            let a = Args::parse(raw, &["-R", "--repo"], &["--succeed-on-no-caches"])?;
            let id_or_key = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("cache delete requires <cache-id|key>".into()))?;
            let (o, r) = ctx.repo(&a)?;
            let path = if id_or_key.chars().all(|c| c.is_ascii_digit()) {
                format!("/repos/{o}/{r}/actions/caches/{id_or_key}")
            } else {
                format!("/repos/{o}/{r}/actions/caches?key={}", enc(id_or_key))
            };
            ctx.api("DELETE", &path, None)?;
            writeln!(out, "✓ Deleted cache {id_or_key}")?;
            Ok(())
        }
        other => usage(format!("unknown cache subcommand {other:?}")),
    }
}

pub(crate) fn variable(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    match sub {
        "" | "-h" | "--help" | "help" => Err(Fail::Help),
        "list" | "ls" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-e",
                    "--env",
                    "-o",
                    "--org",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &[],
            )?;
            let base = scope_base(ctx, &a, "variables")?;
            let v = ctx.api("GET", &base, None)?;
            let items: Vec<Value> = arr(v.get("variables").unwrap_or(&v)).to_vec();
            if emit_if_json(&a, &Value::Array(items.clone()), out)? {
                return Ok(());
            }
            for item in &items {
                writeln!(
                    out,
                    "{}\t{}\t{}",
                    s(item, "name"),
                    s(item, "value"),
                    s(item, "updated_at")
                )?;
            }
            Ok(())
        }
        "get" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-e",
                    "--env",
                    "-o",
                    "--org",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &[],
            )?;
            let name = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("variable get requires <name>".into()))?;
            let base = scope_base(ctx, &a, "variables")?;
            let v = ctx.api("GET", &format!("{base}/{}", enc(name)), None)?;
            if emit_if_json(&a, &v, out)? {
                return Ok(());
            }
            writeln!(out, "{}", s(&v, "value"))?;
            Ok(())
        }
        "set" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-e",
                    "--env",
                    "-o",
                    "--org",
                    "-b",
                    "--body",
                    "-v",
                    "--visibility",
                    "-r",
                    "--repos",
                ],
                &[],
            )?;
            let name = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("variable set requires <name>".into()))?;
            let val = read_value_or_stdin(a.get(&["-b", "--body"]), "variable")?;
            let base = scope_base(ctx, &a, "variables")?;
            let mut body_map = Map::new();
            body_map.insert("name".into(), json!(name));
            body_map.insert("value".into(), json!(val));
            apply_org_visibility(ctx, &a, &mut body_map)?;
            let body = Value::Object(body_map);
            // Try PATCH update first; fall back to POST create if not found.
            match ctx.api("PATCH", &format!("{base}/{}", enc(name)), Some(&body)) {
                Ok(_) => {}
                Err(Fail::Api(msg)) if msg.contains("HTTP 404") => {
                    ctx.api("POST", &base, Some(&body))?;
                }
                Err(e) => return Err(e),
            }
            writeln!(out, "✓ Set variable {name}")?;
            Ok(())
        }
        "delete" | "remove" => {
            let a = Args::parse(raw, &["-R", "--repo", "-e", "--env", "-o", "--org"], &[])?;
            let name = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("variable delete requires <name>".into()))?;
            let base = scope_base(ctx, &a, "variables")?;
            ctx.api("DELETE", &format!("{base}/{}", enc(name)), None)?;
            writeln!(out, "✓ Deleted variable {name}")?;
            Ok(())
        }
        other => usage(format!("unknown variable subcommand {other:?}")),
    }
}

pub(crate) fn secret(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    match sub {
        "" | "-h" | "--help" | "help" => Err(Fail::Help),
        "list" | "ls" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-e",
                    "--env",
                    "-o",
                    "--org",
                    "--json",
                    "-q",
                    "--jq",
                    "-t",
                    "--template",
                ],
                &[],
            )?;
            let base = scope_base(ctx, &a, "secrets")?;
            let v = ctx.api("GET", &base, None)?;
            let items: Vec<Value> = arr(v.get("secrets").unwrap_or(&v)).to_vec();
            if emit_if_json(&a, &Value::Array(items.clone()), out)? {
                return Ok(());
            }
            for item in &items {
                writeln!(out, "{}\t{}", s(item, "name"), s(item, "updated_at"))?;
            }
            Ok(())
        }
        "set" => {
            let a = Args::parse(
                raw,
                &[
                    "-R",
                    "--repo",
                    "-e",
                    "--env",
                    "-o",
                    "--org",
                    "-b",
                    "--body",
                    "-v",
                    "--visibility",
                    "-r",
                    "--repos",
                ],
                &[],
            )?;
            let name = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("secret set requires <name>".into()))?;
            let plaintext = read_value_or_stdin(a.get(&["-b", "--body"]), "secret")?;
            let base = scope_base(ctx, &a, "secrets")?;
            let pk = ctx.api("GET", &format!("{base}/public-key"), None)?;
            let key_id = s(&pk, "key_id");
            let key_b64 = s(&pk, "key");
            if key_id.is_empty() || key_b64.is_empty() {
                return Err(Fail::Api(
                    "public-key response missing required key_id or key".into(),
                ));
            }
            let encrypted_value =
                crate::sealed_box::seal_secret_base64(key_b64, plaintext.as_bytes())
                    .map_err(Fail::Api)?;
            let mut body_map = Map::new();
            body_map.insert("encrypted_value".into(), json!(encrypted_value));
            body_map.insert("key_id".into(), json!(key_id));
            apply_org_visibility(ctx, &a, &mut body_map)?;
            let body = Value::Object(body_map);
            ctx.api("PUT", &format!("{base}/{}", enc(name)), Some(&body))?;
            writeln!(out, "✓ Set secret {name}")?;
            Ok(())
        }
        "delete" | "remove" => {
            let a = Args::parse(raw, &["-R", "--repo", "-e", "--env", "-o", "--org"], &[])?;
            let name = a
                .pos
                .first()
                .ok_or_else(|| Fail::Usage("secret delete requires <name>".into()))?;
            let base = scope_base(ctx, &a, "secrets")?;
            ctx.api("DELETE", &format!("{base}/{}", enc(name)), None)?;
            writeln!(out, "✓ Deleted secret {name}")?;
            Ok(())
        }
        other => usage(format!("unknown secret subcommand {other:?}")),
    }
}

const RUN_JSON_FIELDS: &[&str] = &[
    "attempt",
    "conclusion",
    "createdAt",
    "databaseId",
    "displayTitle",
    "event",
    "headBranch",
    "headSha",
    "name",
    "number",
    "startedAt",
    "status",
    "updatedAt",
    "url",
    "workflowDatabaseId",
    "workflowName",
];

fn run_gh_row(item: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let name = s(item, "name");
    let display_title = item
        .get("display_title")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or(name);
    let url = item
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .or_else(|| item.get("url").and_then(Value::as_str))
        .unwrap_or("");
    let created_at = item
        .get("created_at")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    let started_at = item
        .get("run_started_at")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| created_at.clone());
    let updated_at = item
        .get("updated_at")
        .cloned()
        .unwrap_or_else(|| created_at.clone());
    let conclusion = item
        .get("conclusion")
        .cloned()
        .unwrap_or_else(|| Value::String(String::new()));
    m.insert(
        "attempt".into(),
        json!(item.get("run_attempt").and_then(Value::as_u64).unwrap_or(1)),
    );
    m.insert("conclusion".into(), conclusion);
    m.insert("createdAt".into(), created_at);
    m.insert("databaseId".into(), json!(n(item, "id")));
    m.insert("displayTitle".into(), json!(display_title));
    m.insert("event".into(), json!(s(item, "event")));
    m.insert("headBranch".into(), json!(s(item, "head_branch")));
    m.insert("headSha".into(), json!(s(item, "head_sha")));
    m.insert("name".into(), json!(name));
    m.insert("number".into(), json!(n(item, "run_number")));
    m.insert("startedAt".into(), started_at);
    m.insert("status".into(), json!(s(item, "status")));
    m.insert("updatedAt".into(), updated_at);
    m.insert("url".into(), json!(url));
    m.insert("workflowDatabaseId".into(), json!(n(item, "workflow_id")));
    m.insert("workflowName".into(), json!(name));
    m
}

fn emit_run_if_json(a: &Args<'_>, items: &[Value], out: &mut dyn Write) -> Result<bool, Fail> {
    if a.get(&["--json"]).is_some() {
        let rows: Vec<Map<String, Value>> = items.iter().map(run_gh_row).collect();
        return json_out(out, a, &rows, RUN_JSON_FIELDS, false);
    }
    if a.get(&["-q", "--jq"]).is_some() || a.get(&["-t", "--template"]).is_some() {
        emit(
            out,
            &Value::Array(items.to_vec()),
            a.get(&["-q", "--jq"]),
            a.get(&["-t", "--template"]),
        )?;
        return Ok(true);
    }
    Ok(false)
}

const RUN_VIEW_JSON_FIELDS: &[&str] = &[
    "attempt",
    "conclusion",
    "createdAt",
    "databaseId",
    "displayTitle",
    "event",
    "headBranch",
    "headSha",
    "jobs",
    "name",
    "number",
    "startedAt",
    "status",
    "updatedAt",
    "url",
    "workflowDatabaseId",
    "workflowName",
];

fn project_run_jobs(jobs_val: &Value) -> Value {
    let items = jobs_val
        .get("jobs")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let out: Vec<Value> = items
        .iter()
        .map(|job| {
            let steps_arr = job
                .get("steps")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let steps: Vec<Value> = steps_arr
                .iter()
                .map(|st| {
                    json!({
                        "name": json!(s(st, "name")),
                        "status": json!(s(st, "status")),
                        "conclusion": st.get("conclusion").cloned().unwrap_or(Value::Null),
                        "number": json!(n(st, "number")),
                        "startedAt": st.get("started_at").cloned().unwrap_or(Value::Null),
                        "completedAt": st.get("completed_at").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            let url = job
                .get("html_url")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .or_else(|| job.get("url").and_then(Value::as_str))
                .unwrap_or("");
            json!({
                "databaseId": json!(n(job, "id")),
                "name": json!(s(job, "name")),
                "status": json!(s(job, "status")),
                "conclusion": job.get("conclusion").cloned().unwrap_or(Value::Null),
                "startedAt": job.get("started_at").cloned().unwrap_or(Value::Null),
                "completedAt": job.get("completed_at").cloned().unwrap_or(Value::Null),
                "url": json!(url),
                "steps": Value::Array(steps),
            })
        })
        .collect();
    Value::Array(out)
}

fn emit_single_run_if_json(
    ctx: &Ctx,
    o: &str,
    r: &str,
    id: &str,
    a: &Args<'_>,
    item: &Value,
    out: &mut dyn Write,
) -> Result<bool, Fail> {
    if let Some(fields_raw) = a.get(&["--json"]) {
        let mut row = run_gh_row(item);
        let wants_jobs = fields_raw.split(',').any(|f| f.trim() == "jobs");
        if wants_jobs {
            let jobs_path = format!("/repos/{o}/{r}/actions/runs/{}/jobs?per_page=100", enc(id));
            let jobs_val = match ctx.api("GET", &jobs_path, None) {
                Ok(jv) => project_run_jobs(&jv),
                Err(_) => Value::Array(Vec::new()),
            };
            row.insert("jobs".into(), jobs_val);
        }
        return json_out(
            out,
            a,
            std::slice::from_ref(&row),
            RUN_VIEW_JSON_FIELDS,
            true,
        );
    }
    if a.get(&["-q", "--jq"]).is_some() || a.get(&["-t", "--template"]).is_some() {
        emit(
            out,
            item,
            a.get(&["-q", "--jq"]),
            a.get(&["-t", "--template"]),
        )?;
        return Ok(true);
    }
    Ok(false)
}

fn apply_org_visibility(
    ctx: &Ctx,
    a: &Args<'_>,
    body: &mut Map<String, Value>,
) -> Result<(), Fail> {
    let raw_repos = a.get_all(&["-r", "--repos"]);
    let Some(org) = a.get(&["-o", "--org"]) else {
        if a.get(&["-v", "--visibility"]).is_some() || !raw_repos.is_empty() {
            return Err(Fail::Usage("--visibility and --repos require --org".into()));
        }
        return Ok(());
    };

    let vis = a.get(&["-v", "--visibility"]).unwrap_or("private");
    if !matches!(vis, "all" | "private" | "selected") {
        return Err(Fail::Usage(format!(
            "invalid --visibility {vis:?}; expected all, private, or selected"
        )));
    }
    body.insert("visibility".into(), json!(vis));

    let repos: Vec<&str> = raw_repos
        .into_iter()
        .flat_map(|item| item.split(','))
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect();

    if vis != "selected" {
        if !repos.is_empty() {
            return Err(Fail::Usage(
                "--repos is only valid with --visibility selected".into(),
            ));
        }
        return Ok(());
    }
    if repos.is_empty() {
        return Err(Fail::Usage(
            "--visibility selected requires --repos <repo1,repo2>".into(),
        ));
    }

    let mut ids = Vec::with_capacity(repos.len());
    for entry in repos {
        if let Ok(num_id) = entry.parse::<u64>() {
            ids.push(num_id);
            continue;
        }
        let (owner, name) = match entry.split_once('/') {
            Some((o, r)) if !o.is_empty() && !r.is_empty() => (o, r),
            _ => (org, entry),
        };
        let rv = ctx.api("GET", &format!("/repos/{}/{}", enc(owner), enc(name)), None)?;
        let rid = n(&rv, "id");
        if rid == 0 {
            return Err(Fail::Api(format!(
                "repository {owner}/{name} response missing id"
            )));
        }
        ids.push(rid);
    }
    body.insert("selected_repository_ids".into(), json!(ids));
    Ok(())
}

fn emit_if_json(a: &Args<'_>, v: &Value, out: &mut dyn Write) -> Result<bool, Fail> {
    if a.get(&["--json"]).is_some()
        || a.get(&["-q", "--jq"]).is_some()
        || a.get(&["-t", "--template"]).is_some()
    {
        emit(out, v, a.get(&["-q", "--jq"]), a.get(&["-t", "--template"]))?;
        return Ok(true);
    }
    Ok(false)
}

fn scope_base(ctx: &Ctx, a: &Args<'_>, kind: &str) -> Result<String, Fail> {
    if let Some(org) = a.get(&["-o", "--org"]) {
        if a.get(&["-e", "--env"]).is_some() {
            return Err(Fail::Usage("cannot combine --org and --env".into()));
        }
        return Ok(format!("/orgs/{}/actions/{kind}", enc(org)));
    }
    let (o, r) = ctx.repo(a)?;
    if let Some(env_name) = a.get(&["-e", "--env"]) {
        Ok(format!(
            "/repos/{o}/{r}/environments/{}/{kind}",
            enc(env_name)
        ))
    } else {
        Ok(format!("/repos/{o}/{r}/actions/{kind}"))
    }
}

fn parse_limit(raw: Option<&str>, default: usize) -> Result<usize, Fail> {
    match raw {
        Some(v) => {
            let n: usize = v
                .parse()
                .map_err(|_| Fail::Usage(format!("invalid --limit {v:?}")))?;
            if n == 0 || n > 100 {
                return Err(Fail::Usage("--limit must be between 1 and 100".into()));
            }
            Ok(n)
        }
        None => Ok(default),
    }
}

fn read_value_or_stdin(flag_val: Option<&str>, label: &str) -> Result<String, Fail> {
    if let Some(v) = flag_val {
        return Ok(v.to_string());
    }
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf)?;
    let trimmed = buf.trim_end_matches(&['\r', '\n'][..]).to_string();
    if trimmed.is_empty() {
        return Err(Fail::Usage(format!(
            "expected {label} value via --body or standard input"
        )));
    }
    Ok(trimmed)
}

/// Strictly validate an archive entry path against zip-slip traversal.
/// Rejects empty paths, NUL bytes, backslashes, leading `/`, Windows drive prefixes,
/// and any `..` parent-directory components.
pub(crate) fn validate_archive_entry_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(format!("refusing invalid archive entry path: {raw:?}"));
    }
    if raw.starts_with('/') || raw.contains('\\') {
        return Err(format!(
            "refusing unsafe archive entry path (zip-slip): {raw:?}"
        ));
    }
    if raw.as_bytes().get(1) == Some(&b':') {
        return Err(format!(
            "refusing drive-qualified archive entry path: {raw:?}"
        ));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "refusing archive entry path escaping destination (zip-slip): {raw:?}"
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("refusing empty normalized archive path: {raw:?}"));
    }
    Ok(clean)
}

/// Minimal pure-Rust ZIP extractor supporting stored (0) and deflate (8) entries
/// with strict zip-slip validation on every entry before writing to disk.
pub(crate) fn extract_zip_safe(zip_bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("create {}: {e}", dest_dir.display()))?;
    let mut pos = 0usize;
    let mut extracted = 0usize;
    while pos + 30 <= zip_bytes.len() {
        let sig = u32::from_le_bytes([
            zip_bytes[pos],
            zip_bytes[pos + 1],
            zip_bytes[pos + 2],
            zip_bytes[pos + 3],
        ]);
        if sig != 0x0403_4b50 {
            break;
        }
        let method = u16::from_le_bytes([zip_bytes[pos + 8], zip_bytes[pos + 9]]);
        let comp_size = u32::from_le_bytes([
            zip_bytes[pos + 18],
            zip_bytes[pos + 19],
            zip_bytes[pos + 20],
            zip_bytes[pos + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([zip_bytes[pos + 26], zip_bytes[pos + 27]]) as usize;
        let extra_len = u16::from_le_bytes([zip_bytes[pos + 28], zip_bytes[pos + 29]]) as usize;
        let name_start = pos + 30;
        let data_start = name_start + name_len + extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "zip entry size overflow".to_string())?;
        if data_end > zip_bytes.len() {
            return Err("truncated zip entry".into());
        }
        let name = std::str::from_utf8(&zip_bytes[name_start..name_start + name_len])
            .map_err(|e| format!("non-UTF-8 zip entry name: {e}"))?;
        let is_dir = name.ends_with('/');
        let rel = validate_archive_entry_path(name.trim_end_matches('/'))?;
        let out_path = dest_dir.join(&rel);
        if is_dir {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("mkdir {}: {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            let raw = &zip_bytes[data_start..data_end];
            let content = match method {
                0 => raw.to_vec(),
                8 => {
                    let mut dec = flate2::read::DeflateDecoder::new(raw);
                    let mut buf = Vec::new();
                    dec.read_to_end(&mut buf)
                        .map_err(|e| format!("deflate error on {name}: {e}"))?;
                    buf
                }
                other => return Err(format!("unsupported zip compression method {other}")),
            };
            std::fs::write(&out_path, content)
                .map_err(|e| format!("write {}: {e}", out_path.display()))?;
            extracted += 1;
        }
        pos = data_end;
    }
    if extracted == 0 && pos == 0 {
        return Err("invalid or empty zip archive".into());
    }
    Ok(())
}

const MAX_LOG_ZIP_ENTRY_BYTES: usize = 64 * 1024 * 1024;

fn le16(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn le32(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn decode_zip_payload(name: &str, method: u16, raw: &[u8]) -> Result<Vec<u8>, String> {
    match method {
        0 => {
            if raw.len() > MAX_LOG_ZIP_ENTRY_BYTES {
                return Err(format!("zip entry {name} exceeds size limit"));
            }
            Ok(raw.to_vec())
        }
        8 => {
            let dec = flate2::read::DeflateDecoder::new(raw);
            let mut bounded = dec.take((MAX_LOG_ZIP_ENTRY_BYTES as u64) + 1);
            let mut buf = Vec::new();
            bounded
                .read_to_end(&mut buf)
                .map_err(|e| format!("deflate error on {name}: {e}"))?;
            if buf.len() > MAX_LOG_ZIP_ENTRY_BYTES {
                return Err(format!("zip entry {name} exceeds decompressed size limit"));
            }
            Ok(buf)
        }
        other => Err(format!("unsupported zip compression method {other}")),
    }
}

fn find_zip_eocd(zip_bytes: &[u8]) -> Option<usize> {
    if zip_bytes.len() < 22 {
        return None;
    }
    let min_pos = zip_bytes.len().saturating_sub(22 + 65_535);
    let mut pos = zip_bytes.len() - 22;
    loop {
        let comment_matches = le16(zip_bytes, pos + 20)
            .map(|comment_len| pos + 22 + (comment_len as usize) == zip_bytes.len())
            .unwrap_or(false);
        if le32(zip_bytes, pos) == Some(0x0605_4b50) && comment_matches {
            return Some(pos);
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    None
}

fn read_zip_entries_via_central_dir(
    zip_bytes: &[u8],
    eocd_pos: usize,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let cd_size = le32(zip_bytes, eocd_pos + 12)
        .ok_or_else(|| "truncated zip central directory size".to_string())?
        as usize;
    let cd_offset = le32(zip_bytes, eocd_pos + 16)
        .ok_or_else(|| "truncated zip central directory offset".to_string())?
        as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "zip central directory size overflow".to_string())?;
    if cd_end > eocd_pos {
        return Err("zip central directory extends past end of archive".into());
    }

    let mut entries = Vec::new();
    let mut pos = cd_offset;
    while pos < cd_end {
        if pos + 46 > cd_end || le32(zip_bytes, pos) != Some(0x0201_4b50) {
            return Err("invalid zip central directory header".into());
        }
        let method = le16(zip_bytes, pos + 10).unwrap_or(0);
        let comp_size = le32(zip_bytes, pos + 20).unwrap_or(0) as usize;
        let name_len = le16(zip_bytes, pos + 28).unwrap_or(0) as usize;
        let extra_len = le16(zip_bytes, pos + 30).unwrap_or(0) as usize;
        let comment_len = le16(zip_bytes, pos + 32).unwrap_or(0) as usize;
        let local_off = le32(zip_bytes, pos + 42).unwrap_or(0) as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let next_pos = name_end + extra_len + comment_len;
        if next_pos > cd_end {
            return Err("truncated zip central directory entry".into());
        }
        let name = std::str::from_utf8(&zip_bytes[name_start..name_end])
            .map_err(|e| format!("non-UTF-8 zip entry name: {e}"))?
            .to_string();

        if !name.ends_with('/') {
            if le32(zip_bytes, local_off) != Some(0x0403_4b50) {
                return Err(format!("invalid local header for zip entry {name}"));
            }
            let local_name_len = le16(zip_bytes, local_off + 26).unwrap_or(0) as usize;
            let local_extra_len = le16(zip_bytes, local_off + 28).unwrap_or(0) as usize;
            let data_start = local_off
                .checked_add(30 + local_name_len + local_extra_len)
                .ok_or_else(|| "zip entry offset overflow".to_string())?;
            let data_end = data_start
                .checked_add(comp_size)
                .ok_or_else(|| "zip entry size overflow".to_string())?;
            if data_end > zip_bytes.len() {
                return Err(format!("truncated zip entry {name}"));
            }
            let decoded = decode_zip_payload(&name, method, &zip_bytes[data_start..data_end])?;
            entries.push((name, decoded));
        }
        pos = next_pos;
    }
    Ok(entries)
}

fn read_zip_entries(zip_bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if let Some(eocd_pos) = find_zip_eocd(zip_bytes) {
        return read_zip_entries_via_central_dir(zip_bytes, eocd_pos);
    }

    // Sequential fallback for local-header-only fixtures without a central directory.
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos + 30 <= zip_bytes.len() {
        if le32(zip_bytes, pos) != Some(0x0403_4b50) {
            break;
        }
        let flags = le16(zip_bytes, pos + 6).unwrap_or(0);
        if (flags & 0x0008) != 0 {
            return Err("zip uses data descriptor without central directory".into());
        }
        let method = le16(zip_bytes, pos + 8).unwrap_or(0);
        let comp_size = le32(zip_bytes, pos + 18).unwrap_or(0) as usize;
        let name_len = le16(zip_bytes, pos + 26).unwrap_or(0) as usize;
        let extra_len = le16(zip_bytes, pos + 28).unwrap_or(0) as usize;
        let name_start = pos + 30;
        let data_start = name_start + name_len + extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "zip entry size overflow".to_string())?;
        if data_end > zip_bytes.len() {
            return Err("truncated zip entry".into());
        }
        let name = std::str::from_utf8(&zip_bytes[name_start..name_start + name_len])
            .map_err(|e| format!("non-UTF-8 zip entry name: {e}"))?
            .to_string();
        if !name.ends_with('/') {
            let decoded = decode_zip_payload(&name, method, &zip_bytes[data_start..data_end])?;
            entries.push((name, decoded));
        }
        pos = data_end;
    }
    if entries.is_empty() && pos == 0 {
        return Err("invalid or empty zip archive".into());
    }
    Ok(entries)
}

fn strip_step_prefix(raw: &str) -> (u64, &str) {
    let trimmed = raw.strip_suffix(".txt").unwrap_or(raw);
    let Some((prefix, rest)) = trimmed.split_once('_') else {
        return (u64::MAX, trimmed);
    };
    match (!prefix.is_empty()).then(|| prefix.parse::<u64>()) {
        Some(Ok(num)) => (num, rest),
        _ => (u64::MAX, trimmed),
    }
}

fn format_log_entry_key(name: &str) -> (&str, u64, &str, bool) {
    if let Some((job, file)) = name.split_once('/') {
        let (num, step) = strip_step_prefix(file);
        (job, num, step, true)
    } else {
        let (num, step) = strip_step_prefix(name);
        (step, num, "", false)
    }
}

fn emit_run_logs_bytes(bytes: &[u8], out: &mut dyn Write) -> Res {
    if !bytes.starts_with(b"PK\x03\x04") {
        let plain = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        out.write_all(plain)?;
        return Ok(());
    }

    let entries = read_zip_entries(bytes).map_err(Fail::Api)?;
    let has_nested = entries.iter().any(|(name, _)| name.contains('/'));
    let mut filtered: Vec<(String, Vec<u8>)> = entries
        .into_iter()
        .filter(|(name, _)| !has_nested || name.contains('/'))
        .collect();

    filtered.sort_by(|a, b| {
        let ka = format_log_entry_key(&a.0);
        let kb = format_log_entry_key(&b.0);
        (ka.0, ka.1, ka.2).cmp(&(kb.0, kb.1, kb.2))
    });

    for (name, content) in filtered {
        let (job, _, step, nested) = format_log_entry_key(&name);
        let text = String::from_utf8_lossy(&content);
        let text = text.strip_prefix('\u{feff}').unwrap_or(text.as_ref());
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if nested {
                writeln!(out, "{job}\t{step}\t{line}")?;
            } else {
                writeln!(out, "{job}\t{line}")?;
            }
        }
    }
    Ok(())
}

fn is_failed_job(job: &Value) -> bool {
    let conclusion = s(job, "conclusion");
    if matches!(
        conclusion,
        "failure" | "timed_out" | "startup_failure" | "action_required"
    ) {
        return true;
    }
    if let Some(steps) = job.get("steps").and_then(Value::as_array) {
        return steps.iter().any(|step| s(step, "conclusion") == "failure");
    }
    false
}

fn emit_failed_run_logs(ctx: &Ctx, o: &str, r: &str, id: &str, out: &mut dyn Write) -> Res {
    let jobs_path = format!("/repos/{o}/{r}/actions/runs/{}/jobs?per_page=100", enc(id));
    let jobs_resp = ctx.api("GET", &jobs_path, None);
    let jobs = jobs_resp
        .as_ref()
        .ok()
        .and_then(|v| v.get("jobs"))
        .and_then(Value::as_array);
    if let Some(jobs) = jobs {
        for job in jobs {
            if !is_failed_job(job) {
                continue;
            }
            let job_id = n(job, "id");
            let job_name = s(job, "name");
            let bytes = ctx.raw(
                "GET",
                &format!("/repos/{o}/{r}/actions/jobs/{job_id}/logs"),
                None,
                "application/octet-stream",
                "*/*",
            )?;
            if bytes.starts_with(b"PK\x03\x04") {
                emit_run_logs_bytes(&bytes, out)?;
            } else {
                let text = String::from_utf8_lossy(&bytes);
                let text = text.strip_prefix('\u{feff}').unwrap_or(text.as_ref());
                for line in text.lines() {
                    let line = line.strip_suffix('\r').unwrap_or(line);
                    writeln!(out, "{job_name}\t{line}")?;
                }
            }
        }
        return Ok(());
    }

    let bytes = ctx.raw(
        "GET",
        &format!("/repos/{o}/{r}/actions/runs/{}/logs", enc(id)),
        None,
        "application/octet-stream",
        "*/*",
    )?;
    emit_run_logs_bytes(&bytes, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use x25519_dalek::{PublicKey, StaticSecret};

    fn make_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in entries {
            let crc = crc32fast::hash(data);
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn zip_slip_paths_are_rejected_fail_closed() {
        for bad in [
            "../evil.txt",
            "a/../../evil.txt",
            "/etc/passwd",
            "a\\..\\evil.txt",
            "C:evil.txt",
            "",
        ] {
            assert!(
                validate_archive_entry_path(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        let evil_zip = make_stored_zip(&[("../escape.txt", b"pwn")]);
        let dir = std::env::temp_dir().join(format!("arks-zip-slip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(extract_zip_safe(&evil_zip, &dir).is_err());
        assert!(!dir.parent().unwrap().join("escape.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn actions_rest_fixture_workflow_run_cache_variable_and_sealed_secret() {
        let sk = StaticSecret::random();
        let pk_b64 = B64.encode(PublicKey::from(&sk).as_bytes());
        let received_secret: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let received_srv = Arc::clone(&received_secret);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = crate::http_min::read_http_request(&mut stream).unwrap();
                let (status, body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", p) if p.starts_with("/repos/o/r/actions/workflows") => (
                        200,
                        json!({"workflows": [{"id": 10, "name": "CI", "state": "active"}]}).to_string(),
                    ),
                    ("GET", p) if p.starts_with("/repos/o/r/actions/runs/42") => (
                        200,
                        json!({"id": 42, "run_number": 7, "name": "CI", "status": "completed", "conclusion": "success"}).to_string(),
                    ),
                    ("GET", p) if p.starts_with("/repos/o/r/actions/caches") => (
                        200,
                        json!({"actions_caches": [{"id": 99, "key": "cargo-1", "size_in_bytes": 1024, "ref": "refs/heads/main"}]}).to_string(),
                    ),
                    ("PATCH", "/repos/o/r/actions/variables/FOO") => {
                        (404, json!({"message": "Not Found"}).to_string())
                    }
                    ("POST", "/repos/o/r/actions/variables") => (201, String::new()),
                    ("GET", "/repos/o/r/actions/secrets/public-key") => (
                        200,
                        json!({"key_id": "k1", "key": pk_b64}).to_string(),
                    ),
                    ("PUT", "/repos/o/r/actions/secrets/API_KEY") => {
                        let v: Value = serde_json::from_slice(&req.body).unwrap();
                        assert_eq!(v["key_id"], "k1");
                        let raw = B64.decode(v["encrypted_value"].as_str().unwrap()).unwrap();
                        let plain = String::from_utf8(
                            crate::sealed_box::unseal_raw(&sk, &raw).unwrap(),
                        )
                        .unwrap();
                        *received_srv.lock().unwrap() = Some(plain);
                        (201, String::new())
                    }
                    (m, p) => panic!("unexpected fixture request {m} {p}"),
                };
                crate::http_min::write_http_response(
                    &mut stream,
                    status,
                    "OK",
                    "application/json",
                    body.as_bytes(),
                )
                .unwrap();
            }
        });

        let ctx = Ctx {
            base: format!("http://{addr}"),
            token: Some("tok".into()),
            default_repo: Some("o/r".into()),
        };
        let mut out = Vec::new();
        workflow(&ctx, &["list".into()], &mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("CI\tactive\t10"));

        out.clear();
        run(
            &ctx,
            &["watch".into(), "42".into(), "-i".into(), "0".into()],
            &mut out,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("success"));

        out.clear();
        cache(&ctx, &["list".into()], &mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("cargo-1"));

        out.clear();
        variable(
            &ctx,
            &["set".into(), "FOO".into(), "-b".into(), "bar".into()],
            &mut out,
        )
        .unwrap();
        assert!(String::from_utf8_lossy(&out).contains("FOO"));

        out.clear();
        secret(
            &ctx,
            &[
                "set".into(),
                "API_KEY".into(),
                "-b".into(),
                "top-secret-42".into(),
            ],
            &mut out,
        )
        .unwrap();
        srv.join().unwrap();
        assert_eq!(
            received_secret.lock().unwrap().as_deref(),
            Some("top-secret-42")
        );
    }

    #[test]
    fn run_list_json_projects_gh_camel_case_fields_and_local_forge_serves_actions_runs() {
        let dir =
            std::env::temp_dir().join(format!("arks-hub-actions-runs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = crate::store::HubStore::open(&dir).unwrap();
        let repo: crate::store::Repo = serde_json::from_value(json!({
            "id": 1,
            "owner": "local",
            "name": "dogfood",
            "description": "",
            "private": false,
            "default_branch": "v1.0"
        }))
        .unwrap();
        st.db.repos.push(repo);
        st.save().unwrap();

        // Unknown repo returns 404.
        let req_404 = crate::forge::Req {
            method: "GET",
            path: "/repos/local/missing/actions/runs",
            query: "",
            body: &[],
            accept: "application/json",
            content_type: "application/json",
        };
        let (code, _) = crate::forge::actions::route(&mut st, &req_404)
            .unwrap()
            .unwrap();
        assert_eq!(code, 404);

        // Existing repo with 0 runs returns 200 with empty workflow_runs array.
        let req_empty = crate::forge::Req {
            method: "GET",
            path: "/repos/local/dogfood/actions/runs",
            query: "branch=v1.0&per_page=15",
            body: &[],
            accept: "application/json",
            content_type: "application/json",
        };
        let (code, body) = crate::forge::actions::route(&mut st, &req_empty)
            .unwrap()
            .unwrap();
        assert_eq!(code, 200);
        assert_eq!(body["total_count"], 0);
        assert_eq!(body["workflow_runs"], json!([]));

        // Seed a run via POST and verify GET filtering + gh --json field projection.
        let post_body = serde_json::to_vec(&json!({
            "name": "CI",
            "head_branch": "v1.0",
            "head_sha": "abc1234",
            "status": "completed",
            "conclusion": "success",
            "event": "push"
        }))
        .unwrap();
        let req_post = crate::forge::Req {
            method: "POST",
            path: "/repos/local/dogfood/actions/runs",
            query: "",
            body: &post_body,
            accept: "application/json",
            content_type: "application/json",
        };
        let (code, _) = crate::forge::actions::route(&mut st, &req_post)
            .unwrap()
            .unwrap();
        assert_eq!(code, 201);

        let (code, listed) = crate::forge::actions::route(&mut st, &req_empty)
            .unwrap()
            .unwrap();
        assert_eq!(code, 200);
        let items = listed["workflow_runs"].as_array().unwrap();
        assert_eq!(items.len(), 1);

        let raw: Vec<String> = ["--json", "workflowName,headSha,status,conclusion,createdAt"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let a = Args::parse(&raw, &["--json", "-q", "--jq", "-t", "--template"], &[]).unwrap();
        let mut out = Vec::new();
        assert!(emit_run_if_json(&a, items, &mut out).unwrap());
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        let row = &parsed.as_array().unwrap()[0];
        assert_eq!(row["workflowName"], "CI");
        assert_eq!(row["headSha"], "abc1234");
        assert_eq!(row["status"], "completed");
        assert_eq!(row["conclusion"], "success");
        assert!(row["createdAt"].as_str().unwrap().ends_with('Z'));
        assert!(row.get("head_branch").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_deflated_dd_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::DeflateEncoder;

        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, plain) in entries {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(plain).unwrap();
            let comp = enc.finish().unwrap();
            let crc = crc32fast::hash(plain);
            let local_off = out.len() as u32;

            // Local header with flag bit 3 (data descriptor) and 0 sizes in header.
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0008u16.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes()); // deflate
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&comp);
            // Data descriptor (signature + crc + comp + uncomp)
            out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(plain.len() as u32).to_le_bytes());

            // Central Directory entry carries authoritative sizes & local_off
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0x0008u16.to_le_bytes());
            cd.extend_from_slice(&8u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(plain.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }

        let cd_off = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn run_view_log_decodes_deflated_data_descriptor_zip_and_deduplicates_top_level_summary() {
        let zip = make_deflated_dd_zip(&[
            ("0_build.txt", b"\xef\xbb\xbfduplicate summary line\n"),
            ("build/10_Post.txt", b"\xef\xbb\xbfcleanup ok\n"),
            (
                "build/2_Run.txt",
                b"\xef\xbb\xbfstep two line 1\r\nstep two line 2\n",
            ),
        ]);
        let mut out = Vec::new();
        emit_run_logs_bytes(&zip, &mut out).unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert_eq!(
            rendered,
            "build\tRun\tstep two line 1\nbuild\tRun\tstep two line 2\nbuild\tPost\tcleanup ok\n"
        );
    }

    #[test]
    fn run_view_log_passes_through_plain_text_unchanged() {
        let mut out = Vec::new();
        emit_run_logs_bytes(b"\xef\xbb\xbfplain log line\n", &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "plain log line\n");
    }

    #[test]
    fn run_view_log_failed_filters_to_failed_jobs_via_jobs_api() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = crate::http_min::read_http_request(&mut stream).unwrap();
                let (status, body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", p) if p.starts_with("/repos/o/r/actions/runs/42/jobs") => (
                        200,
                        json!({
                            "total_count": 2,
                            "jobs": [
                                {"id": 10, "name": "ok-job", "conclusion": "success", "steps": []},
                                {"id": 20, "name": "broken-job", "conclusion": "failure", "steps": []}
                            ]
                        })
                        .to_string(),
                    ),
                    ("GET", "/repos/o/r/actions/jobs/20/logs") => (
                        200,
                        "\u{feff}FAIL: test assertion\r\nsecond line\n".to_string(),
                    ),
                    (m, p) => panic!("unexpected fixture request {m} {p}"),
                };
                let ctype = if body.starts_with('{') {
                    "application/json"
                } else {
                    "text/plain; charset=utf-8"
                };
                crate::http_min::write_http_response(
                    &mut stream,
                    status,
                    "OK",
                    ctype,
                    body.as_bytes(),
                )
                .unwrap();
            }
        });

        let ctx = Ctx {
            base: format!("http://{addr}"),
            token: Some("tok".into()),
            default_repo: Some("o/r".into()),
        };
        let mut out = Vec::new();
        run(
            &ctx,
            &["view".into(), "42".into(), "--log-failed".into()],
            &mut out,
        )
        .unwrap();
        let rendered = String::from_utf8(out).unwrap();
        assert_eq!(
            rendered,
            "broken-job\tFAIL: test assertion\nbroken-job\tsecond line\n"
        );
        srv.join().unwrap();
    }

    #[test]
    fn run_view_json_jobs_fetches_and_projects_gh_camel_case_jobs() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = crate::http_min::read_http_request(&mut stream).unwrap();
                let (status, body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", "/repos/o/r/actions/runs/42") => (
                        200,
                        json!({
                            "id": 42,
                            "run_number": 9,
                            "name": "CI",
                            "status": "completed",
                            "conclusion": "success"
                        })
                        .to_string(),
                    ),
                    ("GET", p) if p.starts_with("/repos/o/r/actions/runs/42/jobs") => (
                        200,
                        json!({
                            "total_count": 1,
                            "jobs": [{
                                "id": 501,
                                "name": "test (ubuntu-24.04)",
                                "status": "completed",
                                "conclusion": "success",
                                "started_at": "2026-12-04T00:00:00Z",
                                "completed_at": "2026-12-04T00:01:00Z",
                                "html_url": "https://github.com/o/r/actions/runs/42/job/501",
                                "steps": [{
                                    "name": "Run cargo test",
                                    "status": "completed",
                                    "conclusion": "success",
                                    "number": 3,
                                    "started_at": "2026-12-04T00:00:10Z",
                                    "completed_at": "2026-12-04T00:00:55Z"
                                }]
                            }]
                        })
                        .to_string(),
                    ),
                    (m, p) => panic!("unexpected fixture request {m} {p}"),
                };
                crate::http_min::write_http_response(
                    &mut stream,
                    status,
                    "OK",
                    "application/json",
                    body.as_bytes(),
                )
                .unwrap();
            }
        });

        let ctx = Ctx {
            base: format!("http://{addr}"),
            token: Some("tok".into()),
            default_repo: Some("o/r".into()),
        };
        let mut out = Vec::new();
        run(
            &ctx,
            &[
                "view".into(),
                "42".into(),
                "--json".into(),
                "status,conclusion,jobs".into(),
            ],
            &mut out,
        )
        .unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["status"], "completed");
        assert_eq!(parsed["conclusion"], "success");
        let jobs = parsed["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0]["databaseId"], 501);
        assert_eq!(jobs[0]["name"], "test (ubuntu-24.04)");
        assert_eq!(jobs[0]["conclusion"], "success");
        assert_eq!(jobs[0]["steps"][0]["name"], "Run cargo test");
        assert_eq!(jobs[0]["steps"][0]["number"], 3);
        srv.join().unwrap();
    }

    #[test]
    fn org_secret_and_variable_set_send_visibility_and_selected_repository_ids() {
        let sk = StaticSecret::random();
        let pk_b64 = B64.encode(PublicKey::from(&sk).as_bytes());
        let seen_var: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let seen_sec: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let seen_var_srv = Arc::clone(&seen_var);
        let seen_sec_srv = Arc::clone(&seen_sec);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = crate::http_min::read_http_request(&mut stream).unwrap();
                let (status, body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", "/repos/acme/app1") => (200, json!({"id": 101}).to_string()),
                    ("GET", "/repos/acme/app2") => (200, json!({"id": 202}).to_string()),
                    ("PATCH", "/orgs/acme/actions/variables/ORG_VAR") => {
                        (404, json!({"message": "Not Found"}).to_string())
                    }
                    ("POST", "/orgs/acme/actions/variables") => {
                        *seen_var_srv.lock().unwrap() =
                            Some(serde_json::from_slice(&req.body).unwrap());
                        (201, String::new())
                    }
                    ("GET", "/orgs/acme/actions/secrets/public-key") => {
                        (200, json!({"key_id": "org-k1", "key": pk_b64}).to_string())
                    }
                    ("PUT", "/orgs/acme/actions/secrets/ORG_SEC") => {
                        *seen_sec_srv.lock().unwrap() =
                            Some(serde_json::from_slice(&req.body).unwrap());
                        (201, String::new())
                    }
                    (m, p) => panic!("unexpected fixture request {m} {p}"),
                };
                crate::http_min::write_http_response(
                    &mut stream,
                    status,
                    "OK",
                    "application/json",
                    body.as_bytes(),
                )
                .unwrap();
            }
        });

        let ctx = Ctx {
            base: format!("http://{addr}"),
            token: Some("tok".into()),
            default_repo: None,
        };
        let mut out = Vec::new();
        variable(
            &ctx,
            &[
                "set".into(),
                "ORG_VAR".into(),
                "--org".into(),
                "acme".into(),
                "--visibility".into(),
                "selected".into(),
                "--repos".into(),
                "app1,app2".into(),
                "-b".into(),
                "hello".into(),
            ],
            &mut out,
        )
        .unwrap();
        secret(
            &ctx,
            &[
                "set".into(),
                "ORG_SEC".into(),
                "--org".into(),
                "acme".into(),
                "--visibility".into(),
                "selected".into(),
                "--repos".into(),
                "app1".into(),
                "-b".into(),
                "topsecret".into(),
            ],
            &mut out,
        )
        .unwrap();
        srv.join().unwrap();

        let pv = seen_var.lock().unwrap().clone().unwrap();
        assert_eq!(pv["name"], "ORG_VAR");
        assert_eq!(pv["value"], "hello");
        assert_eq!(pv["visibility"], "selected");
        assert_eq!(pv["selected_repository_ids"], json!([101, 202]));

        let ps = seen_sec.lock().unwrap().clone().unwrap();
        assert_eq!(ps["key_id"], "org-k1");
        assert_eq!(ps["visibility"], "selected");
        assert_eq!(ps["selected_repository_ids"], json!([101]));
        let raw = B64.decode(ps["encrypted_value"].as_str().unwrap()).unwrap();
        let plain = String::from_utf8(crate::sealed_box::unseal_raw(&sk, &raw).unwrap()).unwrap();
        assert_eq!(plain, "topsecret");
    }
}
