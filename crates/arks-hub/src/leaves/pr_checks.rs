//! Pull-request status checks and check-run rollup (`arks pr checks` / `statusCheckRollup`).

use super::common::{is_http_404, upper};
use super::pr::{resolve, vals};
use super::{Args, Ctx, EXPORT, Fail, Res, arr, json_out, n, row, s, usage, web};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::Write;

const CHECK_FIELDS: &[&str] = &[
    "bucket",
    "completedAt",
    "description",
    "event",
    "link",
    "name",
    "startedAt",
    "state",
    "workflow",
];

fn bucket(state: &str) -> &'static str {
    match state {
        "success" => "pass",
        "failure" | "error" => "fail",
        _ => "pending",
    }
}

fn check_run_bucket(status: &str, conclusion: &str) -> &'static str {
    if status != "completed" {
        return "pending";
    }
    match conclusion {
        "success" => "pass",
        "skipped" | "neutral" => "skipping",
        "cancelled" => "cancel",
        _ => "fail",
    }
}

pub(super) struct CheckEntry {
    pub name: String,
    pub bucket: &'static str,
    pub description: String,
    pub link: String,
    pub elapsed: String,
    pub row: Map<String, Value>,
    pub rollup: Value,
}

fn elapsed_str(started_at: &str, completed_at: &str, is_pending: bool) -> String {
    if is_pending {
        return "0".into();
    }
    match (
        super::common::iso_secs(started_at),
        super::common::iso_secs(completed_at),
    ) {
        (Some(a), Some(b)) if b >= a => format!("{}s", b - a),
        _ => "0".into(),
    }
}

pub(super) fn fetch_checks(
    ctx: &Ctx,
    o: &str,
    r: &str,
    sha: &str,
) -> Result<Vec<CheckEntry>, Fail> {
    let seg_sha = super::common::seg(sha);
    let statuses = match ctx.get(&format!("/repos/{o}/{r}/commits/{seg_sha}/status")) {
        Ok(v) => arr(&v["statuses"]).to_vec(),
        Err(e) if is_http_404(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    let mut check_runs_raw: Vec<Value> = Vec::new();
    const MAX_CHECK_RUN_PAGES: usize = 10;
    for page in 1..=MAX_CHECK_RUN_PAGES {
        let path = if page == 1 {
            format!("/repos/{o}/{r}/commits/{seg_sha}/check-runs?per_page=100")
        } else {
            format!("/repos/{o}/{r}/commits/{seg_sha}/check-runs?per_page=100&page={page}")
        };
        let resp = match ctx.get(&path) {
            Ok(v) => v,
            Err(e) if is_http_404(&e) => break,
            Err(e) => return Err(e),
        };
        let batch = arr(&resp["check_runs"]);
        let batch_len = batch.len();
        check_runs_raw.extend(batch.iter().cloned());
        let total = resp["total_count"].as_u64().unwrap_or(0) as usize;
        if batch_len < 100 || (total > 0 && check_runs_raw.len() >= total) {
            break;
        }
    }

    // Deduplicate check runs by name keeping the highest numeric id (latest run).
    let mut deduped: Vec<Value> = Vec::with_capacity(check_runs_raw.len());
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for cr in check_runs_raw {
        let name = s(&cr, "name").to_string();
        if let Some(&idx) = by_name.get(&name) {
            if n(&cr, "id") >= n(&deduped[idx], "id") {
                deduped[idx] = cr;
            }
        } else {
            by_name.insert(name, deduped.len());
            deduped.push(cr);
        }
    }

    let mut entries = Vec::with_capacity(statuses.len() + deduped.len());
    for c in statuses {
        let name = s(&c, "context").to_string();
        let state = s(&c, "state");
        let b = bucket(state);
        let started_str = s(&c, "created_at");
        let completed_str = if state == "pending" {
            ""
        } else {
            s(&c, "updated_at")
        };
        let completed_at = if state == "pending" {
            Value::Null
        } else {
            c["updated_at"].clone()
        };
        let desc = s(&c, "description").to_string();
        let link = s(&c, "target_url").to_string();

        let mut m = Map::new();
        m.insert("bucket".into(), json!(b));
        m.insert("completedAt".into(), completed_at);
        m.insert("description".into(), c["description"].clone());
        m.insert("event".into(), json!(""));
        m.insert("link".into(), c["target_url"].clone());
        m.insert("name".into(), json!(name));
        m.insert("startedAt".into(), c["created_at"].clone());
        m.insert("state".into(), json!(upper(state)));
        m.insert("workflow".into(), json!(""));

        let rollup = json!({
            "__typename": "StatusContext",
            "context": name,
            "state": upper(state),
            "targetUrl": c["target_url"],
            "description": c["description"],
        });
        entries.push(CheckEntry {
            name,
            bucket: b,
            description: desc,
            link,
            elapsed: elapsed_str(started_str, completed_str, state == "pending"),
            row: m,
            rollup,
        });
    }

    for cr in deduped {
        let name = s(&cr, "name").to_string();
        let status = s(&cr, "status");
        let conclusion = s(&cr, "conclusion");
        let b = check_run_bucket(status, conclusion);
        let is_pending = status != "completed";
        let state_label = if is_pending {
            upper(if status.is_empty() { "pending" } else { status })
        } else {
            upper(if conclusion.is_empty() {
                status
            } else {
                conclusion
            })
        };
        let started_str = s(&cr, "started_at");
        let completed_str = if is_pending {
            ""
        } else {
            s(&cr, "completed_at")
        };
        let completed_at = if is_pending {
            Value::Null
        } else {
            cr["completed_at"].clone()
        };
        let desc = cr["output"]["title"]
            .as_str()
            .filter(|t| !t.is_empty())
            .or_else(|| cr["output"]["summary"].as_str().filter(|t| !t.is_empty()))
            .unwrap_or("")
            .to_string();
        let details = s(&cr, "details_url");
        let html = s(&cr, "html_url");
        let link = if !details.is_empty() { details } else { html }.to_string();
        let workflow = cr["check_suite"]["app"]["name"]
            .as_str()
            .or_else(|| cr["app"]["name"].as_str())
            .unwrap_or("")
            .to_string();

        let mut m = Map::new();
        m.insert("bucket".into(), json!(b));
        m.insert("completedAt".into(), completed_at.clone());
        m.insert("description".into(), json!(desc));
        m.insert("event".into(), json!(""));
        m.insert("link".into(), json!(link));
        m.insert("name".into(), json!(name));
        m.insert("startedAt".into(), cr["started_at"].clone());
        m.insert("state".into(), json!(state_label));
        m.insert("workflow".into(), json!(workflow));

        let rollup = json!({
            "__typename": "CheckRun",
            "name": name,
            "status": upper(status),
            "conclusion": if is_pending { Value::Null } else { json!(upper(conclusion)) },
            "detailsUrl": link,
            "startedAt": cr["started_at"],
            "completedAt": completed_at,
            "workflowName": workflow,
        });
        entries.push(CheckEntry {
            name,
            bucket: b,
            description: desc,
            link,
            elapsed: elapsed_str(started_str, completed_str, is_pending),
            row: m,
            rollup,
        });
    }

    Ok(entries)
}

pub(super) fn checks(ctx: &Ctx, raw: &[String], out: &mut dyn Write) -> Res {
    let a = Args::parse(
        raw,
        &[vals(&["-i", "--interval"]), EXPORT.to_vec()].concat(),
        &["--fail-fast", "--required", "--watch", "-w", "--web"],
    )?;
    let interval: u64 = match a.get(&["-i", "--interval"]) {
        Some(i) => i.parse().map_err(|_| {
            Fail::Usage(format!(
                "invalid argument {i:?} for \"-i, --interval\" flag"
            ))
        })?,
        None => 10,
    };
    if a.has(&["--fail-fast"]) && !a.has(&["--watch"]) {
        return usage("cannot use `--fail-fast` flag without `--watch` flag");
    }
    if a.get(&["-i", "--interval"]).is_some() && !a.has(&["--watch"]) {
        return usage("cannot use `--interval` flag without `--watch` flag");
    }
    let ((o, r), p) = resolve(ctx, &a, a.positionals().first().copied())?;
    let num = n(&p, "number");
    if a.has(&["-w", "--web"]) {
        return web(out, &ctx.web_url(&format!("/{o}/{r}/pull/{num}/checks")));
    }
    let required: Vec<String> = if a.has(&["--required"]) {
        let base_ref = super::common::seg(s(&p["base"], "ref"));
        let rules = ctx.get(&format!("/repos/{o}/{r}/rules/branches/{base_ref}"))?;
        arr(&rules)
            .iter()
            .filter(|x| s(x, "type") == "required_status_checks")
            .flat_map(|x| {
                arr(&x["parameters"]["required_status_checks"])
                    .iter()
                    .map(|c| s(c, "context").to_string())
                    .collect::<Vec<_>>()
            })
            .collect()
    } else {
        Vec::new()
    };
    let sha = p["head"]["sha"]
        .as_str()
        .unwrap_or_else(|| s(&p["head"], "ref"))
        .to_string();
    loop {
        let mut list = fetch_checks(ctx, &o, &r, &sha)?;
        if a.has(&["--required"]) {
            list.retain(|c| required.iter().any(|q| q == &c.name));
            for q in &required {
                if !list.iter().any(|c| &c.name == q) {
                    let mut m = Map::new();
                    m.insert("bucket".into(), json!("pending"));
                    m.insert("completedAt".into(), Value::Null);
                    m.insert(
                        "description".into(),
                        json!("Expected — waiting for status to be reported"),
                    );
                    m.insert("event".into(), json!(""));
                    m.insert("link".into(), json!(""));
                    m.insert("name".into(), json!(q));
                    m.insert("startedAt".into(), Value::Null);
                    m.insert("state".into(), json!("PENDING"));
                    m.insert("workflow".into(), json!(""));
                    list.push(CheckEntry {
                        name: q.clone(),
                        bucket: "pending",
                        description: "Expected — waiting for status to be reported".into(),
                        link: String::new(),
                        elapsed: "0".into(),
                        row: m,
                        rollup: json!({
                            "__typename": "StatusContext",
                            "context": q,
                            "state": "PENDING",
                            "targetUrl": "",
                            "description": "Expected — waiting for status to be reported",
                        }),
                    });
                }
            }
        }
        if list.is_empty() {
            if a.has(&["--required"]) {
                return Err(Fail::Api(format!(
                    "no required checks reported on the '{}' branch",
                    s(&p["head"], "ref")
                )));
            }
            return Err(Fail::Api(format!(
                "no checks reported on the '{}' branch",
                s(&p["head"], "ref")
            )));
        }
        let rows: Vec<Map<String, Value>> = list.iter().map(|e| e.row.clone()).collect();
        let failed = list
            .iter()
            .filter(|e| matches!(e.bucket, "fail" | "cancel"))
            .count();
        let pending = list.iter().filter(|e| e.bucket == "pending").count();
        let watching =
            a.has(&["--watch"]) && pending > 0 && !(a.has(&["--fail-fast"]) && failed > 0);
        if !watching {
            if json_out(out, &a, &rows, CHECK_FIELDS, false)? {
                return Ok(());
            }
            for e in &list {
                row(
                    out,
                    &[&e.name, e.bucket, &e.elapsed, &e.link, &e.description],
                )?;
            }
            return if failed > 0 {
                Err(Fail::Exit(1))
            } else if pending > 0 {
                Err(Fail::Exit(8))
            } else {
                Ok(())
            };
        }
        std::thread::sleep(std::time::Duration::from_secs(interval.max(1)));
    }
}
