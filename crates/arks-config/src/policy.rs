//! Zero-dependency `.arks/policy.toml` repository workflow policy parser and renderer.
//!
//! Cite: `.spec/sot/arks-policy-effects-and-multi-cli-hooks.sot.md` (#763).

use std::fs;
use std::path::{Path, PathBuf};

/// Relative path from repository root to the workflow policy manifest.
pub const POLICY_REL_PATH: &str = ".arks/policy.toml";

/// Trunk landing workflow mode declared under `[trunk].mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrunkMode {
    Lander,
    PrSquash,
    Direct,
}

impl TrunkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lander => "lander",
            Self::PrSquash => "pr-squash",
            Self::Direct => "direct",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "lander" => Ok(Self::Lander),
            "pr-squash" => Ok(Self::PrSquash),
            "direct" => Ok(Self::Direct),
            other => Err(format!(
                "invalid trunk.mode `{other}` (expected \"lander\", \"pr-squash\", or \"direct\")"
            )),
        }
    }
}

/// `[trunk]` section of `.arks/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrunkPolicy {
    pub branch: Option<String>,
    pub mode: Option<TrunkMode>,
    pub integrate: Option<String>,
    pub attach_head: Option<bool>,
    pub require_hooks: bool,
    pub land_command: Option<String>,
}

/// `[refs]` section of `.arks/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefsPolicy {
    pub protected: Vec<String>,
    pub forbid_force: bool,
    pub forbid_new_branches: bool,
}

/// Governance policy for anonymous drafts in a shared main checkout (`#786`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftInMainCheckoutPolicy {
    Allow,
    Warn,
    Deny,
}

impl DraftInMainCheckoutPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Warn => "warn",
            Self::Deny => "deny",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "allow" => Ok(Self::Allow),
            "warn" => Ok(Self::Warn),
            "deny" => Ok(Self::Deny),
            other => Err(format!(
                "invalid kinetic.draft_in_main_checkout `{other}` (expected \"allow\", \"warn\", or \"deny\")"
            )),
        }
    }
}

/// Checkout-scoped `[kinetic.main_checkout]` / `[kinetic.workspace]` rules (`#789`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KineticScopeRules {
    pub allow: Option<Vec<String>>,
    pub deny: Vec<String>,
}

/// `[kinetic]` section of `.arks/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KineticPolicy {
    pub allow: Option<Vec<String>>,
    pub deny: Vec<String>,
    pub main_checkout: KineticScopeRules,
    pub workspace: KineticScopeRules,
    pub publish: Option<bool>,
    pub require_lease: Option<bool>,
    pub draft_in_main_checkout: Option<DraftInMainCheckoutPolicy>,
}

/// `[workspace]` section of `.arks/policy.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspacePolicy {
    pub root: Option<String>,
    pub submodules: Option<String>,
}

/// `[worktree]` working-tree safety guards (`#789`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreePolicy {
    pub forbid_discard: bool,
    pub forbid_stage_all: bool,
    pub forbid_no_verify: bool,
}

/// `[override]` audited operator override configuration (`#789`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OverridePolicy {
    pub enabled: Option<bool>,
    pub allow_non_tty: bool,
}

/// `[agent]` plugin hook behavior configuration (`#808`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentPolicy {
    pub rewrite_git_reads: Option<bool>,
}

/// Parsed `.arks/policy.toml` repository workflow policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoPolicy {
    pub path: Option<PathBuf>,
    pub trunk: TrunkPolicy,
    pub refs: RefsPolicy,
    pub kinetic: KineticPolicy,
    pub workspace: WorkspacePolicy,
    pub worktree: WorktreePolicy,
    pub override_policy: OverridePolicy,
    pub agent: AgentPolicy,
}

impl RepoPolicy {
    /// Parse `.arks/policy.toml` text fail-closed with line numbers on malformed syntax.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut policy = Self::default();
        let mut section: Option<String> = None;

        let lines: Vec<&str> = raw.lines().collect();
        let mut idx = 0usize;
        while idx < lines.len() {
            let line_no = idx + 1;
            let stripped = strip_toml_comment(lines[idx]).trim();
            idx += 1;
            if stripped.is_empty() {
                continue;
            }
            if stripped.starts_with('[') {
                if !stripped.ends_with(']') || stripped.starts_with("[[") {
                    return Err(format!(
                        "line {line_no}: malformed section header `{stripped}`"
                    ));
                }
                let name = stripped[1..stripped.len() - 1].trim();
                match name {
                    "trunk"
                    | "refs"
                    | "kinetic"
                    | "kinetic.main_checkout"
                    | "kinetic.workspace"
                    | "workspace"
                    | "worktree"
                    | "override"
                    | "agent" => section = Some(name.to_string()),
                    other => {
                        return Err(format!(
                            "line {line_no}: unknown policy section `[{other}]` (allowed: [trunk], [refs], [kinetic], [kinetic.main_checkout], [kinetic.workspace], [workspace], [worktree], [override], [agent])"
                        ));
                    }
                }
                continue;
            }

            let Some(eq_pos) = find_top_level_eq(stripped) else {
                return Err(format!("line {line_no}: expected `key = value` assignment"));
            };
            let key = stripped[..eq_pos].trim();
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(format!("line {line_no}: invalid key `{key}`"));
            }

            let mut val_buf = stripped[eq_pos + 1..].trim().to_string();
            let start_line = line_no;
            if val_buf.starts_with('[') && !array_brackets_balanced(&val_buf) {
                while idx < lines.len() {
                    let next_stripped = strip_toml_comment(lines[idx]).trim();
                    idx += 1;
                    if !next_stripped.is_empty() {
                        val_buf.push(' ');
                        val_buf.push_str(next_stripped);
                    }
                    if array_brackets_balanced(&val_buf) {
                        break;
                    }
                }
                if !array_brackets_balanced(&val_buf) {
                    return Err(format!("line {start_line}: unterminated array literal"));
                }
            }

            let cur_section = section.as_deref().ok_or_else(|| {
                format!("line {start_line}: key `{key}` must appear inside a policy section (e.g. [trunk], [refs], [kinetic], [workspace], [worktree], [override])")
            })?;
            apply_key_value(&mut policy, cur_section, key, val_buf.trim(), start_line)?;
        }

        Ok(policy)
    }

    /// Read and parse `.arks/policy.toml` from `path`.
    pub fn load(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
        let mut parsed =
            Self::parse(&raw).map_err(|e| format!("invalid policy `{}`: {e}", path.display()))?;
        parsed.path = Some(path.to_path_buf());
        Ok(parsed)
    }

    /// Discover `.arks/policy.toml` walking upward from `start_dir`, stopping at the repository `.git` boundary.
    pub fn discover(start_dir: &Path) -> Result<Option<Self>, String> {
        let start = if start_dir.is_file() {
            start_dir.parent().unwrap_or(start_dir)
        } else {
            start_dir
        };
        let mut cur = Some(start);
        while let Some(dir) = cur {
            let candidate = dir.join(".arks").join("policy.toml");
            if candidate.is_file() {
                return Self::load(&candidate).map(Some);
            }
            if dir.join(".git").exists() {
                break;
            }
            cur = dir.parent();
        }
        Ok(None)
    }

    /// Normalize a branch or ref token into a full ref when bare.
    pub fn normalize_ref(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.starts_with("refs/") || trimmed == "HEAD" {
            trimmed.to_string()
        } else {
            format!("refs/heads/{trimmed}")
        }
    }

    /// Return `true` if `refname` matches any pattern in `[refs].protected`.
    pub fn is_ref_protected(&self, refname: &str) -> bool {
        let norm_target = Self::normalize_ref(refname);
        self.refs.protected.iter().any(|pat| {
            let norm_pat = Self::normalize_ref(pat);
            glob_match(&norm_pat, &norm_target) || glob_match(pat.trim(), refname.trim())
        })
    }

    /// Normalize a Kinetic verb (`workspace` -> `ws`) for rule matching.
    fn canonical_kinetic_verb(raw: &str) -> String {
        let lower = raw.trim().to_ascii_lowercase();
        if lower == "workspace" {
            "ws".to_string()
        } else {
            lower
        }
    }

    /// Return `true` when `rule` (`"<verb>"` or `"<verb> <sub>"`) matches `(verb, subcommand)`.
    pub fn kinetic_rule_matches(rule: &str, verb: &str, subcommand: Option<&str>) -> bool {
        let parts: Vec<&str> = rule.split_whitespace().collect();
        match parts.as_slice() {
            [v] => Self::canonical_kinetic_verb(v) == Self::canonical_kinetic_verb(verb),
            [v, sub] => {
                Self::canonical_kinetic_verb(v) == Self::canonical_kinetic_verb(verb)
                    && subcommand.is_some_and(|s| s.trim().eq_ignore_ascii_case(sub))
            }
            _ => false,
        }
    }

    /// Evaluate `[kinetic]` / `[kinetic.main_checkout]` / `[kinetic.workspace]` `deny` and `allow`
    /// rules against `(verb, subcommand)`, returning the violating policy key and label on denial.
    pub fn evaluate_kinetic_command(
        &self,
        verb: &str,
        subcommand: Option<&str>,
        is_main_checkout: bool,
        is_linked_workspace: bool,
    ) -> Result<(), (&'static str, String)> {
        let invoked = match subcommand {
            Some(sub) if !sub.trim().is_empty() => format!("{verb} {sub}"),
            _ => verb.to_string(),
        };
        if is_main_checkout
            && self
                .kinetic
                .main_checkout
                .deny
                .iter()
                .any(|r| Self::kinetic_rule_matches(r, verb, subcommand))
        {
            return Err(("kinetic.main_checkout.deny", invoked));
        }
        if is_linked_workspace
            && self
                .kinetic
                .workspace
                .deny
                .iter()
                .any(|r| Self::kinetic_rule_matches(r, verb, subcommand))
        {
            return Err(("kinetic.workspace.deny", invoked));
        }
        if self
            .kinetic
            .deny
            .iter()
            .any(|r| Self::kinetic_rule_matches(r, verb, subcommand))
        {
            return Err(("kinetic.deny", invoked));
        }

        // `kinetic`, `kinetic status`, and `kinetic help` stay exempt from `allow` lists
        // unless explicitly matched by a `deny` entry above.
        if Self::canonical_kinetic_verb(verb) == "kinetic"
            && matches!(subcommand, None | Some("status" | "help"))
        {
            return Ok(());
        }

        let (allow_key, allow_opt) =
            if is_main_checkout && self.kinetic.main_checkout.allow.is_some() {
                (
                    "kinetic.main_checkout.allow",
                    self.kinetic.main_checkout.allow.as_deref(),
                )
            } else if is_linked_workspace && self.kinetic.workspace.allow.is_some() {
                (
                    "kinetic.workspace.allow",
                    self.kinetic.workspace.allow.as_deref(),
                )
            } else {
                ("kinetic.allow", self.kinetic.allow.as_deref())
            };
        if let Some(allow_list) = allow_opt
            && !allow_list
                .iter()
                .any(|r| Self::kinetic_rule_matches(r, verb, subcommand))
        {
            return Err((allow_key, invoked));
        }
        Ok(())
    }

    /// Return `true` if the given Kinetic command verb is permitted by `[kinetic].allow`/`deny`.
    pub fn is_kinetic_verb_allowed(&self, verb: &str) -> bool {
        self.evaluate_kinetic_command(verb, None, false, false)
            .is_ok()
    }

    /// Return `true` unless `[kinetic].publish` is explicitly `false`.
    pub fn allows_kinetic_publish(&self) -> bool {
        self.kinetic.publish != Some(false)
    }

    /// Return `true` when `[kinetic].require_lease` is `true`.
    pub fn requires_kinetic_lease(&self) -> bool {
        self.kinetic.require_lease == Some(true)
    }

    /// Policy for creating anonymous drafts in the shared main checkout (default `Allow`).
    pub fn draft_in_main_checkout(&self) -> DraftInMainCheckoutPolicy {
        self.kinetic
            .draft_in_main_checkout
            .unwrap_or(DraftInMainCheckoutPolicy::Allow)
    }

    /// Render an active repository policy guidance banner for `arks agent skills show|install`.
    pub fn render_skill_banner(&self, skill_name: &str) -> String {
        let mut out = String::from("## Active Repository Policy (.arks/policy.toml)\n\n");
        if let Some(branch) = &self.trunk.branch {
            out.push_str(&format!("- **Trunk branch:** `{branch}`\n"));
        }
        if let Some(mode) = self.trunk.mode {
            out.push_str(&format!("- **Trunk landing mode:** `{}`\n", mode.as_str()));
            match mode {
                TrunkMode::Lander => {
                    if let Some(cmd) = &self.trunk.land_command {
                        out.push_str(&format!(
                            "- **Required landing workflow:** Direct pushes, `push --onto`, `lane push`, and `stack submit` are blocked by policy; land changes with `{cmd}`.\n"
                        ));
                    } else {
                        out.push_str(
                            "- **Required landing workflow:** Direct pushes, `push --onto`, `lane push`, and `stack submit` are blocked by policy; use the repository lander.\n",
                        );
                    }
                }
                TrunkMode::PrSquash => {
                    let branch = self.trunk.branch.as_deref().unwrap_or("main");
                    out.push_str(&format!(
                        "- **Required landing workflow:** Open a pull request for squash auto-merge; direct pushes to `{branch}` are blocked by policy.\n"
                    ));
                }
                TrunkMode::Direct => {
                    out.push_str("- **Required landing workflow:** Direct fast-forward landings are permitted subject to `[refs]` rules.\n");
                }
            }
        }
        if let Some(cmd) = &self.trunk.land_command
            && self.trunk.mode != Some(TrunkMode::Lander)
        {
            out.push_str(&format!("- **Configured land command:** `{cmd}`\n"));
        }
        if !self.refs.protected.is_empty() {
            let refs_joined = self
                .refs
                .protected
                .iter()
                .map(|r| format!("`{r}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("- **Protected refs:** {refs_joined}\n"));
        }
        if self.refs.forbid_force {
            out.push_str(
                "- **Force updates forbidden:** `--force`, `-f`, `--force-with-lease`, and `+refspec` are denied (`refs.forbid_force = true`).\n",
            );
        }
        if self.refs.forbid_new_branches {
            out.push_str(
                "- **New branches forbidden:** Trunk-only repository; creating branches (`branch`, `checkout -b`, `switch -c`, `bookmark create`, `stack submit`) is denied (`refs.forbid_new_branches = true`).\n",
            );
        }
        if let Some(allow) = &self.kinetic.allow {
            let verbs = if allow.is_empty() {
                "`(none)`".to_string()
            } else {
                allow
                    .iter()
                    .map(|v| format!("`{v}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!("- **Allowed Kinetic verbs:** {verbs}\n"));
        }
        if !self.allows_kinetic_publish() {
            out.push_str(
                "- **Kinetic publish disabled:** `refs/notes/arks/*` pushes, `history sync`, and `Arks-Change-Id` trailers are suppressed (`kinetic.publish = false`).\n",
            );
        }
        if self.requires_kinetic_lease() {
            out.push_str(
                "- **Lease-gated lane attribution:** `kinetic.require_lease = true` requires an active `arks lease acquire --lane <name>` or explicit `arks lane assign` (ambient `ARKS_LANE` auto-claim is disabled).\n",
            );
        }
        if let Some(integrate) = &self.trunk.integrate {
            out.push_str(&format!(
                "- **Default swarm integration mode:** `{integrate}` (`trunk.integrate = \"{integrate}\"`).\n"
            ));
        }
        if let Some(attach) = self.trunk.attach_head {
            out.push_str(&format!(
                "- **Swarm integrate `HEAD` reattach:** `{attach}` (`trunk.attach_head = {attach}`).\n"
            ));
        }
        if self.trunk.require_hooks {
            out.push_str(
                "- **Commit hooks required:** skipping hooks (`--no-verify` / `-n` or `arks.hooks = off`) on `lane commit` and `swarm integrate` is denied (`trunk.require_hooks = true`).\n",
            );
        }
        if let Some(draft_pol) = self.kinetic.draft_in_main_checkout {
            out.push_str(&format!(
                "- **Draft in shared main checkout:** `{}` (`kinetic.draft_in_main_checkout = \"{}\"`).\n",
                draft_pol.as_str(),
                draft_pol.as_str()
            ));
        }
        if !self.kinetic.deny.is_empty() {
            let denied = self
                .kinetic
                .deny
                .iter()
                .map(|v| format!("`{v}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("- **Denied Kinetic commands:** {denied}\n"));
        }
        if self.kinetic.main_checkout.allow.is_some()
            || !self.kinetic.main_checkout.deny.is_empty()
            || self.kinetic.workspace.allow.is_some()
            || !self.kinetic.workspace.deny.is_empty()
        {
            out.push_str(
                "- **Checkout-scoped Kinetic rules:** active for `[kinetic.main_checkout]` and/or `[kinetic.workspace]`.\n",
            );
        }
        if self.worktree.forbid_discard
            || self.worktree.forbid_stage_all
            || self.worktree.forbid_no_verify
        {
            let mut guards = Vec::new();
            if self.worktree.forbid_discard {
                guards.push("`forbid_discard`");
            }
            if self.worktree.forbid_stage_all {
                guards.push("`forbid_stage_all`");
            }
            if self.worktree.forbid_no_verify {
                guards.push("`forbid_no_verify`");
            }
            out.push_str(&format!(
                "- **Worktree safety guards:** {}\n",
                guards.join(", ")
            ));
        }
        if let Some(root) = &self.workspace.root {
            out.push_str(&format!(
                "- **Default workspace root:** `{root}` (`workspace.root = \"{root}\"`).\n"
            ));
        }
        if let Some(sub) = &self.workspace.submodules {
            out.push_str(&format!(
                "- **Default workspace submodule mode:** `{sub}` (`workspace.submodules = \"{sub}\"`).\n"
            ));
        }
        if let Some(rewrite) = self.agent.rewrite_git_reads {
            out.push_str(&format!(
                "- **Agent hook read rewrite:** `{rewrite}` (`agent.rewrite_git_reads = {rewrite}`).\n"
            ));
        }
        if matches!(skill_name, "stacked-pr" | "kinetic-stack-push")
            && self.trunk.mode == Some(TrunkMode::Lander)
        {
            if let Some(cmd) = &self.trunk.land_command {
                out.push_str(&format!(
                    "\n> Policy override for `{skill_name}`: land via `{cmd}` instead of opening stacked PR chains or pushing directly.\n"
                ));
            } else {
                out.push_str(&format!(
                    "\n> Policy override for `{skill_name}`: use the configured repository lander instead of opening stacked PR chains or pushing directly.\n"
                ));
            }
        }
        out
    }
}

fn apply_key_value(
    policy: &mut RepoPolicy,
    section: &str,
    key: &str,
    raw_val: &str,
    line_no: usize,
) -> Result<(), String> {
    match (section, key) {
        ("trunk", "branch") => {
            policy.trunk.branch = Some(parse_toml_string(raw_val, line_no)?);
        }
        ("trunk", "mode") => {
            let s = parse_toml_string(raw_val, line_no)?;
            policy.trunk.mode =
                Some(TrunkMode::parse(&s).map_err(|e| format!("line {line_no}: {e}"))?);
        }
        ("trunk", "integrate") => {
            let s = parse_toml_string(raw_val, line_no)?;
            if s != "linear" && s != "squash" {
                return Err(format!(
                    "line {line_no}: invalid trunk.integrate `{s}` (expected \"linear\" or \"squash\")"
                ));
            }
            policy.trunk.integrate = Some(s);
        }
        ("trunk", "attach_head") => {
            policy.trunk.attach_head = Some(parse_toml_bool(raw_val, line_no)?);
        }
        ("trunk", "require_hooks") => {
            policy.trunk.require_hooks = parse_toml_bool(raw_val, line_no)?;
        }
        ("trunk", "land_command") => {
            policy.trunk.land_command = Some(parse_toml_string(raw_val, line_no)?);
        }
        ("refs", "protected") => {
            policy.refs.protected = parse_toml_string_array(raw_val, line_no)?;
        }
        ("refs", "forbid_force") => {
            policy.refs.forbid_force = parse_toml_bool(raw_val, line_no)?;
        }
        ("refs", "forbid_new_branches") => {
            policy.refs.forbid_new_branches = parse_toml_bool(raw_val, line_no)?;
        }
        ("kinetic", "allow") => {
            policy.kinetic.allow = Some(parse_toml_string_array(raw_val, line_no)?);
        }
        ("kinetic", "deny") => {
            policy.kinetic.deny = parse_toml_string_array(raw_val, line_no)?;
        }
        ("kinetic.main_checkout", "allow") => {
            policy.kinetic.main_checkout.allow = Some(parse_toml_string_array(raw_val, line_no)?);
        }
        ("kinetic.main_checkout", "deny") => {
            policy.kinetic.main_checkout.deny = parse_toml_string_array(raw_val, line_no)?;
        }
        ("kinetic.workspace", "allow") => {
            policy.kinetic.workspace.allow = Some(parse_toml_string_array(raw_val, line_no)?);
        }
        ("kinetic.workspace", "deny") => {
            policy.kinetic.workspace.deny = parse_toml_string_array(raw_val, line_no)?;
        }
        ("kinetic", "publish") => {
            policy.kinetic.publish = Some(parse_toml_bool(raw_val, line_no)?);
        }
        ("kinetic", "require_lease") => {
            policy.kinetic.require_lease = Some(parse_toml_bool(raw_val, line_no)?);
        }
        ("kinetic", "draft_in_main_checkout") => {
            let s = parse_toml_string(raw_val, line_no)?;
            policy.kinetic.draft_in_main_checkout = Some(
                DraftInMainCheckoutPolicy::parse(&s).map_err(|e| format!("line {line_no}: {e}"))?,
            );
        }
        ("workspace", "root") => {
            let s = parse_toml_string(raw_val, line_no)?;
            if s.trim().is_empty() {
                return Err(format!("line {line_no}: workspace.root must not be empty"));
            }
            policy.workspace.root = Some(s);
        }
        ("workspace", "submodules") => {
            let s = parse_toml_string(raw_val, line_no)?;
            if !matches!(s.as_str(), "none" | "init" | "share") {
                return Err(format!(
                    "line {line_no}: invalid workspace.submodules `{s}` (expected \"none\", \"init\", or \"share\")"
                ));
            }
            policy.workspace.submodules = Some(s);
        }
        ("worktree", "forbid_discard") => {
            policy.worktree.forbid_discard = parse_toml_bool(raw_val, line_no)?;
        }
        ("worktree", "forbid_stage_all") => {
            policy.worktree.forbid_stage_all = parse_toml_bool(raw_val, line_no)?;
        }
        ("worktree", "forbid_no_verify") => {
            policy.worktree.forbid_no_verify = parse_toml_bool(raw_val, line_no)?;
        }
        ("override", "enabled") => {
            policy.override_policy.enabled = Some(parse_toml_bool(raw_val, line_no)?);
        }
        ("override", "allow_non_tty") => {
            policy.override_policy.allow_non_tty = parse_toml_bool(raw_val, line_no)?;
        }
        ("agent", "rewrite_git_reads") => {
            policy.agent.rewrite_git_reads = Some(parse_toml_bool(raw_val, line_no)?);
        }
        _ => {
            return Err(format!("line {line_no}: unknown key `{section}.{key}`"));
        }
    }
    Ok(())
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escape = false;
    for (idx, ch) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escape = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn find_top_level_eq(line: &str) -> Option<usize> {
    let mut in_double = false;
    let mut in_single = false;
    let mut escape = false;
    for (idx, ch) in line.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escape = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '=' => return Some(idx),
                _ => {}
            }
        }
    }
    None
}

fn array_brackets_balanced(raw: &str) -> bool {
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escape = false;
    for ch in raw.chars() {
        if escape {
            escape = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escape = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
        }
    }
    depth <= 0 && !in_double && !in_single
}

fn parse_toml_string(raw: &str, line_no: usize) -> Result<String, String> {
    let s = raw.trim();
    if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        return Err(format!(
                            "line {line_no}: unsupported string escape `\\{other}`"
                        ));
                    }
                    None => return Err(format!("line {line_no}: trailing backslash in string")),
                }
            } else {
                out.push(c);
            }
        }
        Ok(out)
    } else if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        Ok(s[1..s.len() - 1].to_string())
    } else {
        Err(format!("line {line_no}: expected quoted string, got `{s}`"))
    }
}

fn parse_toml_bool(raw: &str, line_no: usize) -> Result<bool, String> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "line {line_no}: expected boolean (`true` or `false`), got `{other}`"
        )),
    }
}

fn parse_toml_string_array(raw: &str, line_no: usize) -> Result<Vec<String>, String> {
    let s = raw.trim();
    if !s.starts_with('[') || !s.ends_with(']') {
        return Err(format!("line {line_no}: expected array `[...]`, got `{s}`"));
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }

    let mut items = Vec::new();
    let mut cur = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escape = false;
    for ch in inner.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        if in_double {
            cur.push(ch);
            match ch {
                '\\' => escape = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            cur.push(ch);
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => {
                    in_double = true;
                    cur.push(ch);
                }
                '\'' => {
                    in_single = true;
                    cur.push(ch);
                }
                ',' => {
                    let elem = cur.trim();
                    if !elem.is_empty() {
                        items.push(parse_toml_string(elem, line_no)?);
                    }
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        items.push(parse_toml_string(tail, line_no)?);
    }
    Ok(items)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pat_bytes = pattern.as_bytes();
    let txt_bytes = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < txt_bytes.len() {
        if pi < pat_bytes.len() && pat_bytes[pi] == txt_bytes[ti] {
            pi += 1;
            ti += 1;
        } else if pi < pat_bytes.len() && pat_bytes[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < pat_bytes.len() && pat_bytes[pi] == b'*' {
        pi += 1;
    }
    pi == pat_bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_policy_with_multiline_arrays_and_comments() {
        let toml = r#"
# Repository workflow policy
[trunk]
branch = "main"
mode = "lander" # inline comment
land_command = "./scripts/land <sha>"

[refs]
protected = [
  "refs/heads/main",
  "refs/tags/*",
]
forbid_force = true
forbid_new_branches = true

[kinetic]
allow = ["sl", "draft", "amend", "absorb", "undo", "lane"]
publish = false
"#;
        let p = RepoPolicy::parse(toml).expect("valid policy");
        assert_eq!(p.trunk.branch.as_deref(), Some("main"));
        assert_eq!(p.trunk.mode, Some(TrunkMode::Lander));
        assert_eq!(
            p.trunk.land_command.as_deref(),
            Some("./scripts/land <sha>")
        );
        assert_eq!(p.refs.protected, vec!["refs/heads/main", "refs/tags/*"]);
        assert!(p.refs.forbid_force);
        assert!(p.refs.forbid_new_branches);
        assert_eq!(
            p.kinetic.allow.as_deref(),
            Some(
                &[
                    "sl".to_string(),
                    "draft".to_string(),
                    "amend".to_string(),
                    "absorb".to_string(),
                    "undo".to_string(),
                    "lane".to_string(),
                ][..]
            )
        );
        assert!(!p.allows_kinetic_publish());
        assert!(p.is_ref_protected("main"));
        assert!(p.is_ref_protected("refs/heads/main"));
        assert!(p.is_ref_protected("refs/tags/v1.0.0"));
        assert!(!p.is_ref_protected("refs/heads/feature"));
        assert!(p.is_kinetic_verb_allowed("sl"));
        assert!(!p.is_kinetic_verb_allowed("swarm"));
    }

    #[test]
    fn parse_rejects_malformed_or_unknown_mode_fail_closed() {
        let bad_mode = "[trunk]\nmode = \"yolo\"\n";
        let err = RepoPolicy::parse(bad_mode).unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        assert!(err.contains("invalid trunk.mode"), "{err}");

        let bad_section = "[unknown]\nfoo = \"bar\"\n";
        let err = RepoPolicy::parse(bad_section).unwrap_err();
        assert!(err.contains("unknown policy section"), "{err}");

        let bad_array = "[refs]\nprotected = [\"main\"\n";
        let err = RepoPolicy::parse(bad_array).unwrap_err();
        assert!(err.contains("unterminated array"), "{err}");
    }

    #[test]
    fn discover_stops_at_repo_git_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        let outer = tmp.path();
        fs::create_dir_all(outer.join(".arks")).unwrap();
        fs::write(
            outer.join(".arks").join("policy.toml"),
            "[trunk]\nmode = \"direct\"\n",
        )
        .unwrap();

        let inner_repo = outer.join("inner");
        fs::create_dir_all(inner_repo.join(".git")).unwrap();
        fs::create_dir_all(inner_repo.join("sub")).unwrap();

        // Must stop at inner/.git and not inherit outer/.arks/policy.toml.
        assert_eq!(RepoPolicy::discover(&inner_repo.join("sub")).unwrap(), None);

        fs::create_dir_all(inner_repo.join(".arks")).unwrap();
        fs::write(
            inner_repo.join(".arks").join("policy.toml"),
            "[trunk]\nmode = \"lander\"\nland_command = \"./land.sh\"\n",
        )
        .unwrap();
        let found = RepoPolicy::discover(&inner_repo.join("sub"))
            .unwrap()
            .expect("found inner policy");
        assert_eq!(found.trunk.mode, Some(TrunkMode::Lander));
    }

    #[test]
    fn render_skill_banner_tailors_lander_guidance() {
        let p = RepoPolicy::parse(
            r#"
[trunk]
branch = "main"
mode = "lander"
land_command = "./scripts/land <sha>"
[refs]
protected = ["refs/heads/main"]
forbid_force = true
forbid_new_branches = true
[kinetic]
allow = ["sl", "draft"]
publish = false
"#,
        )
        .unwrap();
        let banner = p.render_skill_banner("stacked-pr");
        assert!(banner.contains("Active Repository Policy (.arks/policy.toml)"));
        assert!(banner.contains("./scripts/land <sha>"));
        assert!(banner.contains("Policy override for `stacked-pr`"));
        assert!(banner.contains("kinetic.publish = false"));

        let draft_pol = RepoPolicy::parse(
            "[trunk]\nattach_head = true\n[kinetic]\ndraft_in_main_checkout = \"deny\"\n",
        )
        .unwrap();
        assert_eq!(draft_pol.trunk.attach_head, Some(true));
        assert_eq!(
            draft_pol.draft_in_main_checkout(),
            DraftInMainCheckoutPolicy::Deny
        );
        assert!(
            RepoPolicy::parse("[kinetic]\ndraft_in_main_checkout = \"bad\"\n")
                .unwrap_err()
                .contains("invalid kinetic.draft_in_main_checkout")
        );
    }

    #[test]
    fn parse_and_evaluate_subcommand_scopes_worktree_and_override() {
        let raw = r#"
[kinetic]
allow = ["kinetic status", "ws spawn", "lane"]
deny = ["kinetic enable", "ws remove"]

[kinetic.main_checkout]
deny = ["draft", "absorb", "undo"]

[kinetic.workspace]
allow = ["draft", "absorb", "undo", "lane", "lease"]

[worktree]
forbid_discard = true
forbid_stage_all = true
forbid_no_verify = true

[override]
enabled = true
allow_non_tty = false
"#;
        let p = RepoPolicy::parse(raw).expect("valid #789 policy");
        assert!(p.worktree.forbid_discard);
        assert!(p.worktree.forbid_stage_all);
        assert!(p.worktree.forbid_no_verify);
        assert_eq!(p.override_policy.enabled, Some(true));
        assert!(!p.override_policy.allow_non_tty);

        // Global deny takes precedence over allow (`kinetic enable` denied, `kinetic status` allowed).
        assert!(
            p.evaluate_kinetic_command("kinetic", Some("status"), true, false)
                .is_ok()
        );
        assert_eq!(
            p.evaluate_kinetic_command("kinetic", Some("enable"), true, false)
                .unwrap_err()
                .0,
            "kinetic.deny"
        );
        // `workspace spawn` matches `"ws spawn"` identically.
        assert!(
            p.evaluate_kinetic_command("workspace", Some("spawn"), true, false)
                .is_ok()
        );
        assert_eq!(
            p.evaluate_kinetic_command("workspace", Some("remove"), true, false)
                .unwrap_err()
                .0,
            "kinetic.deny"
        );
        // Checkout scopes separate main checkout from linked workspaces.
        assert_eq!(
            p.evaluate_kinetic_command("draft", None, true, false)
                .unwrap_err()
                .0,
            "kinetic.main_checkout.deny"
        );
        assert!(
            p.evaluate_kinetic_command("draft", None, false, true)
                .is_ok()
        );
        assert_eq!(
            p.evaluate_kinetic_command("swarm", Some("integrate"), false, true)
                .unwrap_err()
                .0,
            "kinetic.workspace.allow"
        );
    }

    #[test]
    fn parse_workspace_submodules_policy() {
        let p = RepoPolicy::parse("[workspace]\nsubmodules = \"share\"\n").unwrap();
        assert_eq!(p.workspace.submodules.as_deref(), Some("share"));
        let p_init = RepoPolicy::parse("[workspace]\nsubmodules = \"init\"\n").unwrap();
        assert_eq!(p_init.workspace.submodules.as_deref(), Some("init"));
        let p_none = RepoPolicy::parse("[workspace]\nsubmodules = \"none\"\n").unwrap();
        assert_eq!(p_none.workspace.submodules.as_deref(), Some("none"));
        assert!(RepoPolicy::parse("[workspace]\nsubmodules = \"bogus\"\n").is_err());
    }

    #[test]
    fn parse_agent_rewrite_git_reads_policy() {
        let p_true = RepoPolicy::parse("[agent]\nrewrite_git_reads = true\n").unwrap();
        assert_eq!(p_true.agent.rewrite_git_reads, Some(true));
        let p_false = RepoPolicy::parse("[agent]\nrewrite_git_reads = false\n").unwrap();
        assert_eq!(p_false.agent.rewrite_git_reads, Some(false));
        assert!(RepoPolicy::parse("[agent]\nunknown_key = true\n").is_err());
    }
}
