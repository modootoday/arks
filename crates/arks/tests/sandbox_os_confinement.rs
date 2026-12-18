//! Integration tests for `arks sandbox eval` OS confinement, env scrubbing, timeout,
//! and confinement attestation binding.

use arks_kinetic::has_valid_confined_attestation;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

struct TestRepo {
    _root: TempDir,
    repo_dir: PathBuf,
    git_config: PathBuf,
}

impl TestRepo {
    fn new() -> Self {
        let root = TempDir::new().expect("create temp root");
        let repo_dir = root.path().join("repo");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        let git_config = root.path().join("empty.gitconfig");
        fs::write(&git_config, b"").expect("write empty gitconfig");

        let me = Self {
            _root: root,
            repo_dir,
            git_config,
        };
        let init_out = me.cmd(&["init", "--kinetic"]).output().expect("arks init");
        assert!(
            init_out.status.success(),
            "arks init --kinetic failed: {}",
            String::from_utf8_lossy(&init_out.stderr)
        );
        fs::write(me.repo_dir.join("README.md"), b"# sandbox confinement\n").expect("write README");
        let add_out = me.cmd(&["add", "README.md"]).output().expect("arks add");
        assert!(
            add_out.status.success(),
            "arks add failed: {}",
            String::from_utf8_lossy(&add_out.stderr)
        );
        let commit_out = me
            .cmd(&["commit", "-m", "initial commit"])
            .output()
            .expect("arks commit");
        assert!(
            commit_out.status.success(),
            "arks commit failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );
        me
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(arks_bin());
        cmd.args(args)
            .current_dir(&self.repo_dir)
            .env("ARKS_PERSONALITY", "arks")
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com");
        cmd
    }

    fn fork_sandbox(&self, prefix: &str) -> String {
        let out = self
            .cmd(&[
                "sandbox", "fork", "--count", "1", "--cow", "--prefix", prefix, "--json",
            ])
            .output()
            .expect("sandbox fork");
        assert!(
            out.status.success(),
            "sandbox fork failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).expect("parse fork json");
        v["sandboxes"][0]["id"]
            .as_str()
            .expect("sandbox id")
            .to_string()
    }

    fn common_dir(&self) -> PathBuf {
        self.repo_dir.join(".git")
    }
}

fn eval_json(repo: &TestRepo, extra_envs: &[(&str, &str)], args: &[&str]) -> (i32, Value) {
    let mut cmd = repo.cmd(args);
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run sandbox eval");
    let code = out.status.code().unwrap_or(1);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid eval json ({e}): stdout={} stderr={stderr}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    (code, v)
}

#[cfg(unix)]
#[test]
fn sandbox_eval_scrubs_secrets_and_honors_pass_env() {
    let repo = TestRepo::new();
    let sbx = repo.fork_sandbox("env");

    let (code, val) = eval_json(
        &repo,
        &[
            ("ANTHROPIC_API_KEY", "sk-secret-anthropic"),
            ("AWS_SECRET_ACCESS_KEY", "aws-secret-value"),
            ("MY_CUSTOM_AUTH_TOKEN", "custom-secret-value"),
            ("ARKS_ALLOW_KEEP_VAR", "passed-through-ok"),
        ],
        &[
            "sandbox",
            "eval",
            &sbx,
            "--pass-env",
            "ARKS_ALLOW_KEEP_VAR",
            "--json",
            "--",
            "sh",
            "-c",
            "printf '%s|%s|%s|%s' \"${ANTHROPIC_API_KEY:-}\" \"${AWS_SECRET_ACCESS_KEY:-}\" \"${MY_CUSTOM_AUTH_TOKEN:-}\" \"${ARKS_ALLOW_KEEP_VAR:-}\"",
        ],
    );
    assert_eq!(code, 0, "eval should succeed: {val}");
    assert_eq!(val["ok"], Value::Bool(true));
    assert_eq!(
        val["stdout"].as_str(),
        Some("|||passed-through-ok"),
        "secret env vars must be scrubbed while --pass-env is preserved: {val}"
    );
    assert_eq!(val["confinement"]["env_scrubbed"], Value::Bool(true));
    assert!(
        val["confinement"]["scrubbed_env_count"]
            .as_u64()
            .unwrap_or(0)
            >= 3
    );
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_eval_confinement_blocks_git_dir_and_outside_writes_on_linux() {
    let repo = TestRepo::new();
    let sbx = repo.fork_sandbox("linux");
    let outside_dir = TempDir::new().expect("outside dir");
    let outside_target = outside_dir.path().join("escaped.txt");
    let git_pwned = repo.repo_dir.join(".git").join("pwned-by-sandbox");

    let script = format!(
        "if touch '{}' 2>/dev/null; then echo git_escape; exit 2; fi; \
         if touch '{}' 2>/dev/null; then echo outside_escape; exit 3; fi; \
         echo ok > inside_eval.txt && cat inside_eval.txt",
        git_pwned.display(),
        outside_target.display(),
    );

    let (code, val) = eval_json(
        &repo,
        &[],
        &[
            "sandbox",
            "eval",
            &sbx,
            "--confinement",
            "strict",
            "--policy",
            "strict-ci",
            "--json",
            "--",
            "sh",
            "-c",
            &script,
        ],
    );
    assert_eq!(
        code, 0,
        "strict eval should block escapes and succeed: {val}"
    );
    assert_eq!(val["ok"], Value::Bool(true));
    assert_eq!(val["stdout"].as_str().map(str::trim), Some("ok"));
    assert!(!git_pwned.exists(), ".git must remain unwritable");
    assert!(
        !outside_target.exists(),
        "outside dir must remain unwritable"
    );

    assert_eq!(val["confinement"]["enforced"], Value::Bool(true));
    assert_eq!(val["confinement"]["git_dir_protected"], Value::Bool(true));
    let commit_oid = val["attestation"]["commit_oid"]
        .as_str()
        .expect("commit_oid");
    let tree_oid = val["attestation"]["tree_oid"].as_str().expect("tree_oid");
    assert!(
        has_valid_confined_attestation(&repo.common_dir(), commit_oid, tree_oid, false)
            .expect("has_valid_confined_attestation"),
        "attestation must validate as confined for commit/tree"
    );
}

#[cfg(unix)]
#[test]
fn sandbox_eval_timeout_kills_runaway_process_and_fails_closed() {
    let repo = TestRepo::new();
    let sbx = repo.fork_sandbox("tmo");

    let started = std::time::Instant::now();
    let (code, val) = eval_json(
        &repo,
        &[],
        &[
            "sandbox",
            "eval",
            &sbx,
            "--confinement",
            "none",
            "--timeout-secs",
            "1",
            "--json",
            "--",
            "sh",
            "-c",
            "sleep 10",
        ],
    );
    let elapsed = started.elapsed();
    assert_ne!(code, 0, "timed out eval must exit non-zero");
    assert_eq!(val["ok"], Value::Bool(false));
    assert_eq!(val["timed_out"], Value::Bool(true));
    assert_eq!(val["attestation"]["exit_code"], serde_json::json!(124));
    assert!(
        val["stderr"].as_str().unwrap_or("").contains("timeout"),
        "stderr should report timeout: {val}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "timeout must kill child process group promptly, took {elapsed:?}"
    );
}

#[test]
fn sandbox_eval_confinement_none_records_unconfined_attestation() {
    let repo = TestRepo::new();
    let sbx = repo.fork_sandbox("none");

    let (code, val) = eval_json(
        &repo,
        &[],
        &[
            "sandbox",
            "eval",
            &sbx,
            "--confinement",
            "none",
            "--json",
            "--",
            arks_bin(),
            "--version",
        ],
    );
    assert_eq!(code, 0, "unconfined eval should succeed: {val}");
    assert_eq!(val["ok"], Value::Bool(true));
    assert_eq!(
        val["confinement"]["requested_mode"],
        serde_json::json!("none")
    );
    assert_eq!(val["confinement"]["backend"], serde_json::json!("none"));
    assert_eq!(val["confinement"]["enforced"], Value::Bool(false));
    assert_eq!(val["confinement"]["env_scrubbed"], Value::Bool(false));
    assert_eq!(
        val["confinement"]["scrubbed_env_count"],
        serde_json::json!(0)
    );

    let commit_oid = val["attestation"]["commit_oid"]
        .as_str()
        .expect("commit_oid");
    let tree_oid = val["attestation"]["tree_oid"].as_str().expect("tree_oid");
    assert!(
        !has_valid_confined_attestation(&repo.common_dir(), commit_oid, tree_oid, false)
            .expect("has_valid_confined_attestation"),
        "confinement=none must NOT satisfy has_valid_confined_attestation"
    );

    let att_file: &Path = Path::new(val["log_path"].as_str().expect("log_path"));
    assert!(att_file.exists(), "attestation log file should exist");
}
