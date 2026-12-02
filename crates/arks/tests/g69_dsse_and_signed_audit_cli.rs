//! G69 end-to-end tests: `arks serve audit-verify` CLI signed audit chain verification
//! and `in-toto` DSSE / SLSA Provenance v1.0 attestation + branch ruleset fail-closed gating.
//!
//! Spec: `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §10.1–§10.2 (`G69`).

#![forbid(unsafe_code)]

use arks_kinetic::atomic::sha256_hex;
use arks_kinetic::attest::{AttestationSpec, record_attestation, record_signed_attestation};
use arks_kinetic::dsse::{
    DsseEnvelope, DsseSignature, SIGSTORE_BUNDLE_MEDIA_TYPE, SigstoreBundle,
    parse_ed25519_verifying_key, sign_attestation_dsse, to_sigstore_bundle,
    verify_attestation_dsse, verify_sigstore_bundle_dsse,
};
use arks_kinetic::envelope::ChangeUid;
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_server::Pusher;
use arks_server::ref_gate::{GateReject, GatedRefUpdate, enforce_branch_rules_and_policy};
use arks_server::web_ui::admin_2fa::{
    AuditVerifyReport, record_audit, verify_audit_chain_detailed,
};
use arks_server::web_ui::store::{BranchRule, ForgeStore, active_forge_dir};
use arks_store::ObjectStore;
use base64::Engine as _;
use ed25519_dalek::SigningKey;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks_cmd() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("ARKS_PERSONALITY", "arks")
        .stdin(Stdio::null());
    c
}

fn run_audit_verify(args: &[&str]) -> Output {
    let mut full = Vec::with_capacity(args.len() + 2);
    full.push("serve");
    full.push("audit-verify");
    full.extend_from_slice(args);
    arks_cmd()
        .args(&full)
        .output()
        .expect("spawn arks serve audit-verify")
}

fn stdout_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_str(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn init_empty_bare_repo(root: &Path) {
    fs::create_dir_all(root.join("objects")).unwrap();
    fs::create_dir_all(root.join("refs").join("heads")).unwrap();
    fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
}

fn make_commit(
    repo: &mut Repository,
    parents: Vec<Oid>,
    files: &[(&str, &[u8])],
    msg: &str,
) -> (Oid, Oid) {
    let fmt = repo.object_format();
    let mut entries = Vec::new();
    for (name, content) in files {
        let blob_oid = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
            .unwrap();
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).to_string(),
            oid: blob_oid,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let tree_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Tree, Tree { entries }.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "g69-test".into(),
        email: "g69-local".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: msg.into(),
    };
    let commit_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();
    (commit_oid, tree_oid)
}

#[test]
fn arks_serve_audit_verify_cli_passes_signed_and_detects_tampering() {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path();
    init_empty_bare_repo(bare);
    let bare_str = bare.to_str().unwrap();

    record_audit(bare, "alice", "repo.settings_updated", "branch:main");
    record_audit(bare, "bob", "user.role_updated", "carol -> maintainer");
    record_audit(bare, "alice", "lease.force_unlocked", "refs/heads/release");

    // Direct library verification confirms expected signed report shape.
    let direct: AuditVerifyReport = verify_audit_chain_detailed(bare, true).unwrap();
    assert!(direct.valid);
    assert_eq!(direct.entries, 3);
    assert_eq!(direct.signed_entries, 3);
    assert_eq!(direct.unsigned_entries, 0);
    assert!(direct.key_id.as_deref().is_some_and(|k| !k.is_empty()));

    // 1. CLI `--require-signed --json` exits 0 and reports 3 signed entries + key_id.
    let ok_out = run_audit_verify(&["--repo", bare_str, "--require-signed", "--json"]);
    assert!(
        ok_out.status.success(),
        "audit-verify should succeed: stdout={} stderr={}",
        stdout_str(&ok_out),
        stderr_str(&ok_out)
    );
    let ok_json: Value = serde_json::from_str(stdout_str(&ok_out).trim()).unwrap();
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["valid"], true);
    assert_eq!(ok_json["entries"], 3);
    assert_eq!(ok_json["signed_entries"], 3);
    assert_eq!(ok_json["unsigned_entries"], 0);
    assert!(ok_json["key_id"].as_str().is_some_and(|k| !k.is_empty()));

    // Human-readable output, `--help`, and fail-closed unknown flag check.
    let human_out = run_audit_verify(&["--repo", bare_str, "--require-signed"]);
    assert!(human_out.status.success(), "{}", stderr_str(&human_out));
    assert!(
        stdout_str(&human_out)
            .contains("audit chain verified: 3 entries (3 signed, 0 unsigned, key_id="),
        "unexpected human output: {}",
        stdout_str(&human_out)
    );
    let help_out = run_audit_verify(&["--help"]);
    assert!(help_out.status.success());
    assert!(stdout_str(&help_out).contains("audit-verify"));
    let bad_flag_out = run_audit_verify(&["--repo", bare_str, "--unknown-flag"]);
    assert!(
        !bad_flag_out.status.success(),
        "unknown flag must fail closed"
    );

    // 2. Corrupt a single character of entry #2's `target` -> CLI fails closed with JSON envelope.
    let audit_path = active_forge_dir(bare).join("audit.jsonl");
    let orig_raw = fs::read_to_string(&audit_path).unwrap();
    let orig_lines: Vec<&str> = orig_raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(orig_lines.len(), 3);

    let mut entry2: Value = serde_json::from_str(orig_lines[1]).unwrap();
    let orig_target = entry2["target"].as_str().unwrap().to_string();
    assert!(orig_target.ends_with("maintainer"));
    let tampered_target = format!("{}s", &orig_target[..orig_target.len() - 1]);
    assert_eq!(tampered_target.len(), orig_target.len());
    entry2["target"] = Value::String(tampered_target);
    let tampered_target_raw = format!(
        "{}\n{}\n{}\n",
        orig_lines[0],
        serde_json::to_string(&entry2).unwrap(),
        orig_lines[2]
    );
    fs::write(&audit_path, &tampered_target_raw).unwrap();

    let tamper_out = run_audit_verify(&["--repo", bare_str, "--require-signed", "--json"]);
    assert!(
        !tamper_out.status.success(),
        "tampered target must fail audit-verify"
    );
    let tamper_json: Value = serde_json::from_str(stdout_str(&tamper_out).trim()).unwrap();
    assert_eq!(tamper_json["ok"], false);
    assert_eq!(tamper_json["error"]["code"], "audit_verify_failed");
    assert!(
        tamper_json["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
    assert!(
        tamper_json["error"]["hint"]
            .as_str()
            .is_some_and(|h| !h.is_empty())
    );

    // 3. Restore `audit.jsonl`, flip a byte in entry #2's Ed25519 `signature` -> CLI fails closed.
    fs::write(&audit_path, &orig_raw).unwrap();
    let mut sig_entry: Value = serde_json::from_str(orig_lines[1]).unwrap();
    let sig_b64 = sig_entry["signature"].as_str().unwrap();
    let mut sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64)
        .unwrap();
    assert_eq!(sig_bytes.len(), 64);
    sig_bytes[0] ^= 0x01;
    sig_entry["signature"] =
        Value::String(base64::engine::general_purpose::STANDARD.encode(&sig_bytes));
    let tampered_sig_raw = format!(
        "{}\n{}\n{}\n",
        orig_lines[0],
        serde_json::to_string(&sig_entry).unwrap(),
        orig_lines[2]
    );
    fs::write(&audit_path, &tampered_sig_raw).unwrap();

    let bad_sig_out = run_audit_verify(&["--repo", bare_str, "--require-signed", "--json"]);
    assert!(
        !bad_sig_out.status.success(),
        "flipped signature byte must fail audit-verify"
    );
    let bad_sig_json: Value = serde_json::from_str(stdout_str(&bad_sig_out).trim()).unwrap();
    assert_eq!(bad_sig_json["ok"], false);
    assert_eq!(bad_sig_json["error"]["code"], "audit_verify_failed");

    // Restoring original log verifies cleanly again.
    fs::write(&audit_path, &orig_raw).unwrap();
    let restored_out = run_audit_verify(&["--repo", bare_str, "--require-signed", "--json"]);
    assert!(restored_out.status.success());

    // 4. Legacy unsigned hash-chained entry passes default `audit-verify` but fails `--require-signed`.
    let legacy_tmp = TempDir::new().unwrap();
    let legacy_bare = legacy_tmp.path();
    init_empty_bare_repo(legacy_bare);
    let legacy_str = legacy_bare.to_str().unwrap();

    let mut legacy_val: Value = serde_json::from_str(orig_lines[0]).unwrap();
    let legacy_obj = legacy_val.as_object_mut().unwrap();
    legacy_obj.remove("signature");
    legacy_obj.remove("sig_alg");
    legacy_obj.remove("key_id");

    let legacy_forge = active_forge_dir(legacy_bare);
    fs::create_dir_all(&legacy_forge).unwrap();
    fs::write(
        legacy_forge.join("audit.jsonl"),
        format!("{}\n", serde_json::to_string(&legacy_val).unwrap()),
    )
    .unwrap();

    let legacy_default = run_audit_verify(&["--repo", legacy_str, "--json"]);
    assert!(
        legacy_default.status.success(),
        "legacy unsigned entry must pass default audit-verify: stdout={} stderr={}",
        stdout_str(&legacy_default),
        stderr_str(&legacy_default)
    );
    let legacy_json: Value = serde_json::from_str(stdout_str(&legacy_default).trim()).unwrap();
    assert_eq!(legacy_json["ok"], true);
    assert_eq!(legacy_json["valid"], true);
    assert_eq!(legacy_json["entries"], 1);
    assert_eq!(legacy_json["signed_entries"], 0);
    assert_eq!(legacy_json["unsigned_entries"], 1);
    assert!(legacy_json["key_id"].is_null());

    let legacy_strict = run_audit_verify(&["--repo", legacy_str, "--require-signed", "--json"]);
    assert!(
        !legacy_strict.status.success(),
        "legacy unsigned entry must fail --require-signed"
    );
    let legacy_strict_json: Value =
        serde_json::from_str(stdout_str(&legacy_strict).trim()).unwrap();
    assert_eq!(legacy_strict_json["ok"], false);
    assert_eq!(legacy_strict_json["error"]["code"], "audit_verify_failed");
}

#[test]
fn dsse_slsa_attestation_and_branch_ruleset_fail_closed_e2e() {
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path();
    init_empty_bare_repo(bare);

    let mut repo = Repository::open(bare).unwrap();
    let (c1, _) = make_commit(&mut repo, Vec::new(), &[("lib.rs", b"v1\n")], "initial\n");
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    let (c2, c2_tree) = make_commit(&mut repo, vec![c1], &[("lib.rs", b"v2\n")], "signed-v2\n");

    let trusted_sk = SigningKey::from_bytes(&[0x42u8; 32]);
    let trusted_vk = trusted_sk.verifying_key();
    let vk_hex: String = trusted_vk
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(parse_ed25519_verifying_key(&vk_hex).unwrap(), trusted_vk);

    let wrong_sk = SigningKey::from_bytes(&[0x99u8; 32]);
    let wrong_vk = wrong_sk.verifying_key();

    ForgeStore::update(repo.common_dir(), |s| {
        s.branch_rules.push(BranchRule {
            pattern: "main".into(),
            require_pr: false,
            block_force_push: false,
            block_delete: false,
            required_reviews: 0,
            require_attestation: false,
            require_signed_attestation: true,
            trusted_attestation_keys: vec![vk_hex.clone()],
        });
    })
    .unwrap();

    let push_upd = GatedRefUpdate {
        refname: "refs/heads/main".into(),
        old_oid: Some(c1),
        new_oid: Some(c2),
        allow_non_ff: false,
        pusher: Pusher::local(),
        allow_internal_arks_ref: false,
        trigger_ci: false,
    };

    // 1. Push with no attestation is rejected fail-closed.
    let err_none = enforce_branch_rules_and_policy(&repo, &push_upd).unwrap_err();
    assert!(
        matches!(
            err_none,
            GateReject::PreconditionFailed(_) | GateReject::Forbidden(_)
        ),
        "expected policy rejection without attestation, got {err_none:?}"
    );

    // 2. Push with unsigned passing attestation is still rejected fail-closed.
    let change_uid = ChangeUid::generate().to_base32();
    let unsigned_att = record_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: change_uid.clone(),
            commit_oid: c2.to_hex(),
            tree_oid: c2_tree.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: sha256_hex(b"unsigned-pass"),
            policy_id: "g69-ci".into(),
            actor: "ci-runner".into(),
            prev_attest_oid: None,
        },
    )
    .unwrap();
    assert!(unsigned_att.dsse_envelope.is_none());
    let err_unsigned = enforce_branch_rules_and_policy(&repo, &push_upd).unwrap_err();
    assert!(
        matches!(
            err_unsigned,
            GateReject::PreconditionFailed(_) | GateReject::Forbidden(_)
        ),
        "expected policy rejection for unsigned attestation, got {err_unsigned:?}"
    );

    // 3. Push with wrong-key DSSE attestation is still rejected fail-closed.
    let wrong_att = record_signed_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid: change_uid.clone(),
            commit_oid: c2.to_hex(),
            tree_oid: c2_tree.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: sha256_hex(b"wrong-key-pass"),
            policy_id: "g69-ci".into(),
            actor: "untrusted-runner".into(),
            prev_attest_oid: Some(unsigned_att.attest_oid.clone()),
        },
        &wrong_sk,
    )
    .unwrap();
    assert!(verify_attestation_dsse(&wrong_att, &[wrong_vk]).is_ok());
    assert!(verify_attestation_dsse(&wrong_att, &[trusted_vk]).is_err());
    let err_wrong_key = enforce_branch_rules_and_policy(&repo, &push_upd).unwrap_err();
    assert!(
        matches!(
            err_wrong_key,
            GateReject::PreconditionFailed(_) | GateReject::Forbidden(_)
        ),
        "expected policy rejection for untrusted DSSE key, got {err_wrong_key:?}"
    );

    // 4. Push succeeds after recording a DSSE attestation signed by the trusted Ed25519 key.
    let signed_att = record_signed_attestation(
        repo.common_dir(),
        AttestationSpec {
            change_uid,
            commit_oid: c2.to_hex(),
            tree_oid: c2_tree.to_hex(),
            command: vec!["cargo".into(), "test".into()],
            exit_code: 0,
            stdout_digest: sha256_hex(b"trusted-pass"),
            policy_id: "g69-ci".into(),
            actor: "trusted-runner".into(),
            prev_attest_oid: Some(wrong_att.attest_oid.clone()),
        },
        &trusted_sk,
    )
    .unwrap();
    let verified = verify_attestation_dsse(&signed_att, &[trusted_vk]).unwrap();
    assert_eq!(verified.commit_oid, c2.to_hex());
    assert_eq!(verified.tree_oid, c2_tree.to_hex());
    assert_eq!(verified.policy_id, "g69-ci");

    enforce_branch_rules_and_policy(&repo, &push_upd)
        .expect("trusted DSSE signed attestation must allow branch update");

    // 5. Sigstore Bundle v0.3 round-trip and tamper rejection.
    let envelope: DsseEnvelope = sign_attestation_dsse(&signed_att, &trusted_sk).unwrap();
    let bundle = to_sigstore_bundle(&envelope, &trusted_vk);
    assert_eq!(bundle.media_type, SIGSTORE_BUNDLE_MEDIA_TYPE);

    let bundle_json = serde_json::to_string(&bundle).unwrap();
    let roundtripped: SigstoreBundle = serde_json::from_str(&bundle_json).unwrap();
    let verified_bundle =
        verify_sigstore_bundle_dsse(&roundtripped, &signed_att, &[trusted_vk]).unwrap();
    assert_eq!(verified_bundle, verified);

    // Untrusted key fails closed.
    assert!(verify_sigstore_bundle_dsse(&roundtripped, &signed_att, &[wrong_vk]).is_err());

    // Tampered DSSE payload fails closed.
    let mut tampered_payload = bundle.clone();
    let mut payload_bytes = base64::engine::general_purpose::STANDARD
        .decode(&tampered_payload.dsse_envelope.payload)
        .unwrap();
    payload_bytes.push(b' ');
    tampered_payload.dsse_envelope.payload =
        base64::engine::general_purpose::STANDARD.encode(&payload_bytes);
    assert!(verify_sigstore_bundle_dsse(&tampered_payload, &signed_att, &[trusted_vk]).is_err());

    // Tampered Ed25519 signature fails closed.
    let mut tampered_sig = bundle.clone();
    let mut sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(&tampered_sig.dsse_envelope.signatures[0].sig)
        .unwrap();
    sig_bytes[0] ^= 0x01;
    tampered_sig.dsse_envelope.signatures = vec![DsseSignature {
        keyid: tampered_sig.dsse_envelope.signatures[0].keyid.clone(),
        sig: base64::engine::general_purpose::STANDARD.encode(&sig_bytes),
    }];
    assert!(verify_sigstore_bundle_dsse(&tampered_sig, &signed_att, &[trusted_vk]).is_err());

    // Tampered Sigstore mediaType fails closed.
    let mut tampered_media = bundle;
    tampered_media.media_type = "application/vnd.dev.sigstore.bundle+json;version=0.1".into();
    assert!(verify_sigstore_bundle_dsse(&tampered_media, &signed_att, &[trusted_vk]).is_err());
}
