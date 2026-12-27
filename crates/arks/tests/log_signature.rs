//! Where `--show-signature` puts what it knows.
//!
//! Cite: <https://git-scm.com/docs/git-log> (`--show-signature`). Every row was measured with
//! git 2.43.0 and 2.56.1. It needs `ssh-keygen`, which says whether the signature is good.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// The signer's public key; the private one is gone.
const ALLOWED: &str = "a@example.com ssh-ed25519 \
    AAAAC3NzaC1lZDI1NTE5AAAAIKmEcfi6heXHyvJ9gkCrMDKAayz3a2N3S/Psk4c99bxA\n";

const COMMIT: &str = "\
tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904
author A <a@example.com> 1700000000 +0000
committer A <a@example.com> 1700000000 +0000
gpgsig -----BEGIN SSH SIGNATURE-----
 U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgqYRx+LqF5cfK8n2CQKswMoBrLP
 drY3dL8+yThz31vEAAAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5
 AAAAQKriRkmDIG4kpCDDk8MRIx1OyUsTltYpHLwK4cVr+jySJXf2FnDJYnXX4LYBDzArEY
 WF0HFWVei90OXB/oj6qQU=
 -----END SSH SIGNATURE-----

signed
";

fn output(dir: &Path, args: &str, input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(args.split(' '))
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-config"))
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{args}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
#[cfg_attr(windows, ignore = "not measured with the ssh-keygen of Windows")]
fn the_signature_stands_before_the_text() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    output(at, "init -q -b main", "");
    fs::write(at.join("allowed"), ALLOWED).unwrap();
    output(at, "config gpg.ssh.allowedSignersFile allowed", "");
    output(at, "mktree", "");
    let id = output(at, "hash-object -t commit -w --stdin", COMMIT);
    let id = id.trim();
    output(at, &format!("update-ref refs/heads/main {id}"), "");

    let medium = output(at, "log --show-signature", "");
    let good = medium.lines().nth(1).unwrap();
    assert!(
        good.starts_with("Good \"git\" signature for a@"),
        "{medium}"
    );
    let short = &id[..7];
    for (args, want) in [
        ("log --oneline", format!("{short} {good}\nsigned\n")),
        ("show -s --oneline", format!("{short} {good}\nsigned\n")),
        ("log -z --oneline", format!("{short} {good}\nsigned\0")),
        (
            "log --oneline --graph",
            format!("* {short} {good}\n  signed\n"),
        ),
        ("log --format=%s", format!("{good}\nsigned\n")),
        ("log --pretty=format:%s", format!("{good}\nsigned")),
        ("log --format=", format!("{good}\n")),
        (
            "log --pretty=reference",
            format!("{good}\n{short} (signed, 2023-11-14)\n"),
        ),
    ] {
        let args = format!("{args} --show-signature");
        assert_eq!(output(at, &args, ""), want, "{args}");
    }
    let mail = output(at, "log --pretty=email --show-signature", "");
    assert_eq!(mail.lines().nth(1), Some(good), "{mail}");
    assert_eq!(
        output(at, "-c log.showSignature=true log --oneline", ""),
        format!("{short} {good}\nsigned\n")
    );
    assert_eq!(output(at, "log --oneline", ""), format!("{short} signed\n"));
}
