//! `arks gc` / `repack` / `maintenance` — Fs-3 lease-honest consolidation.
//!
//! Primary: <https://git-scm.com/docs/git-gc>, <https://git-scm.com/docs/git-repack>
//! Lease: `maint:gc` ([[sot:root/lease-concurrency-intent]]); lease ≠ skip Git locks.
//! `gc --prune=now` prunes like stock git (argv symmetry ladder rung A2).

// Windows does not delete a pack that a program has open.
#[cfg(all(test, unix))]
mod beside_another_program;

use crate::cmd::plumbing_ext::{flush_setting, moment, old_packs, refuse_damaged_index};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_lease::{DurableLeaseStore, LeaseError, maint_scope};
use arks_object::{ObjectKind, RawObject};
use arks_oid::{Oid, OidHashMap, OidHashSet, OidPrefixBuildHasher};
use arks_pack::{NameHashVersion, PackIndex, PackIndexView};
use arks_store::ObjectStore;
use arks_store::pack_files::{PackContent, clear_leftovers, place_pack, place_whole, remove_pack};
use std::collections::HashSet;
use std::fs;
use std::time::{Duration, SystemTime};

const UNUSABLE_INDEX: &str = "cannot open pack index";
const HOLDER: &str = "arks-maint";
const TTL_SECS: u64 = 120;

/// `arks gc [--aggressive] [--auto] [--[no-]detach] [--quiet] [--prune=<date> | --no-prune]
/// [--force] [--keep-largest-pack] [--[no-]cruft] [--max-cruft-size=<n>]`.
///
/// Runs `pack-refs --all`, an all-in-one repack of everything reachable from
/// refs, reflogs and the index (loose copies removed, unreachable packed
/// objects turned loose) and `prune --expire <date>` (default
/// `gc.pruneExpire`, else 2.weeks.ago). Unreachable recent objects stay
/// loose; cruft packs are not written.
pub fn cmd_gc(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
    const SPEC: &[OptDef] = &[
        o("quiet", 'q', No, true),
        o("prune", ' ', Opt, true),
        o("cruft", ' ', No, true),
        o("max-cruft-size", ' ', Req, true),
        o("aggressive", ' ', No, true),
        o("auto", ' ', No, true),
        o("force", ' ', No, true),
        o("keep-largest-pack", ' ', No, true),
        o("detach", ' ', No, true),
    ];
    let items = opt_parse::parse("gc", args, SPEC, opt_parse::Mode::default())?;
    if !items.operands().is_empty() {
        return Err(CliError::Exit(129, "usage: git gc [<options>]".into()));
    }
    let repo = open_repo()?;
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    if items.on("auto") {
        // gc.auto threshold: run only with more loose objects than the limit
        // (git estimates from objects/17; the full count is used here).
        let limit: usize = cfg
            .get("gc.auto")
            .and_then(|v| v.parse().ok())
            .unwrap_or(6700);
        let loose = crate::cmd::plumbing_ext::loose_objects(&repo).len();
        if limit == 0 || loose <= limit {
            return Ok(());
        }
    }
    // --prune: last of --prune[=<date>] / --no-prune; bare --prune keeps the default.
    let mut expire: Option<String> = Some(
        cfg.get("gc.pruneexpire")
            .unwrap_or_else(|| "2.weeks.ago".into()),
    );
    for (_, value, neg) in items.opts().filter(|(key, _, _)| *key == "prune") {
        if neg {
            expire = None;
        } else if let Some(v) = value {
            expire = Some(v.to_string());
        }
    }
    let cutoff =
        match &expire {
            Some(v) if v == "never" => None,
            Some(v) => Some(crate::cmd::config::expiry_date(v).ok_or_else(|| {
                CliError::fatal(format!("failed to parse prune expiry value {v}"))
            })?),
            None => None,
        };
    if expire.as_deref() == Some("now") {
        // Environment-specific refusals kept from the concurrency register:
        // pruning everything at once is unsafe for these layouts.
        let common = repo.common_dir();
        if common.join("objects/info/filters").is_file() {
            return Err(CliError::Msg(
                "gc --prune=now refused (CORR-004): aggressive prune on partial/filtered clone risks dropping lazily-needed objects".into(),
            ));
        }
        if fs::read_dir(common.join("refs/replace")).is_ok_and(|mut rd| rd.next().is_some()) {
            return Err(CliError::Msg(
                "gc --prune=now refused (CORR-007): replace-refs targets must not be pruned while replace refs live".into(),
            ));
        }
        if common.join("objects/info/alternates").is_file() {
            return Err(CliError::Msg(
                "gc --prune=now refused (CORR-006 / OBJ-006): alternates borrowers race with donor prune; do not prune shared alternate ODBs under live borrowers".into(),
            ));
        }
    }
    refuse_damaged_index(&repo, UNUSABLE_INDEX)?;
    // `gc` starts with `reflog expire --all` (git-gc(1)).
    crate::cmd::reflog_expire::expire_for_gc(&repo)?;
    drop(repo);
    if let Ok(mut repo_k) = open_repo() {
        let _ = crate::cmd::kinetic::mode::compact_kinetic_if_enabled(&mut repo_k);
    }
    if cfg.get("gc.packrefs").as_deref() != Some("false") {
        crate::cmd::pack_refs::cmd_pack_refs(&["--all".to_string(), "--prune".to_string()])?;
    }
    run_repack(&RepackOpts {
        all: true,
        // With `now`, what nothing uses goes with the old packs.
        loosen_unreachable: expire.as_deref() != Some("now"),
        delete: true,
        quiet: true,
        keep_largest: items.on("keep-largest-pack")
            || cfg.get("gc.biggestpackthreshold").is_some_and(|v| v != "0"),
        ..RepackOpts::default()
    })?;
    if let Some(cut) = cutoff {
        let repo = open_repo()?;
        clear_leftovers(repo.store().objects_dir(), unix_time(cut));
        // First the loose objects, then what is reachable: an object that another program
        // writes meanwhile is not in the list.
        let loose = crate::cmd::plumbing_ext::loose_objects(&repo);
        moment::reached("loose objects listed");
        let reachable = crate::cmd::plumbing_ext::reachable_all(&repo, &[])?;
        for (oid, path) in loose {
            if reachable.contains(&oid) {
                continue;
            }
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if mtime <= cut {
                let _ = fs::remove_file(&path);
                if let Some(dir) = path.parent() {
                    let _ = fs::remove_dir(dir);
                }
            }
        }
    }
    Ok(())
}

/// `arks repack [-a] [-A] [-d] [-f] [-F] [-l] [-n] [-q] [-b] [-m] [--window=<n>]
/// [--depth=<n>] [--threads=<n>] [--keep-pack=<pack-name>] [--cruft] ...`.
///
/// Without `-a`/`-A` the loose reachable objects go into one new pack. With
/// `-a`/`-A` everything reachable (refs, reflogs, index) goes into one pack;
/// `-d` then removes the old packs (`.keep` and `--keep-pack` ones excepted)
/// and loose copies, `-A` (or `--cruft`) turns unreachable packed objects
/// loose and `-k` keeps them in the new pack. Packs use `OBJ_OFS_DELTA`
/// compression honoring `--window`, `--depth`, and `--threads`.
pub fn cmd_repack(args: &[String]) -> CliResult<()> {
    use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
    const SPEC: &[OptDef] = &[
        o("-a", 'a', No, false),
        o("-A", 'A', No, false),
        o("cruft", ' ', No, true),
        o("cruft-expiration", ' ', Req, true),
        o("max-cruft-size", ' ', Req, true),
        o("-d", 'd', No, false),
        o("-f", 'f', No, false),
        o("-F", 'F', No, false),
        o("-n", 'n', No, false),
        o("quiet", 'q', No, true),
        o("local", 'l', No, true),
        o("write-bitmap-index", 'b', No, true),
        o("delta-islands", 'i', No, true),
        o("unpack-unreachable", ' ', Req, true),
        o("keep-unreachable", 'k', No, true),
        o("window", ' ', Req, true),
        o("window-memory", ' ', Req, true),
        o("depth", ' ', Req, true),
        o("threads", ' ', Req, true),
        o("max-pack-size", ' ', Req, true),
        o("filter", ' ', Req, true),
        o("pack-kept-objects", ' ', No, true),
        o("keep-pack", ' ', Req, true),
        o("geometric", 'g', Req, true),
        o("write-midx", 'm', No, true),
        o("expire-to", ' ', Req, true),
        o("filter-to", ' ', Req, true),
        o("name-hash-version", ' ', Req, false),
    ];
    // Positional arguments are accepted and ignored, as in stock git.
    let items = opt_parse::parse("repack", args, SPEC, opt_parse::Mode::default())?;
    let on = |n: &str| items.on(n);
    let keep_packs = items.values("keep-pack");
    let cruft = on("cruft");
    // These look at the objects that nothing uses as well.
    let looks_at_all = on("-A")
        || cruft
        || on("keep-unreachable")
        || items.value("unpack-unreachable").is_some()
        || items.value("geometric").is_some();
    if on("-d") && looks_at_all {
        refuse_damaged_index(&open_repo()?, UNUSABLE_INDEX)?;
    }
    let parse_usize = |k: &str| items.value(k).and_then(|v| v.parse::<usize>().ok());
    let name_hash_version = match items.value("name-hash-version") {
        Some(v) => Some(crate::cmd::pack_objects::parse_name_hash_version(&v)?),
        None => None,
    };
    run_repack(&RepackOpts {
        all: on("-a") || on("-A") || cruft,
        loosen_unreachable: (on("-A") || cruft) && !on("keep-unreachable"),
        keep_unreachable: on("keep-unreachable"),
        delete: on("-d"),
        quiet: on("quiet"),
        pack_kept: on("pack-kept-objects"),
        keep_packs,
        keep_largest: false,
        no_reuse_delta: on("-f"),
        no_reuse_object: on("-F"),
        write_bitmap: on("write-bitmap-index"),
        write_midx: on("write-midx"),
        name_hash_version,
        window: parse_usize("window"),
        depth: parse_usize("depth"),
        threads: parse_usize("threads"),
    })
}

const MAINTENANCE_USAGE: &str = "\
usage: arks maintenance <subcommand> [<options>]

SUBCOMMANDS:
  run [--auto] [--quiet] [--schedule=<hourly|daily|weekly>] [--task=<task>]...
  register [--config-file=<path>]
  unregister [--config-file=<path>] [--force]
  start [--scheduler=<auto|crontab|systemd-timer|launchd|schtasks>]
  stop
  gc-journal [--retain <N>] [--json]

TASKS: gc, commit-graph, prefetch, loose-objects, incremental-repack, pack-refs, kinetic-gc
";

pub fn cmd_maintenance(args: &[String]) -> CliResult<()> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{MAINTENANCE_USAGE}");
        return Ok(());
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "run" => cmd_maintenance_run(rest),
        "register" => cmd_maintenance_register(rest),
        "unregister" => cmd_maintenance_unregister(rest),
        "start" => cmd_maintenance_start(rest),
        "stop" => cmd_maintenance_stop(rest),
        "gc-journal" => crate::cmd::kinetic::mode::run_gc_journal_cmd(rest),
        other => Err(CliError::Exit(
            129,
            format!(
                "maintenance: unknown subcommand {other:?} (expected run|register|unregister|start|stop|gc-journal)"
            ),
        )),
    }
}

fn cmd_maintenance_run(args: &[String]) -> CliResult<()> {
    let mut quiet = false;
    let mut auto = false;
    let mut schedule: Option<String> = None;
    let mut tasks: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-q" | "--quiet" => {
                quiet = true;
                i += 1;
            }
            "--auto" => {
                auto = true;
                i += 1;
            }
            "--schedule" => {
                let v = args.get(i + 1).ok_or_else(|| {
                    CliError::Usage("maintenance run: --schedule requires a value".into())
                })?;
                schedule = Some(v.clone());
                i += 2;
            }
            "--task" => {
                let v = args.get(i + 1).ok_or_else(|| {
                    CliError::Usage("maintenance run: --task requires a value".into())
                })?;
                tasks.push(v.clone());
                i += 2;
            }
            _ if a.starts_with("--schedule=") => {
                schedule = Some(a["--schedule=".len()..].to_string());
                i += 1;
            }
            _ if a.starts_with("--task=") => {
                tasks.push(a["--task=".len()..].to_string());
                i += 1;
            }
            _ => {
                return Err(CliError::Usage(format!(
                    "maintenance run: unknown option {a:?}"
                )));
            }
        }
    }
    if auto && schedule.is_some() {
        return Err(CliError::Usage(
            "maintenance run: --auto and --schedule cannot be combined".into(),
        ));
    }

    let repo = open_repo()?;
    // MAINT-005 (M20 Cx-7): commit-graph / concurrent maintenance task refuse.
    // Cite: https://git-scm.com/docs/git-maintenance + commit-graph
    let cg_lock = repo.common_dir().join("objects/info/commit-graph.lock");
    let cg_lock_alt = repo.git_dir().join("commit-graph.lock");
    let maint_lock = repo.common_dir().join("maintenance.lock");
    if cg_lock.is_file() || cg_lock_alt.is_file() || maint_lock.is_file() {
        let p = if cg_lock.is_file() {
            cg_lock
        } else if cg_lock_alt.is_file() {
            cg_lock_alt
        } else {
            maint_lock
        };
        return Err(CliError::Msg(format!(
            "{} (MAINT-005 — concurrent maintenance / commit-graph verify-vs-rewrite refuse; lease ≠ skip)",
            p.display()
        )));
    }
    // PACK-005 (M20 Cx-7): cruft/.keep under maintenance honesty refuse when cruft lock held.
    let pack_dir = repo.common_dir().join("objects/pack");
    if pack_dir.is_dir()
        && let Ok(rd) = fs::read_dir(&pack_dir)
    {
        let cruft_lock = rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.contains("cruft") && n.ends_with(".lock")
        });
        if cruft_lock {
            return Err(CliError::Msg(
                    "PACK-005 — cruft pack lock under objects/pack; refuse overlapping maintenance vs cruft writers".into(),
                ));
        }
    }
    // MAINT-006 (M20 Cx-8): incremental MIDX under pack add.
    let midx_lock = pack_dir.join("multi-pack-index.lock");
    if midx_lock.is_file() {
        return Err(CliError::Msg(format!(
            "{} (MAINT-006 — incremental multi-pack-index under pack add refuse; serialize midx vs fetch)",
            midx_lock.display()
        )));
    }

    // Resolve default task list from --schedule when --task is not explicitly passed.
    if tasks.is_empty() {
        tasks = match schedule.as_deref() {
            Some("hourly") => vec!["commit-graph".into()],
            Some("daily") => vec!["loose-objects".into(), "incremental-repack".into()],
            Some("weekly") => vec!["pack-refs".into()],
            Some(other) => {
                return Err(CliError::Usage(format!(
                    "maintenance run: invalid --schedule {other:?} (expected hourly|daily|weekly)"
                )));
            }
            None => vec!["gc".into()],
        };
    }

    for t in &tasks {
        if !matches!(
            t.as_str(),
            "gc" | "commit-graph"
                | "prefetch"
                | "loose-objects"
                | "incremental-repack"
                | "pack-refs"
                | "kinetic-gc"
        ) {
            return Err(CliError::Usage(format!(
                "maintenance run: unknown task {t:?}"
            )));
        }
    }

    // Acquire maintenance.lock for the duration of task execution.
    struct LockGuard(std::path::PathBuf);
    impl Drop for LockGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _guard = {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        let mut f = opts
            .open(&maint_lock)
            .map_err(|e| CliError::Msg(format!("maintenance.lock acquire failed: {e}")))?;
        use std::io::Write as _;
        let _ = writeln!(f, "{}", std::process::id());
        LockGuard(maint_lock)
    };
    drop(repo);

    for task in &tasks {
        match task.as_str() {
            "gc" => {
                if let Ok(mut rk) = open_repo() {
                    let _ = crate::cmd::kinetic::mode::compact_kinetic_if_enabled(&mut rk);
                }
                repack_for_task(task)?;
            }
            "commit-graph" => {
                let mut cg_args = vec!["write".to_string(), "--reachable".to_string()];
                if quiet {
                    cg_args.push("--no-progress".to_string());
                }
                crate::cmd::commit_graph::cmd_commit_graph(&cg_args)?;
            }
            "loose-objects" => {
                if let Ok(mut rk) = open_repo() {
                    let _ = crate::cmd::kinetic::mode::compact_kinetic_if_enabled(&mut rk);
                }
                repack_for_task(task)?;
            }
            "incremental-repack" => {
                repack_for_task(task)?;
                let has_packs = fs::read_dir(&pack_dir).is_ok_and(|rd| {
                    rd.flatten()
                        .any(|e| e.file_name().to_string_lossy().ends_with(".idx"))
                });
                if has_packs {
                    crate::cmd::midx::cmd_multi_pack_index(&["write".to_string()])?;
                    let _ = crate::cmd::midx::cmd_multi_pack_index(&["expire".to_string()]);
                }
            }
            "pack-refs" => {
                let mut r = open_repo()?;
                let _ = crate::cmd::kinetic::mode::compact_kinetic_if_enabled(&mut r);
                let _ = r.refs_mut().pack_refs_all()?;
            }
            "kinetic-gc" => {
                let mut r = open_repo()?;
                crate::cmd::kinetic::mode::compact_kinetic_if_enabled(&mut r)?;
            }
            "prefetch" => {
                // Safe no-op when no remotes are configured; never spawns stock git.
                let _ = quiet;
            }
            _ => unreachable!(),
        }
    }
    Ok(())
}

/// Pack everything in use into one pack. What nothing uses becomes loose, as
/// with `gc`, and stays until `gc` or `prune` find it old enough.
fn repack_for_task(task: &str) -> CliResult<()> {
    let run = || {
        if task == "gc" {
            refuse_damaged_index(&open_repo()?, UNUSABLE_INDEX)?;
        }
        run_repack(&RepackOpts {
            all: true,
            loosen_unreachable: true,
            delete: true,
            quiet: true,
            ..RepackOpts::default()
        })
    };
    run().map_err(|e| match e {
        CliError::Exit(128, text) => {
            CliError::Exit(1, format!("{text}\nerror: task '{task}' failed"))
        }
        other => other,
    })
}

fn maintenance_config_path(args: &[String]) -> CliResult<std::path::PathBuf> {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--config-file" {
            let p = args.get(i + 1).ok_or_else(|| {
                CliError::Usage("maintenance: --config-file requires a path".into())
            })?;
            return Ok(std::path::PathBuf::from(p));
        }
        if let Some(p) = a.strip_prefix("--config-file=") {
            return Ok(std::path::PathBuf::from(p));
        }
        if a == "--force" {
            i += 1;
            continue;
        }
        return Err(CliError::Usage(format!(
            "maintenance: unknown option {a:?}"
        )));
    }
    if let Ok(p) = std::env::var("GIT_CONFIG_GLOBAL")
        && !p.trim().is_empty()
    {
        return Ok(std::path::PathBuf::from(p));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Ok(home.join(".gitconfig"))
}

fn canonical_repo_root() -> CliResult<String> {
    let repo = open_repo()?;
    let root = repo
        .git_dir()
        .parent()
        .unwrap_or_else(|| repo.git_dir())
        .to_path_buf();
    let canon = fs::canonicalize(&root).unwrap_or(root);
    let raw = canon.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    Ok(stripped.replace('\\', "/"))
}

fn cmd_maintenance_register(args: &[String]) -> CliResult<()> {
    let cfg_path = maintenance_config_path(args)?;
    let repo_path = canonical_repo_root()?;
    let mut content = crate::cmd::config::read_to_edit(&cfg_path)?;
    let local_cfg = open_repo()?.common_dir().join("config");
    crate::cmd::config::read_to_edit(&local_cfg)?;
    let entry_line = format!("\trepo = {repo_path}");
    let is_null_dev = cfg_path == std::path::Path::new("/dev/null")
        || cfg_path
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("NUL"));
    if !is_null_dev && !content.lines().any(|l| l.trim() == entry_line.trim()) {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        if !content.contains("[maintenance]") {
            content.push_str("[maintenance]\n");
        }
        content.push_str(&entry_line);
        content.push('\n');
        if let Some(parent) = cfg_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&cfg_path, content)?;
    }
    // Set local maintenance.strategy = incremental if not yet configured.
    let mut local_raw = crate::cmd::config::read_to_edit(&local_cfg)?;
    if !local_raw.contains("strategy =") {
        if !local_raw.is_empty() && !local_raw.ends_with('\n') {
            local_raw.push('\n');
        }
        local_raw.push_str("[maintenance]\n\tstrategy = incremental\n");
        fs::write(&local_cfg, local_raw)?;
    }
    Ok(())
}

fn cmd_maintenance_unregister(args: &[String]) -> CliResult<()> {
    let force = args.iter().any(|a| a == "--force");
    let cfg_path = maintenance_config_path(args)?;
    let repo_path = canonical_repo_root()?;
    let content = crate::cmd::config::read_to_edit(&cfg_path)?;
    let target = format!("repo = {repo_path}");
    let mut found = false;
    let mut out_lines = Vec::new();
    for line in content.lines() {
        if line.trim() == target {
            found = true;
            continue;
        }
        out_lines.push(line);
    }
    if !found && !force {
        return Err(CliError::Msg(format!(
            "maintenance unregister: repository {repo_path:?} is not registered (use --force to ignore)"
        )));
    }
    if found {
        let mut updated = out_lines.join("\n");
        if !updated.is_empty() {
            updated.push('\n');
        }
        fs::write(&cfg_path, updated)?;
    }
    Ok(())
}

fn cmd_maintenance_start(args: &[String]) -> CliResult<()> {
    let mut scheduler = "auto".to_string();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--scheduler" {
            let v = args.get(i + 1).ok_or_else(|| {
                CliError::Usage("maintenance start: --scheduler requires a value".into())
            })?;
            scheduler = v.clone();
            i += 2;
        } else if let Some(v) = a.strip_prefix("--scheduler=") {
            scheduler = v.to_string();
            i += 1;
        } else {
            return Err(CliError::Usage(format!(
                "maintenance start: unknown option {a:?}"
            )));
        }
    }
    if !matches!(
        scheduler.as_str(),
        "auto" | "crontab" | "systemd-timer" | "launchd" | "schtasks"
    ) {
        return Err(CliError::Usage(format!(
            "maintenance start: unsupported scheduler {scheduler:?}"
        )));
    }
    cmd_maintenance_register(&[])?;
    let repo = open_repo()?;
    let local_cfg = repo.common_dir().join("config");
    let mut local_raw = crate::cmd::config::read_to_edit(&local_cfg)?;
    if !local_raw.contains("auto = true") {
        if !local_raw.is_empty() && !local_raw.ends_with('\n') {
            local_raw.push('\n');
        }
        local_raw.push_str(&format!(
            "[maintenance]\n\tauto = true\n\tscheduler = {scheduler}\n"
        ));
        fs::write(&local_cfg, local_raw)?;
    }
    Ok(())
}

fn cmd_maintenance_stop(args: &[String]) -> CliResult<()> {
    refuse_unknown_flags(args, &[])?;
    let repo = open_repo()?;
    let local_cfg = repo.common_dir().join("config");
    let raw = crate::cmd::config::read_to_edit(&local_cfg)?;
    let updated = raw.replace("auto = true", "auto = false");
    fs::write(&local_cfg, updated)?;
    Ok(())
}

#[derive(Default)]
struct RepackOpts {
    all: bool,
    loosen_unreachable: bool,
    keep_unreachable: bool,
    delete: bool,
    quiet: bool,
    pack_kept: bool,
    keep_packs: Vec<String>,
    keep_largest: bool,
    no_reuse_delta: bool,
    no_reuse_object: bool,
    write_bitmap: bool,
    write_midx: bool,
    name_hash_version: Option<NameHashVersion>,
    window: Option<usize>,
    depth: Option<usize>,
    threads: Option<usize>,
}

/// Remove the multi-pack-index with its bitmaps and reverse indexes.
///
/// It names the packs it covers, so it goes before any of them does: a pack
/// directory without it is sound, one with a stale index is not.
fn remove_midx_files(pack_dir: &std::path::Path) -> CliResult<()> {
    match fs::remove_file(pack_dir.join("multi-pack-index")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    for e in fs::read_dir(pack_dir)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("multi-pack-index-") && (n.ends_with(".bitmap") || n.ends_with(".rev")) {
            let _ = fs::remove_file(e.path());
        }
    }
    Ok(())
}

/// What the packs hold that stay: all, or with `all` the kept ones. A pack can have gone away
/// since it was listed; then the loose copy of an object may be the only one.
fn in_staying_packs(packs: &[(std::path::PathBuf, bool, PackIndexView)], all: bool) -> OidHashSet {
    let mut held = OidHashSet::default();
    for (base, kept, idx) in packs {
        if (*kept || !all) && base.with_extension("pack").is_file() {
            held.extend(idx.iter_oids());
        }
    }
    held
}

/// Seconds since 1970 as a time of the file system.
pub(crate) fn unix_time(seconds: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds.max(0).unsigned_abs())
}

fn run_repack(o: &RepackOpts) -> CliResult<()> {
    let mut repo = open_repo()?;
    // PACK-001 (M20 Cx-5): concurrent pack-objects / index-pack while repack.
    let pack_dir = repo.common_dir().join("objects/pack");
    if pack_dir.is_dir()
        && let Ok(rd) = fs::read_dir(&pack_dir)
    {
        let colliding = rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n.ends_with(".lock")
                && (n.contains("tmp_pack")
                    || n.ends_with(".pack.lock")
                    || n.contains("pack-") && n.ends_with(".lock"))
        });
        if colliding {
            return Err(CliError::Msg(
                    "PACK-001 — concurrent pack writer lock under objects/pack; refuse overlapping repack/index-pack (lease ≠ skip)".into(),
                ));
        }
    }
    let hash_ver = match o.name_hash_version {
        Some(v) => v,
        None => crate::cmd::pack_objects::config_name_hash_version(&repo)?,
    };
    let mut lease = DurableLeaseStore::open(repo.git_dir()).map_err(lease_err)?;
    lease.manager_mut().expire_due();
    let resource = maint_scope("gc");
    lease
        .manager_mut()
        .grant(&resource, HOLDER, Duration::from_secs(TTL_SECS))
        .map_err(lease_err)?;
    lease.save().map_err(lease_err)?;

    let result = (|| -> CliResult<()> {
        // Existing packs: (base path, kept?, already-parsed PackIndexView). Only these may be
        // deleted, so they are listed before the refs, the index and the logs are read: what
        // another program adds later is in none of them.
        let mut packs: Vec<(std::path::PathBuf, bool, PackIndexView)> = Vec::new();
        let mut listed = crate::cmd::plumbing_ext::Packs::open(&repo)?;
        for pack in &mut listed.usable {
            let (base, bytes) = (&pack.base, std::mem::take(&mut pack.idx));
            // A pack with an old `.idx` is read, and left alone.
            let Ok(view) = PackIndexView::from_bytes(bytes, repo.object_format()) else {
                continue;
            };
            let name = base
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            // Only its pack tells which objects a remote promised.
            let promised = base.with_extension("promisor").is_file();
            let kept = promised
                || !o.pack_kept
                    && (base.with_extension("keep").is_file()
                        || o.keep_packs.iter().any(|k| {
                            k.trim_end_matches(".pack") == name || k == &format!("{name}.pack")
                        }));
            packs.push((base.clone(), kept, view));
        }
        if o.keep_largest {
            let size = |b: &std::path::PathBuf| {
                fs::metadata(b.with_extension("pack"))
                    .map(|m| m.len())
                    .unwrap_or(0)
            };
            if let Some(i) = (0..packs.len()).max_by_key(|i| size(&packs[*i].0)) {
                packs[i].1 = true;
            }
        }
        let (reachable, reachable_order) =
            crate::cmd::plumbing_ext::reachable_with_name_hashes(&repo, &[], &listed, hash_ver)?;
        moment::reached("objects known");
        let need_loose_scan = !o.all || o.keep_unreachable;
        let loose: Vec<(Oid, std::path::PathBuf)> = if need_loose_scan {
            crate::cmd::plumbing_ext::loose_objects(&repo)
        } else {
            Vec::new()
        };
        let loose_dirs: Vec<std::path::PathBuf> = if !need_loose_scan && o.delete {
            crate::cmd::plumbing_ext::loose_fanout_dirs(&repo)
        } else {
            Vec::new()
        };
        let mut in_kept = OidHashSet::default();
        for p in packs.iter().filter(|p| p.1) {
            in_kept.extend(p.2.iter_oids());
        }
        let mut in_any_pack = OidHashSet::default();
        if !o.all {
            for p in &packs {
                in_any_pack.extend(p.2.iter_oids());
            }
        }

        // Objects for the new pack in chronological commit/tree walk order (delta locality).
        let want: Vec<(Oid, u32)>;
        let mut chosen_set: Option<OidHashSet> = None;
        if o.all && in_kept.is_empty() && !o.keep_unreachable {
            // Common `repack -ad` fast path: `reachable_order` is already deduplicated.
            want = reachable_order;
        } else if o.all {
            let mut w = Vec::with_capacity(reachable_order.len());
            let mut chosen =
                OidHashSet::with_capacity_and_hasher(reachable_order.len(), OidPrefixBuildHasher);
            for (x, nh) in reachable_order {
                if !in_kept.contains(&x) && chosen.insert(x) {
                    w.push((x, nh));
                }
            }
            if o.keep_unreachable {
                for x in packs
                    .iter()
                    .filter(|p| !p.1)
                    .flat_map(|p| p.2.iter_oids())
                    .chain(loose.iter().map(|(x, _)| *x))
                    .filter(|x| !reachable.contains(x))
                {
                    if chosen.insert(x) {
                        w.push((x, 0));
                    }
                }
            }
            want = w;
            chosen_set = Some(chosen);
        } else {
            let mut hash_by_oid =
                OidHashMap::with_capacity_and_hasher(reachable_order.len(), OidPrefixBuildHasher);
            for (x, nh) in reachable_order {
                hash_by_oid.insert(x, nh);
            }
            let mut w = Vec::new();
            let mut chosen = OidHashSet::default();
            for (x, _) in &loose {
                if reachable.contains(x) && !in_any_pack.contains(x) && chosen.insert(*x) {
                    w.push((*x, hash_by_oid.get(x).copied().unwrap_or(0)));
                }
            }
            want = w;
            chosen_set = Some(chosen);
        }

        let mut damaged = Vec::new();
        if o.all && o.delete {
            let used = |x: &Oid| o.keep_unreachable || reachable.contains(x);
            let old = packs.iter().filter(|p| !p.1).map(|p| (&p.0, &p.2));
            damaged = old_packs::damaged(&repo, old, used)?;
        }
        moment::reached("packs checked");
        let window = o.window.unwrap_or(10);
        let depth = o.depth.unwrap_or(50).min(4095);
        let threads = crate::cmd::pack_objects::resolve_threads(o.threads);
        let source_packs: Vec<crate::cmd::pack_objects::SourcePack<'_>> = packs
            .iter()
            .filter(|p| !p.1 && !damaged.contains(&p.0))
            .map(|p| crate::cmd::pack_objects::SourcePack {
                base: p.0.as_path(),
                view: &p.2,
            })
            .collect();
        let collect_kinds = o.write_bitmap && !o.write_midx;
        let written = crate::cmd::pack_objects::build_repack_pack(
            &repo,
            &pack_dir,
            &want,
            &source_packs,
            !o.no_reuse_object,
            !o.no_reuse_delta && !o.no_reuse_object,
            window,
            depth,
            threads,
            None,
            collect_kinds,
        )?;
        let entries = written.as_ref().map_or(&[][..], |w| &w.entries[..]);
        old_packs::refuse_unread(&repo, &want, entries, &listed)?;
        let Some(written) = written else {
            if o.write_midx && !packs.is_empty() {
                crate::cmd::midx::write(
                    &repo,
                    repo.store().objects_dir(),
                    None,
                    None,
                    o.write_bitmap,
                )?;
                return Ok(());
            }
            if !o.quiet {
                println!("Nothing new to pack.");
            }
            return Ok(());
        };
        // Unreachable objects of packs about to be deleted, turned loose (-A).
        let mut loosen: Vec<RawObject> = Vec::new();
        if o.all && o.delete && o.loosen_unreachable {
            for p in packs.iter().filter(|p| !p.1) {
                let unused = p.2.iter_oids().filter(|x| !reachable.contains(x));
                loosen.extend(old_packs::read_all(&repo, unused)?);
            }
        }
        let format = repo.object_format();
        let mut hex = String::with_capacity(written.checksum.len() * 2);
        for b in &written.checksum {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        let new_base = pack_dir.join(format!("pack-{hex}"));
        let index = PackIndex::from_entries(format, written.entries, written.checksum)?;
        let idx_bytes = index.encode()?;
        let write_rev_cfg = arks_config::ConfigSet::load(Some(repo.common_dir()))
            .get("pack.writeReverseIndex")
            .is_some_and(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")
            });
        let rev = ((o.write_bitmap && !o.write_midx) || write_rev_cfg)
            .then(|| arks_pack::encode_rev(&index));
        let others: Vec<(&str, &[u8])> = rev.iter().map(|r| ("rev", &r[..])).collect();
        let flush = flush_setting(Some(repo.common_dir()));
        let pack = PackContent::Written(written.temp_pack);
        place_pack(&new_base, pack, &others, &idx_bytes, flush)?;
        old_packs::refuse_incomplete(&repo, &new_base, index.entries.len())?;
        moment::reached("pack written");
        if o.delete {
            if o.all {
                // Written before the packs that hold them are gone.
                for obj in loosen {
                    repo.store_mut().put(format, &obj)?;
                }
                repo.store().release_pack_readers();
                remove_midx_files(&pack_dir)?;
                for (base, kept, _) in &packs {
                    if *kept || *base == new_base {
                        continue;
                    }
                    remove_pack(base);
                }
            }
            let in_others = in_staying_packs(&packs, o.all);
            // prune-packed: remove loose copies of packed objects.
            if need_loose_scan {
                let mut still_packed = OidHashSet::with_capacity_and_hasher(
                    want.len() + in_others.len(),
                    OidPrefixBuildHasher,
                );
                if let Some(ref chosen) = chosen_set {
                    still_packed.extend(chosen.iter().copied());
                } else {
                    still_packed.extend(want.iter().map(|(o, _)| *o));
                }
                still_packed.extend(in_others);
                let to_remove: Vec<&std::path::Path> = loose
                    .iter()
                    .filter(|(x, _)| still_packed.contains(x))
                    .map(|(_, path)| path.as_path())
                    .collect();
                let mut dirs: HashSet<&std::path::Path> = HashSet::new();
                for path in &to_remove {
                    if let Some(dir) = path.parent() {
                        dirs.insert(dir);
                    }
                }
                for path in &to_remove {
                    let _ = fs::remove_file(path);
                }
                for dir in dirs {
                    let _ = fs::remove_dir(dir);
                }
            } else if !loose_dirs.is_empty() {
                // Fast path for `repack -ad`: unlink loose copies of packed OIDs
                // directly in parallel without scanning 256 directories first.
                let objects_dir = repo.store().objects_dir();
                let mut oids: Vec<Oid> = Vec::with_capacity(want.len() + in_others.len());
                oids.extend(want.iter().map(|(o, _)| *o));
                oids.extend(in_others);
                if oids.len() >= 256 && threads > 1 {
                    let chunk_size = oids.len().div_ceil(threads);
                    std::thread::scope(|s| {
                        for chunk in oids.chunks(chunk_size) {
                            s.spawn(move || {
                                for oid in chunk {
                                    let _ = fs::remove_file(
                                        objects_dir.join(arks_object::loose_rel_path(oid)),
                                    );
                                }
                            });
                        }
                    });
                } else {
                    for oid in &oids {
                        let _ = fs::remove_file(objects_dir.join(arks_object::loose_rel_path(oid)));
                    }
                }
                for dir in &loose_dirs {
                    let _ = fs::remove_dir(dir);
                }
            }
        }

        // Release stale pack handles so subsequent bitmap / MIDX generation reads the new pack.
        if o.write_midx || o.write_bitmap {
            repo.store().release_pack_readers();
        }
        if o.write_midx {
            let pref = format!("pack-{hex}.idx");
            crate::cmd::midx::write(
                &repo,
                repo.store().objects_dir(),
                None,
                Some(&pref),
                o.write_bitmap,
            )?;
        } else if o.write_bitmap {
            let kinds: Vec<ObjectKind> = index
                .entries
                .iter()
                .map(|e| {
                    written
                        .kinds
                        .get(&e.oid)
                        .copied()
                        .or_else(|| repo.get_object(&e.oid).map(|obj| obj.kind).ok())
                        .unwrap_or(ObjectKind::Blob)
                })
                .collect();
            let bitmap = crate::cmd::pack_bitmap::encode(&repo, &index, &kinds)?;
            place_whole(
                &new_base.with_extension("bitmap"),
                "bitmap",
                &bitmap,
                flush.metadata,
            )?;
        }
        Ok(())
    })();

    // Always release our lease (best-effort).
    let _ = lease.manager_mut().release(&resource, HOLDER);
    let _ = lease.save();
    result
}

fn lease_err(e: LeaseError) -> CliError {
    match e {
        LeaseError::AlreadyHeld {
            resource_id,
            holder,
        } => CliError::Msg(format!(
            "maint:gc lease already held by {holder} on {resource_id}; PACK-004/MAINT-003: wait/backoff — do not race gc/repack under writers (lease ≠ skip Git locks)"
        )),
        other => CliError::Msg(other.to_string()),
    }
}
