//! `arks auth app`: configure a GitHub App, print an installation token, show its state.

use crate::leaves::{Args, Ctx, Fail, Res, usage};
use std::io::Write;

pub(crate) fn auth_app(ctx: &Ctx, args: &[String], out: &mut dyn Write) -> Res {
    use crate::github_app::{
        AppProfile, api_base_for_host, load_app_store, normalize_host, resolve_installation_token,
        save_app_store, unix_now, validate_key_file,
    };
    let sub = args.first().map(String::as_str).unwrap_or("");
    let raw = args.get(1..).unwrap_or(&[]);
    let default_host = normalize_host(&ctx.base);
    match sub {
        "login" => {
            let a = Args::parse(
                raw,
                &[
                    "--app-id",
                    "--installation-id",
                    "--key-file",
                    "-h",
                    "--host",
                    "--hostname",
                ],
                &[],
            )?;
            let app_id = a
                .get(&["--app-id"])
                .ok_or_else(|| Fail::Usage("usage: arks auth app login --app-id <id> --installation-id <id> --key-file <pem> [--host <host>]".into()))?;
            let inst_id = a
                .get(&["--installation-id"])
                .ok_or_else(|| Fail::Usage("missing required --installation-id".into()))?;
            let key_file = a
                .get(&["--key-file"])
                .ok_or_else(|| Fail::Usage("missing required --key-file".into()))?;
            let host = normalize_host(
                a.get(&["-h", "--host", "--hostname"])
                    .unwrap_or(&default_host),
            );
            let abs_key = validate_key_file(std::path::Path::new(key_file)).map_err(Fail::Api)?;
            let mut store = load_app_store();
            store.hosts.insert(
                host.clone(),
                AppProfile {
                    app_id: app_id.to_string(),
                    installation_id: inst_id.to_string(),
                    host: host.clone(),
                    key_file: abs_key,
                    cached_token: None,
                },
            );
            save_app_store(&store).map_err(Fail::Api)?;
            writeln!(
                out,
                "Configured GitHub App {app_id} (installation {inst_id}) for {host}"
            )?;
            Ok(())
        }
        "token" => {
            let a = Args::parse(
                raw,
                &["--installation-id", "-h", "--host", "--hostname"],
                &[],
            )?;
            let host = a
                .get(&["-h", "--host", "--hostname"])
                .unwrap_or(&default_host);
            let api_base = if a.get(&["-h", "--host", "--hostname"]).is_some() {
                api_base_for_host(host)
            } else if ctx.base.starts_with("http://") || ctx.base.starts_with("https://") {
                ctx.base.clone()
            } else {
                api_base_for_host(host)
            };
            let inst_override = a.get(&["--installation-id"]);
            let tok =
                resolve_installation_token(&api_base, host, inst_override).map_err(Fail::Api)?;
            writeln!(out, "{}", tok.token)?;
            Ok(())
        }
        "status" => {
            let a = Args::parse(raw, &["-h", "--host", "--hostname"], &[])?;
            let filter = a.get(&["-h", "--host", "--hostname"]).map(normalize_host);
            let store = load_app_store();
            let now = unix_now();
            let mut shown = 0usize;
            for (host, prof) in &store.hosts {
                if filter.as_deref().is_some_and(|f| f != host) {
                    continue;
                }
                let key_ok = std::path::Path::new(&prof.key_file).is_file();
                let tok_state = match &prof.cached_token {
                    Some(c) if c.is_fresh_at(now) => {
                        format!(
                            "cached ({}s remaining)",
                            c.expires_at_unix.saturating_sub(now)
                        )
                    }
                    Some(_) => "expired (will refresh)".into(),
                    None => "not cached".into(),
                };
                writeln!(
                    out,
                    "{host}\n  App ID: {}\n  Installation ID: {}\n  Key file: {} ({})\n  Token: {tok_state}",
                    prof.app_id,
                    prof.installation_id,
                    prof.key_file,
                    if key_ok { "present" } else { "missing" }
                )?;
                shown += 1;
            }
            if shown == 0 {
                return Err(Fail::Auth(
                    "no GitHub App configured — run `arks auth app login`".into(),
                ));
            }
            Ok(())
        }
        "" | "help" => Err(Fail::Help),
        other => usage(format!("unknown command {other:?} for \"arks auth app\"")),
    }
}
