//! Signed commits and tags in a `fast-import` stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>, `--signed-commits`, `--signed-tags` and
//! "gpgsig". The rules are in [[sot:root/cli-surface]].

use crate::cmd::fast_import_reader::StreamReader;
use crate::error::{CliError, CliResult};

/// What becomes of a signature.
#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Keep,
    Strip,
    Abort,
}

/// The value of `--signed-commits` or `--signed-tags`.
#[derive(Clone, Copy, Default)]
pub(super) struct Signed {
    mode: Mode,
    warn: bool,
    /// Given on the command line, which counts more than the stream.
    is_fixed: bool,
}

impl Signed {
    /// `what` is `commits` or `tags`.
    pub(super) fn set(&mut self, what: &str, value: &str, in_stream: bool) -> CliResult<()> {
        let (mode, warn) = match value {
            "verbatim" | "ignore" => (Mode::Keep, false),
            "warn-verbatim" | "warn" => (Mode::Keep, true),
            "strip" => (Mode::Strip, false),
            "warn-strip" => (Mode::Strip, true),
            "abort" => (Mode::Abort, false),
            "strip-if-invalid" | "sign-if-invalid" | "abort-if-invalid" => {
                return Err(not_supported(what, value));
            }
            _ if value.starts_with("sign-if-invalid=") => return Err(not_supported(what, value)),
            _ => {
                let why = format!("usage: unknown --signed-{what} mode '{value}'");
                return Err(CliError::Exit(129, why));
            }
        };
        if !(in_stream && self.is_fixed) {
            *self = Self {
                mode,
                warn,
                is_fixed: !in_stream,
            };
        }
        Ok(())
    }

    /// Whether the signature is kept. `signed` is `commit` or `tag`.
    fn keeps(self, signed: &str, kept: &str, stripped: &str) -> CliResult<bool> {
        if self.mode == Mode::Abort {
            return Err(CliError::fatal(format!(
                "encountered signed {signed}; use --signed-{signed}s=<mode> to handle it"
            )));
        }
        let keep = self.mode == Mode::Keep;
        if self.warn {
            eprintln!("warning: {}", if keep { kept } else { stripped });
        }
        Ok(keep)
    }
}

fn not_supported(what: &str, value: &str) -> CliError {
    CliError::fatal(format!("--signed-{what}={value} is not supported yet"))
}

/// The signatures of a commit, one for each object format.
#[derive(Default)]
pub(super) struct CommitSignatures {
    sha1: Option<Vec<u8>>,
    sha256: Option<Vec<u8>>,
}

impl CommitSignatures {
    /// The lines `gpgsig <object format> <signature format>`, each with its `data`.
    pub(super) fn read(reader: &mut StreamReader<'_>, signed: Signed) -> CliResult<Self> {
        let mut found = Self::default();
        while let Some(rest) = reader.after("gpgsig ") {
            let keeps = signed.keeps(
                "commit",
                "importing a commit signature verbatim",
                "stripping a commit signature",
            )?;
            if !keeps {
                reader.data()?;
                continue;
            }
            let (algorithm, format) = rest.split_once(' ').ok_or_else(|| {
                CliError::fatal(format!(
                    "expected gpgsig format: 'gpgsig <hash-algo> <signature-format>', \
                     got 'gpgsig {rest}'"
                ))
            })?;
            let (place, name) = match algorithm {
                "sha1" => (&mut found.sha1, "SHA-1"),
                "sha256" => (&mut found.sha256, "SHA-256"),
                _ => {
                    return Err(CliError::fatal(format!(
                        "unknown git hash algorithm in gpgsig: '{algorithm}'"
                    )));
                }
            };
            match format {
                "openpgp" | "x509" | "ssh" => {}
                "unknown" => eprintln!("warning: 'unknown' signature format in gpgsig"),
                _ => {
                    return Err(CliError::fatal(format!(
                        "invalid signature format in gpgsig: '{format}'"
                    )));
                }
            }
            let data = reader.data()?;
            if place.is_some() {
                eprintln!(
                    "warning: multiple {name} signatures found, ignoring additional signature"
                );
            } else {
                *place = Some(data);
            }
        }
        Ok(found)
    }

    /// Put the signatures behind the other headers of an encoded commit.
    pub(super) fn add_to(&self, commit: &mut Vec<u8>) {
        let mut headers = Vec::new();
        for (name, signature) in [("gpgsig", &self.sha1), ("gpgsig-sha256", &self.sha256)] {
            let Some(signature) = signature else { continue };
            headers.extend_from_slice(name.as_bytes());
            for line in signature.split(|&b| b == b'\n') {
                headers.push(b' ');
                headers.extend_from_slice(line);
                headers.push(b'\n');
            }
        }
        if let Some(end) = commit.windows(2).position(|two| two == b"\n\n") {
            commit.splice(end + 1..end + 1, headers);
        }
    }
}

/// The message of a tag, with its signature or without it.
pub(super) fn tag_message(name: &str, mut message: Vec<u8>, signed: Signed) -> CliResult<Vec<u8>> {
    let Some(at) = signature_start(&message) else {
        return Ok(message);
    };
    let keeps = signed.keeps(
        "tag",
        &format!("importing a tag signature verbatim for tag '{name}'"),
        &format!("stripping a tag signature for tag '{name}'"),
    )?;
    if !keeps {
        message.truncate(at);
    }
    Ok(message)
}

/// Where the last line begins that opens a signature.
fn signature_start(message: &[u8]) -> Option<usize> {
    const BEGINNINGS: [&[u8]; 4] = [
        b"-----BEGIN PGP SIGNATURE-----",
        b"-----BEGIN PGP MESSAGE-----",
        b"-----BEGIN SSH SIGNATURE-----",
        b"-----BEGIN SIGNED MESSAGE-----",
    ];
    let mut found = None;
    let mut start = 0;
    for line in message.split_inclusive(|&b| b == b'\n') {
        if BEGINNINGS.iter().any(|begin| line.starts_with(begin)) {
            found = Some(start);
        }
        start += line.len();
    }
    found
}
