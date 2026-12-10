//! `arks revset <expr> [--json]`: evaluate declarative Kinetic Revsets over `K-DAG` & `K-Store`.

use crate::cmd::kinetic::{
    build_revset_ctx, commit_subject, emit_kinetic_disabled_notice,
    evaluate_revset_with_git_fallback, load_view_and_dag, open_kinetic_if_enabled, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_object::Commit;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct RevsetMatch {
    commit_oid: String,
    change_uid: String,
    subject: String,
}

pub fn cmd_revset(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks revset <expr> [--json]\n\n\
             Evaluate declarative Kinetic Revset expressions (also `arks kinetic revset` or `arks log -r <expr>`).\n\
             Predicates: trunk(), mutable(), draft(), immutable(), heads(x), roots(x), conflicts(), divergent(),\n\
             mine(), author(p), description(p), file(f), bookmark(p), lane(name), lanes(), change(uid), agent(id), verified(), leased()."
        );
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let expr = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| CliError::Usage("usage: arks revset <expr> [--json]".into()))?;

    let Some((repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("revset", json_out);
    };
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let oids = evaluate_revset_with_git_fallback(expr, &repo, &ctx)?;

    let mut rows = Vec::with_capacity(oids.len());
    for oid in oids {
        let env = kstore
            .get_or_synth_envelope(&repo, &oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let subject = repo
            .get_object(&oid)
            .ok()
            .and_then(|r| Commit::decode(&r.payload).ok())
            .map(|c| commit_subject(&c.message))
            .unwrap_or_default();
        rows.push(RevsetMatch {
            commit_oid: oid.to_hex(),
            change_uid: env.change_uid.to_base32(),
            subject,
        });
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        for r in rows {
            println!(
                "{} k-{} {}",
                &r.commit_oid[..12.min(r.commit_oid.len())],
                &r.change_uid[..8.min(r.change_uid.len())],
                r.subject
            );
        }
    }
    Ok(())
}
