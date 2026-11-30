//! `arks history <export|import|sync|status|reword>`: Portable Git-notes Kinetic history
//! preservation (`refs/notes/arks/meta`) plus v1.x Git 2.54+ `reword` compatibility.
//!
//! Exports, imports, and synchronizes per-commit `ChangeUid`, evolution predecessors,
//! provenance headers, and verification attestations via standard `git-notes(1)` refs
//! without mutating commit OIDs or requiring proprietary repository extensions.
//!
//! Kinetic subcommands (`export|import|sync|status`) are strictly exposed under
//! `Personality::Arks` (never visible under `git` or `gh`), while `reword` preserves
//! v1.x Git host-skew compatibility.

use crate::cmd::fetch::configured_source;
use crate::cmd::kinetic::{colocated, default_actor, default_signature, wants_help_flag};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_kinetic::notes_history::{
    HISTORY_NOTES_REF, count_history_notes, export_kinetic_history_to_notes,
    import_kinetic_history_from_notes, merge_history_notes_refs,
};
use arks_kinetic::{KineticEnvelope, KineticStore, is_kinetic_enabled, kinetic_root};
use arks_oid::Oid;
use arks_remote::{FetchOptions, PushOptions, PushRefStatus, PushUpdate};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;

const INCOMING_NOTES_REF: &str = "refs/arks/sync/incoming-notes";
const PRE_FETCH_NOTES_REF: &str = "refs/arks/sync/pre-fetch-notes";

const HISTORY_HELP: &str = "\
Usage: arks history <export|import|sync|status|reword> [options]

Export, import, or synchronize portable Kinetic change history via standard
Git notes (`refs/notes/arks/meta`) without mutating commit OIDs, or reword
commit messages with the Git-compatible `reword` helper (also `arks kinetic history`).

Subcommands:
  status [--json]                                               Show history config, notes rewrite wiring, and counts (read-only)
  export [--json]                                               Export local Kinetic envelopes and attestations to `refs/notes/arks/meta`
  import [--json]                                               Import `refs/notes/arks/meta` into local `.git/arks/kinetic/meta/`
  sync   [<remote>] [--push-only|--fetch-only] [--enable-auto]  Fetch, merge, import, and push `refs/notes/arks/meta` (`--json`)
  reword [<rev>] -m <message>                                   Rewrite the commit message of `<rev>` (default: `HEAD`)";

/// Structured result of fetching and merging remote `refs/notes/arks/meta`.
#[derive(Debug, Default, Clone)]
pub struct FetchNotesOutcome {
    pub fetched: bool,
    pub merged_entries: usize,
    pub combined_collisions: usize,
    pub imported: usize,
    pub fetch_warning: Option<String>,
}

/// Structured result of pushing local `refs/notes/arks/meta` to a remote.
#[derive(Debug, Default, Clone)]
pub struct PushNotesOutcome {
    pub pushed: bool,
    pub up_to_date: bool,
    pub push_warning: Option<String>,
}

pub fn cmd_history(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{HISTORY_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        if sub == "help" {
            if let Some(target) = args.get(1).map(String::as_str) {
                return cmd_history(&[target.to_string(), "--help".to_string()]);
            }
        }
        println!("{HISTORY_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "status" => cmd_history_status(rest),
        "export" => cmd_history_export(rest),
        "import" => cmd_history_import(rest),
        "sync" => cmd_history_sync(rest),
        "reword" => crate::cmd::host_skew::cmd_history(args),
        other => Err(CliError::Usage(format!(
            "unknown `arks history` subcommand `{other}` (expected export|import|sync|status|reword)"
        ))),
    }
}

fn count_local_envelopes(common_dir: &Path) -> usize {
    let meta = kinetic_root(common_dir).join("meta");
    let Ok(rd) = fs::read_dir(&meta) else {
        return 0;
    };
    rd.flatten()
        .filter(|e| {
            e.path().is_file()
                && e.path()
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext == "json")
        })
        .count()
}

fn cmd_history_status(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks history status [--json]\n\n\
             Show `arks.history.*` configuration, `notes.rewriteRef` wiring, local note count\n\
             under `refs/notes/arks/meta`, and local Kinetic envelope count without mutating disk."
        );
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let repo = open_repo()?;

    // OD-1 read-only safety: never creates `.git/arks/kinetic/` on classic repositories.
    let kinetic_enabled = is_kinetic_enabled(repo.common_dir());
    let notes_mode = colocated::history_notes_mode(&repo);
    let sync_mode = colocated::history_sync_mode(&repo);
    let trailer_mode = colocated::history_trailer_mode(&repo);
    let github_pr_meta = colocated::history_github_pr_meta_enabled(&repo);
    let notes_rewrite_configured = colocated::is_notes_rewrite_configured(&repo);
    let notes_count = count_history_notes(&repo);
    let local_envelopes_count = if kinetic_enabled {
        count_local_envelopes(repo.common_dir())
    } else {
        0
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kinetic_enabled": kinetic_enabled,
                "notes_ref": HISTORY_NOTES_REF,
                "notes_mode": notes_mode,
                "sync_mode": sync_mode,
                "trailer_mode": trailer_mode,
                "github_pr_meta": github_pr_meta,
                "notes_rewrite_configured": notes_rewrite_configured,
                "notes_count": notes_count,
                "local_envelopes_count": local_envelopes_count,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Kinetic mode: {}",
            if kinetic_enabled {
                "enabled"
            } else {
                "disabled"
            }
        );
        println!("Notes ref: {HISTORY_NOTES_REF}");
        println!("arks.history.notes: {notes_mode}");
        println!("arks.history.sync: {sync_mode}");
        println!("arks.history.trailer: {trailer_mode}");
        println!(
            "arks.history.githubPrMeta: {}",
            if github_pr_meta { "auto" } else { "off" }
        );
        println!(
            "notes.rewriteRef configured: {}",
            if notes_rewrite_configured {
                "yes"
            } else {
                "no"
            }
        );
        println!("Portable history notes: {notes_count}");
        println!("Local Kinetic envelopes: {local_envelopes_count}");
    }
    Ok(())
}

fn cmd_history_export(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks history export [--json]\n\n\
             Export all local Kinetic envelopes and attestations into standard Git notes\n\
             at `refs/notes/arks/meta` (idempotent, zero commit-hash mutation)."
        );
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("history export")?;

    let json_out = args.iter().any(|a| a == "--json");
    let mut repo = open_repo()?;
    if !is_kinetic_enabled(repo.common_dir()) {
        let total_notes = count_history_notes(&repo);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "kinetic_enabled": false,
                    "exported": 0usize,
                    "total_notes": total_notes,
                    "notes_ref": HISTORY_NOTES_REF,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Kinetic mode is not enabled in this repository; nothing to export to {HISTORY_NOTES_REF}."
            );
        }
        return Ok(());
    }

    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let sig = default_signature(&repo);
    let report = export_kinetic_history_to_notes(&mut repo, &kstore, sig)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kinetic_enabled": true,
                "exported": report.exported,
                "total_notes": report.total_notes,
                "notes_ref": report.notes_ref,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Exported {} Kinetic envelope(s) to {} (total_notes={})",
            report.exported, report.notes_ref, report.total_notes
        );
    }
    Ok(())
}

fn cmd_history_import(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks history import [--json]\n\n\
             Import portable Git notes from `refs/notes/arks/meta` into local\n\
             `.git/arks/kinetic/meta/` (enabling Kinetic layout if needed)."
        );
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("history import")?;

    let json_out = args.iter().any(|a| a == "--json");
    let repo = open_repo()?;
    if repo.refs().resolve(HISTORY_NOTES_REF).is_err() {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "imported": 0usize,
                    "skipped_existing": 0usize,
                    "total_notes": 0usize,
                    "notes_ref": HISTORY_NOTES_REF,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!("No portable history notes found at {HISTORY_NOTES_REF} (nothing to import).");
        }
        return Ok(());
    }

    let was_enabled = is_kinetic_enabled(repo.common_dir());
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    if !was_enabled {
        let ws_id = colocated::workspace_id_for_repo(&repo);
        let _ = kstore.reconcile_external_git(&repo, &ws_id);
        let _ = colocated::configure_kinetic_hide_refs(&repo, true);
        let _ = colocated::configure_notes_rewrite_in_config(repo.common_dir());
    }
    let report = import_kinetic_history_from_notes(&repo, &kstore)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if report.imported > 0 {
        let _ = sync_imported_envelopes_into_view(&repo, &kstore);
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "imported": report.imported,
                "skipped_existing": report.skipped_existing,
                "total_notes": report.total_notes,
                "notes_ref": report.notes_ref,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Imported {} Kinetic envelope(s) from {} (skipped_existing={}, total_notes={})",
            report.imported, report.notes_ref, report.skipped_existing, report.total_notes
        );
    }
    Ok(())
}

fn cmd_history_sync(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks history sync [<remote>] [--push-only | --fetch-only] [--enable-auto] [--json]\n\n\
             Fetch remote `refs/notes/arks/meta` (merging cleanly with local notes), import\n\
             reconstructed Kinetic envelopes locally, and push merged notes back to `<remote>`\n\
             (default remote: `origin`). Pass `--enable-auto` to set `arks.history.sync = both`\n\
             and add `+refs/notes/arks/*:refs/notes/arks/*` to `remote.<remote>.fetch`."
        );
        return Ok(());
    }
    colocated::reject_at_op_on_mutation("history sync")?;

    let mut remote_arg: Option<String> = None;
    let mut push_only = false;
    let mut fetch_only = false;
    let mut enable_auto = false;
    let mut json_out = false;

    for a in args {
        match a.as_str() {
            "--push-only" => push_only = true,
            "--fetch-only" => fetch_only = true,
            "--enable-auto" => enable_auto = true,
            "--json" => json_out = true,
            other if !other.starts_with('-') && remote_arg.is_none() => {
                remote_arg = Some(other.to_string());
            }
            other if other.starts_with('-') => {
                return Err(CliError::Usage(format!(
                    "unknown `arks history sync` option `{other}`"
                )));
            }
            _ => {}
        }
    }

    if push_only && fetch_only {
        return Err(CliError::Usage(
            "`--push-only` and `--fetch-only` cannot be combined".into(),
        ));
    }

    let remote_name = remote_arg.unwrap_or_else(|| "origin".to_string());
    let mut repo = open_repo()?;
    let (fetch_url, push_url, is_configured_remote) =
        resolve_sync_remote_urls(&repo, &remote_name)?;

    if enable_auto {
        if !is_configured_remote {
            return Err(CliError::Usage(format!(
                "`--enable-auto` requires a configured remote name in `.git/config`, not a raw URL or path (`{remote_name}`)"
            )));
        }
        colocated::configure_notes_remote_fetch_spec(repo.common_dir(), &remote_name)?;
        colocated::configure_notes_rewrite_in_config(repo.common_dir())?;
    }

    // Fetch & merge phase (unless `--push-only`).
    let fetch_outcome = if !push_only {
        fetch_and_merge_history_notes(&mut repo, &remote_name, &fetch_url)?
    } else {
        FetchNotesOutcome::default()
    };

    // Export & push phase (unless `--fetch-only`).
    let mut exported = 0usize;
    let push_outcome = if !fetch_only {
        if is_kinetic_enabled(repo.common_dir()) {
            let kstore =
                KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
            let sig = default_signature(&repo);
            let exp = export_kinetic_history_to_notes(&mut repo, &kstore, sig)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            exported = exp.exported;
        }
        push_history_notes_best_effort(&repo, &push_url)
    } else {
        PushNotesOutcome::default()
    };

    let total_notes = count_history_notes(&repo);
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "remote": remote_name,
                "notes_ref": HISTORY_NOTES_REF,
                "auto_enabled": enable_auto,
                "fetched": fetch_outcome.fetched,
                "merged_entries": fetch_outcome.merged_entries,
                "combined_collisions": fetch_outcome.combined_collisions,
                "imported": fetch_outcome.imported,
                "exported": exported,
                "pushed": push_outcome.pushed,
                "up_to_date": push_outcome.up_to_date,
                "fetch_warning": fetch_outcome.fetch_warning,
                "push_warning": push_outcome.push_warning,
                "total_notes": total_notes,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "History sync ({remote_name}): fetched={} merged={} imported={} exported={} pushed={} total_notes={}",
            fetch_outcome.fetched,
            fetch_outcome.merged_entries,
            fetch_outcome.imported,
            exported,
            push_outcome.pushed,
            total_notes
        );
        if enable_auto {
            println!(
                "Configured `arks.history.sync = both` and `remote.{remote_name}.fetch = +refs/notes/arks/*:refs/notes/arks/*`"
            );
        }
        if let Some(ref w) = fetch_outcome.fetch_warning {
            eprintln!("warning: {w}");
        }
        if let Some(ref w) = push_outcome.push_warning {
            eprintln!("warning: {w}");
        }
    }
    Ok(())
}

fn resolve_sync_remote_urls(
    repo: &Repository,
    remote_name: &str,
) -> CliResult<(String, String, bool)> {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(src) = configured_source(&cfg, remote_name) {
        let push_url = cfg
            .get_all(&format!("remote.{remote_name}.pushurl"))
            .into_iter()
            .next()
            .unwrap_or_else(|| src.url.clone());
        return Ok((src.url, push_url, true));
    }
    if arks_remote::is_local_remote(remote_name)
        || arks_remote::HttpRemoteUrl::parse(remote_name).is_ok()
        || arks_remote::SshRemoteUrl::parse(remote_name).is_ok()
        || arks_remote::GitDaemonUrl::parse(remote_name).is_ok()
    {
        return Ok((remote_name.to_string(), remote_name.to_string(), false));
    }
    Err(CliError::Msg(format!(
        "remote `{remote_name}` is not configured; pass a remote name or Git URL"
    )))
}

/// Fetch `refs/notes/arks/meta` from `remote_url` into a temporary ref, merge it cleanly
/// into local `refs/notes/arks/meta`, remove the temporary ref, and import envelopes into
/// `.git/arks/kinetic/meta/` when Kinetic mode is enabled.
///
/// Uses native `arks` local and network transports only (zero `git` subprocess spawns).
pub fn fetch_and_merge_history_notes(
    repo: &mut Repository,
    remote_name: &str,
    remote_url: &str,
) -> CliResult<FetchNotesOutcome> {
    let remote_oid_opt: Option<Oid> = if arks_remote::is_local_remote(remote_url) {
        let src = arks_remote::open_local_remote(remote_url)
            .map_err(|e| CliError::Msg(format!("open remote `{remote_url}`: {e}")))?;
        match src.refs().resolve(HISTORY_NOTES_REF) {
            Ok(oid) => {
                arks_remote::copy_objects(&src, repo, &[oid])
                    .map_err(|e| CliError::Msg(format!("copy notes from `{remote_url}`: {e}")))?;
                Some(oid)
            }
            Err(_) => None,
        }
    } else {
        let remote_refs = arks_remote::ls_remote(remote_url)
            .map_err(|e| CliError::Msg(format!("query remote `{remote_url}`: {e}")))?;
        match remote_refs
            .into_iter()
            .find(|r| r.name == HISTORY_NOTES_REF)
        {
            Some(found) => {
                let already_identical = repo.refs().resolve(HISTORY_NOTES_REF).ok()
                    == Some(found.oid)
                    && repo.store().exists(&found.oid).unwrap_or(false);
                if !already_identical {
                    let fetch_opts = FetchOptions {
                        want_oids: Some(vec![found.oid]),
                        ..Default::default()
                    };
                    arks_remote::fetch_remote_with(repo, remote_url, remote_name, &fetch_opts)
                        .map_err(|e| {
                            CliError::Msg(format!("fetch notes from `{remote_url}`: {e}"))
                        })?;
                }
                Some(found.oid)
            }
            None => None,
        }
    };

    let Some(remote_oid) = remote_oid_opt else {
        return Ok(FetchNotesOutcome {
            fetched: false,
            ..Default::default()
        });
    };

    repo.refs_mut()
        .update(INCOMING_NOTES_REF, &remote_oid, None)?;
    let sig = default_signature(repo);
    let merge_res = merge_history_notes_refs(repo, HISTORY_NOTES_REF, INCOMING_NOTES_REF, sig);
    let _ = crate::cmd::remote_local::delete_ref_any(repo, INCOMING_NOTES_REF);
    let merge_report = merge_res.map_err(|e| CliError::Msg(e.to_string()))?;

    let mut imported = 0usize;
    if is_kinetic_enabled(repo.common_dir()) {
        let kstore =
            KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
        let imp = import_kinetic_history_from_notes(repo, &kstore)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        imported = imp.imported;
        if imported > 0 {
            let _ = sync_imported_envelopes_into_view(repo, &kstore);
        }
    }

    Ok(FetchNotesOutcome {
        fetched: true,
        merged_entries: merge_report.merged_entries,
        combined_collisions: merge_report.combined_collisions,
        imported,
        fetch_warning: None,
    })
}

/// Snapshot local `refs/notes/arks/meta` OID before a regular `arks fetch` when
/// `arks.history.sync == "both"` so a configured `+refs/notes/arks/*:refs/notes/arks/*`
/// fetch refspec never loses unpushed local notes.
pub fn snapshot_pre_fetch_notes_oid(repo: &Repository) -> Option<Oid> {
    if colocated::history_sync_mode(repo) != "both" {
        return None;
    }
    repo.refs().resolve(HISTORY_NOTES_REF).ok()
}

/// Best-effort post-fetch notes sync invoked by `arks fetch` when `arks.history.sync == "both"`.
pub fn auto_sync_notes_after_fetch(
    repo: &mut Repository,
    remote_name: &str,
    remote_url: &str,
    pre_fetch_oid: Option<Oid>,
) {
    if colocated::history_sync_mode(repo) != "both" {
        return;
    }
    let post_fetch_oid = repo.refs().resolve(HISTORY_NOTES_REF).ok();
    if let (Some(pre_oid), Some(post_oid)) = (pre_fetch_oid, post_fetch_oid) {
        if pre_oid != post_oid {
            // Regular fetch updated `refs/notes/arks/meta` directly via configured fetch refspec;
            // merge our pre-fetch local notes commit back so zero local notes are ever lost.
            if repo
                .refs_mut()
                .update(PRE_FETCH_NOTES_REF, &pre_oid, None)
                .is_ok()
            {
                let sig = default_signature(repo);
                let _ = merge_history_notes_refs(repo, HISTORY_NOTES_REF, PRE_FETCH_NOTES_REF, sig);
                let _ = crate::cmd::remote_local::delete_ref_any(repo, PRE_FETCH_NOTES_REF);
            }
            if is_kinetic_enabled(repo.common_dir()) {
                if let Ok(kstore) = KineticStore::open(repo.common_dir()) {
                    if let Ok(imp) = import_kinetic_history_from_notes(repo, &kstore) {
                        if imp.imported > 0 {
                            let _ = sync_imported_envelopes_into_view(repo, &kstore);
                        }
                    }
                }
            }
            return;
        }
    }
    let _ = fetch_and_merge_history_notes(repo, remote_name, remote_url);
}

/// Best-effort push of local `refs/notes/arks/meta` to `remote_url` via native `arks`
/// transport (zero `git` subprocess spawns). Remote rejections are reported cleanly in
/// `push_warning` rather than failing the caller.
pub fn push_history_notes_best_effort(repo: &Repository, remote_url: &str) -> PushNotesOutcome {
    let Ok(local_oid) = repo.refs().resolve(HISTORY_NOTES_REF) else {
        return PushNotesOutcome {
            pushed: false,
            up_to_date: true,
            push_warning: None,
        };
    };

    if arks_remote::is_local_remote(remote_url) {
        let mut dst_repo = match arks_remote::open_local_remote(remote_url) {
            Ok(r) => r,
            Err(e) => {
                return PushNotesOutcome {
                    pushed: false,
                    up_to_date: false,
                    push_warning: Some(format!(
                        "could not open local remote `{remote_url}` for notes push: {e}"
                    )),
                };
            }
        };
        let remote_old = dst_repo.refs().resolve(HISTORY_NOTES_REF).ok();
        if remote_old == Some(local_oid) {
            return PushNotesOutcome {
                pushed: false,
                up_to_date: true,
                push_warning: None,
            };
        }
        if let Err(e) = arks_remote::copy_objects(repo, &mut dst_repo, &[local_oid]) {
            return PushNotesOutcome {
                pushed: false,
                up_to_date: false,
                push_warning: Some(format!("could not copy notes to `{remote_url}`: {e}")),
            };
        }
        if let Some(old) = remote_old {
            if !arks_kinetic::notes_history::is_commit_ancestor(&dst_repo, &old, &local_oid) {
                return PushNotesOutcome {
                    pushed: false,
                    up_to_date: false,
                    push_warning: Some(format!(
                        "remote `{remote_url}` rejected {HISTORY_NOTES_REF}: non-fast-forward (run `arks history sync` first)"
                    )),
                };
            }
        }
        if let Err(e) =
            dst_repo
                .refs_mut()
                .update(HISTORY_NOTES_REF, &local_oid, remote_old.as_ref())
        {
            return PushNotesOutcome {
                pushed: false,
                up_to_date: false,
                push_warning: Some(format!(
                    "could not update {HISTORY_NOTES_REF} on `{remote_url}`: {e}"
                )),
            };
        }
        return PushNotesOutcome {
            pushed: true,
            up_to_date: false,
            push_warning: None,
        };
    }

    let update = PushUpdate {
        refname: HISTORY_NOTES_REF.to_string(),
        new_oid: local_oid,
        expected_old: None,
    };
    match arks_remote::push_remote_report(repo, remote_url, &[update], &PushOptions::default()) {
        Ok(report) => match report.first().map(|r| &r.status) {
            Some(PushRefStatus::Ok) => PushNotesOutcome {
                pushed: true,
                up_to_date: false,
                push_warning: None,
            },
            Some(PushRefStatus::UpToDate) | None => PushNotesOutcome {
                pushed: false,
                up_to_date: true,
                push_warning: None,
            },
            Some(PushRefStatus::Rejected(why)) => PushNotesOutcome {
                pushed: false,
                up_to_date: false,
                push_warning: Some(format!(
                    "remote `{remote_url}` rejected {HISTORY_NOTES_REF}: {why}"
                )),
            },
        },
        Err(e) => PushNotesOutcome {
            pushed: false,
            up_to_date: false,
            push_warning: Some(format!(
                "could not push {HISTORY_NOTES_REF} to `{remote_url}`: {e}"
            )),
        },
    }
}

/// Synchronize imported `KineticEnvelope` `ChangeUid` mappings into the active K-Journal
/// `RepoView` (`change_index` and `workspaces`) so `arks sl` and `arks revset` immediately
/// resolve reconstructed `ChangeUid`s after `arks kinetic enable` or `arks history sync`.
pub fn sync_imported_envelopes_into_view(
    repo: &Repository,
    kstore: &KineticStore,
) -> CliResult<usize> {
    let meta = kinetic_root(repo.common_dir()).join("meta");
    let Ok(rd) = fs::read_dir(&meta) else {
        return Ok(0);
    };

    let mut envelopes: Vec<(String, String)> = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file()
            || path
                .extension()
                .and_then(|e| e.to_str())
                .is_none_or(|e| e != "json")
        {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(env) = serde_json::from_slice::<KineticEnvelope>(&bytes) else {
            continue;
        };
        envelopes.push((env.commit_oid.clone(), env.change_uid.to_base32()));
    }
    if envelopes.is_empty() {
        return Ok(0);
    }

    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let mut updated = 0usize;

    for (commit_oid, uid_b32) in &envelopes {
        let mut stale_keys: Vec<String> = Vec::new();
        for (existing_uid, oids) in &mut view.change_index {
            if existing_uid != uid_b32 && oids.iter().any(|o| o == commit_oid) {
                oids.retain(|o| o != commit_oid);
                if oids.is_empty() {
                    stale_keys.push(existing_uid.clone());
                }
                updated += 1;
            }
        }
        for k in stale_keys {
            view.change_index.remove(&k);
        }

        let slot = view.change_index.entry(uid_b32.clone()).or_default();
        if !slot.iter().any(|o| o == commit_oid) {
            slot.push(commit_oid.clone());
            slot.sort();
            updated += 1;
        }

        for ws in view.workspaces.values_mut() {
            if ws.commit_oid == *commit_oid && ws.change_uid.as_deref() != Some(uid_b32.as_str()) {
                ws.change_uid = Some(uid_b32.clone());
                updated += 1;
            }
        }
    }

    if updated > 0 {
        let ws_id = colocated::workspace_id_for_repo(repo);
        kstore
            .journal()
            .commit_op(
                heads,
                &view,
                default_actor(),
                &ws_id,
                vec!["arks".into(), "history".into(), "import".into()],
                format!(
                    "sync {} imported history mapping(s) into view",
                    envelopes.len()
                ),
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    Ok(updated)
}
