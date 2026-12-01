//! `arks credential` — git-credential plumbing (fill / approve / reject).
//! First-party OS wallet helpers: `credential-wincred` / `credential-libsecret` /
//! `credential-osxkeychain`.
//!
//! Primary: <https://git-scm.com/docs/git-credential>
//! Cite: `.spec/sot/credential-helper-askpass.sot.md`

use crate::error::{CliError, CliResult};
use arks_remote::{
    Credential, CredentialSource, WalletKind, cmd_wallet_helper, credential_approve,
    credential_fill, credential_reject,
};
use std::io::{self, Read, Write};
use std::path::PathBuf;

pub fn cmd_credential(args: &[String]) -> CliResult<()> {
    let action = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| CliError::Exit(129, "usage: git credential (fill|approve|reject)".into()))?;
    if !matches!(action, "fill" | "approve" | "reject") {
        return Err(CliError::Exit(
            129,
            format!("usage: git credential (fill|approve|reject) (unknown '{action}')"),
        ));
    }
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let desc = Credential::parse(&input).map_err(|e| CliError::Msg(e.to_string()))?;
    let mut extra = Vec::new();
    if let Ok(p) = std::env::var("ARKS_CREDENTIAL_CONFIG") {
        extra.push(PathBuf::from(p));
    }
    let source = CredentialSource::discover(&extra);
    match action {
        "fill" => {
            let mut filled =
                credential_fill(desc, &source).map_err(|e| CliError::Msg(e.to_string()))?;
            if filled.password.is_none() && filled.protocol.as_deref() == Some("https") {
                if let Some(host) = filled.host.as_deref() {
                    if let Some(tok) = arks_hub::github_app::resolve_app_credential_token(host)
                        .map_err(CliError::Msg)?
                    {
                        filled.username = Some("x-access-token".into());
                        filled.password = Some(tok);
                    }
                }
            }
            io::stdout().write_all(filled.format_attributes().as_bytes())?;
            Ok(())
        }
        "approve" => {
            credential_approve(&desc, &source).map_err(|e| CliError::Msg(e.to_string()))?;
            Ok(())
        }
        "reject" => {
            credential_reject(&desc, &source).map_err(|e| CliError::Msg(e.to_string()))?;
            Ok(())
        }
        _ => unreachable!(),
    }
}

/// `git credential-wincred`: the OS credential store on every platform
/// (see `credential_os`).
pub fn cmd_credential_wincred(args: &[String]) -> CliResult<()> {
    crate::cmd::credential_os::run_helper("credential-wincred", args)
}

pub fn cmd_credential_libsecret(args: &[String]) -> CliResult<()> {
    cmd_wallet_helper(WalletKind::Libsecret, args).map_err(|e| CliError::Msg(e.to_string()))
}

pub fn cmd_credential_osxkeychain(args: &[String]) -> CliResult<()> {
    cmd_wallet_helper(WalletKind::Osxkeychain, args).map_err(|e| CliError::Msg(e.to_string()))
}
