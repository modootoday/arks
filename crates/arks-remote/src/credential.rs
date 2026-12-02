//! Credential fill / helper / askpass / TTY / first-party OS wallets.
//!
//! Primary:
//! - <https://git-scm.com/docs/gitcredentials>
//! - <https://git-scm.com/docs/git-credential>
//!
//! Cite: `.spec/sot/credential-helper-askpass.sot.md`
//! Forge OAuth remains out of scope (AUTH residual).

use crate::error::RemoteError;
use crate::url::{PreparedUrl, basic_header, split_url};
use crate::wallet::{is_os_wallet_helper, run_wallet_helper, wallet_helper_kind};
use std::cell::RefCell;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Credential description (git-credential INPUT/OUTPUT attributes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credential {
    pub protocol: Option<String>,
    pub host: Option<String>,
    pub path: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl Credential {
    /// Parse blank-line-terminated attribute lines (`key=value`).
    pub fn parse(input: &str) -> Result<Self, RemoteError> {
        Ok(Self::parse_attributes(input))
    }

    /// Parse blank-line-terminated attribute lines (`key=value`).
    pub fn parse_attributes(input: &str) -> Self {
        let mut c = Credential::default();
        for line in input.lines() {
            if line.is_empty() {
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "protocol" => c.protocol = Some(value.to_string()),
                "host" => c.host = Some(value.to_string()),
                "path" => c.path = Some(value.to_string()),
                "username" => c.username = Some(value.to_string()),
                "password" => c.password = Some(value.to_string()),
                "url" => {
                    let _ = apply_url(&mut c, value);
                }
                _ => {}
            }
        }
        c
    }

    /// Emit attributes (no trailing blank line).
    pub fn format_attrs(&self) -> String {
        let mut out = String::new();
        if let Some(v) = &self.protocol {
            out.push_str(&format!("protocol={v}\n"));
        }
        if let Some(v) = &self.host {
            out.push_str(&format!("host={v}\n"));
        }
        if let Some(v) = &self.path {
            out.push_str(&format!("path={v}\n"));
        }
        if let Some(v) = &self.username {
            out.push_str(&format!("username={v}\n"));
        }
        if let Some(v) = &self.password {
            out.push_str(&format!("password={v}\n"));
        }
        out
    }

    /// Emit attributes including terminating blank line (git-credential wire).
    pub fn format_attributes(&self) -> String {
        let mut out = self.format_attrs();
        out.push('\n');
        out
    }

    pub fn has_userpass(&self) -> bool {
        self.username.as_ref().is_some_and(|u| !u.is_empty())
            && self.password.as_ref().is_some_and(|p| !p.is_empty())
    }

    pub fn basic_authorization(&self) -> Option<String> {
        let user = self.username.as_deref()?;
        let pass = self.password.as_deref().unwrap_or("");
        if user.is_empty() {
            return None;
        }
        Some(basic_header(&format!("{user}:{pass}")))
    }
}

fn apply_url(c: &mut Credential, url: &str) -> Result<(), RemoteError> {
    let raw = url.trim();
    let (scheme, rest) = if let Some(r) = raw.strip_prefix("https://") {
        ("https", r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        ("http", r)
    } else {
        return Err(RemoteError::Msg(format!(
            "credential: url= requires http(s): {url}"
        )));
    };
    c.protocol = Some(scheme.to_string());
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, host)) if !host.is_empty() => (Some(user), host),
        _ => (None, authority),
    };
    if !hostport.is_empty() {
        c.host = Some(hostport.to_string());
    }
    if let Some(p) = path {
        if !p.is_empty() {
            c.path = Some(p.to_string());
        }
    }
    if let Some(ui) = userinfo {
        match ui.split_once(':') {
            Some((u, p)) => {
                if c.username.is_none() {
                    c.username = Some(u.to_string());
                }
                if c.password.is_none() {
                    c.password = Some(p.to_string());
                }
            }
            None => {
                if c.username.is_none() {
                    c.username = Some(ui.to_string());
                }
            }
        }
    }
    Ok(())
}

/// Build a credential description from an HTTP(S) remote URL.
pub fn credential_from_url(raw: &str) -> Result<Credential, RemoteError> {
    let mut c = Credential::default();
    apply_url(&mut c, raw)?;
    Ok(c)
}

/// Sources consulted during fill (helpers + askpass + static username).
#[derive(Debug, Default)]
pub struct CredentialSource {
    pub helpers: Vec<String>,
    pub askpass: Option<PathBuf>,
    pub username: Option<String>,
    /// URL-scoped `(Option<url_pattern>, helper)` entries from Git config in read order.
    scoped_helpers: Vec<(Option<String>, String)>,
    /// URL-scoped `(Option<url_pattern>, username)` entries from Git config in read order.
    scoped_usernames: Vec<(Option<String>, String)>,
    /// Fall back to `arks` forge host store (`hub-hosts.json` / forge tokens) after helpers.
    use_arks_hub_auth: bool,
    /// Process-local filled credential (avoids re-prompting TTY/askpass per HTTP exchange).
    filled_cache: RefCell<Option<Credential>>,
}

impl Clone for CredentialSource {
    fn clone(&self) -> Self {
        Self {
            helpers: self.helpers.clone(),
            askpass: self.askpass.clone(),
            username: self.username.clone(),
            scoped_helpers: self.scoped_helpers.clone(),
            scoped_usernames: self.scoped_usernames.clone(),
            use_arks_hub_auth: self.use_arks_hub_auth,
            filled_cache: RefCell::new(self.filled_cache.borrow().clone()),
        }
    }
}

impl CredentialSource {
    /// Empty source (no helpers / askpass). Used until a 401 forces discover.
    pub fn empty() -> Self {
        Self {
            helpers: Vec::new(),
            askpass: None,
            username: None,
            scoped_helpers: Vec::new(),
            scoped_usernames: Vec::new(),
            use_arks_hub_auth: false,
            filled_cache: RefCell::new(None),
        }
    }

    /// Discover helpers / askpass / username from env + optional config files.
    pub fn discover(extra_config_paths: &[PathBuf]) -> Self {
        let mut helpers = Vec::new();
        let mut scoped_helpers = Vec::new();
        let mut scoped_usernames = Vec::new();
        let mut askpass_cfg: Option<PathBuf> = None;

        let mut paths: Vec<PathBuf> = global_config_paths(
            std::env::var_os("GIT_CONFIG_GLOBAL"),
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
        );
        if let Ok(extra) = std::env::var("ARKS_CREDENTIAL_CONFIG") {
            paths.push(PathBuf::from(extra));
        }
        paths.extend(extra_config_paths.iter().cloned());
        if let Ok(cwd) = std::env::current_dir() {
            if let Some(git_cfg) = find_git_config(&cwd) {
                paths.push(git_cfg);
            }
        }

        for p in &paths {
            if let Ok(text) = std::fs::read_to_string(p) {
                merge_credential_config(
                    &text,
                    &mut scoped_helpers,
                    &mut scoped_usernames,
                    &mut askpass_cfg,
                );
            }
        }

        if let Ok(h) = std::env::var("ARKS_CREDENTIAL_HELPER") {
            if !h.is_empty() {
                helpers.push(h);
            }
        }

        let askpass = std::env::var_os("GIT_ASKPASS")
            .or_else(|| std::env::var_os("SSH_ASKPASS"))
            .map(PathBuf::from)
            .or(askpass_cfg);

        Self {
            helpers,
            askpass,
            username: None,
            scoped_helpers,
            scoped_usernames,
            use_arks_hub_auth: true,
            filled_cache: RefCell::new(None),
        }
    }

    fn matching_helpers(&self, desc: &Credential) -> Vec<String> {
        let target_url = credential_target_url(desc);
        let mut out = Vec::new();
        for (scope, helper) in &self.scoped_helpers {
            let matches = match (scope.as_deref(), target_url.as_deref()) {
                (None, _) => true,
                (Some(pat), Some(url)) => arks_net::url_scope_matches(pat, url),
                (Some(_), None) => false,
            };
            if !matches {
                continue;
            }
            if helper.is_empty() {
                out.clear();
            } else {
                out.push(helper.clone());
            }
        }
        for h in &self.helpers {
            if h.is_empty() {
                out.clear();
            } else {
                out.push(h.clone());
            }
        }
        out
    }

    fn matching_username(&self, desc: &Credential) -> Option<String> {
        if let Some(u) = &self.username {
            return Some(u.clone());
        }
        let target_url = credential_target_url(desc);
        let mut resolved = None;
        for (scope, user) in &self.scoped_usernames {
            let matches = match (scope.as_deref(), target_url.as_deref()) {
                (None, _) => true,
                (Some(pat), Some(url)) => arks_net::url_scope_matches(pat, url),
                (Some(_), None) => false,
            };
            if matches && !user.is_empty() {
                resolved = Some(user.clone());
            }
        }
        resolved
    }
}

fn credential_target_url(desc: &Credential) -> Option<String> {
    let host = desc.host.as_deref()?.trim();
    if host.is_empty() {
        return None;
    }
    let proto = desc.protocol.as_deref().unwrap_or("https").trim();
    let path = desc
        .path
        .as_deref()
        .map(|p| p.trim_start_matches('/'))
        .unwrap_or("");
    if path.is_empty() {
        Some(format!("{proto}://{host}"))
    } else {
        Some(format!("{proto}://{host}/{path}"))
    }
}

/// Global config files in read order: XDG then `~/.gitconfig`; `GIT_CONFIG_GLOBAL` replaces both
/// (per git-config(1), <https://git-scm.com/docs/git-config#Documentation/git-config.txt-GITCONFIGGLOBAL>).
fn global_config_paths(
    global_override: Option<std::ffi::OsString>,
    xdg_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    if let Some(g) = global_override {
        return if g.is_empty() {
            Vec::new()
        } else {
            vec![PathBuf::from(g)]
        };
    }
    let mut paths = Vec::new();
    if let Some(xdg) = xdg_home.filter(|v| !v.is_empty()) {
        paths.push(PathBuf::from(xdg).join("git").join("config"));
    } else if let Some(ref h) = home {
        paths.push(PathBuf::from(h).join(".config").join("git").join("config"));
    }
    if let Some(h) = home {
        paths.push(PathBuf::from(h).join(".gitconfig"));
    }
    paths
}

fn find_git_config(start: &Path) -> Option<PathBuf> {
    let mut cur = start.to_path_buf();
    loop {
        let cfg = cur.join(".git").join("config");
        if cfg.is_file() {
            return Some(cfg);
        }
        if !cur.pop() {
            return None;
        }
    }
}

fn parse_section_header(line: &str) -> (String, Option<String>) {
    let inner = line[1..line.len() - 1].trim();
    if let Some((head, rest)) = inner.split_once('"') {
        let sec = head.trim().to_ascii_lowercase();
        let sub = rest
            .rfind('"')
            .map(|end| rest[..end].to_string())
            .filter(|s| !s.is_empty());
        (sec, sub)
    } else {
        (inner.to_ascii_lowercase(), None)
    }
}

fn merge_credential_config(
    text: &str,
    scoped_helpers: &mut Vec<(Option<String>, String)>,
    scoped_usernames: &mut Vec<(Option<String>, String)>,
    askpass: &mut Option<PathBuf>,
) {
    let mut section = String::new();
    let mut subsection: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let (sec, sub) = parse_section_header(line);
            section = sec;
            subsection = sub;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"').to_string();
        if section == "credential" {
            match key.as_str() {
                "helper" => scoped_helpers.push((subsection.clone(), value)),
                "username" => scoped_usernames.push((subsection.clone(), value)),
                _ => {}
            }
        } else if section == "core" && key == "askpass" && askpass.is_none() {
            *askpass = Some(PathBuf::from(value));
        }
    }
}

/// Enrich description via env / helpers / askpass / TTY (gitcredentials order).
pub fn fill(mut desc: Credential, source: &CredentialSource) -> Result<Credential, RemoteError> {
    if let Some(cached) = source.filled_cache.borrow().clone() {
        if cached.has_userpass() && cached.protocol == desc.protocol && cached.host == desc.host {
            merge_helper_output(&mut desc, cached);
            if desc.has_userpass() {
                return Ok(desc);
            }
        }
    }

    if desc.username.is_none() {
        if let Some(u) = source.matching_username(&desc) {
            desc.username = Some(u);
        }
    }

    if desc.username.is_none() {
        if let Ok(u) = std::env::var("ARKS_REMOTE_USERNAME") {
            if !u.is_empty() {
                desc.username = Some(u);
            }
        }
    }
    if desc.password.is_none() {
        if let Ok(p) = std::env::var("ARKS_REMOTE_PASSWORD") {
            desc.password = Some(p);
        }
    }

    if !desc.has_userpass() {
        for helper in source.matching_helpers(&desc) {
            if desc.has_userpass() {
                break;
            }
            if let Some(got) = run_helper(&helper, "get", &desc)? {
                merge_helper_output(&mut desc, got);
            }
        }
    }

    if !desc.has_userpass() && source.use_arks_hub_auth {
        if let Some(got) = run_forge_git_credential_helper("get", &desc)? {
            merge_helper_output(&mut desc, got);
        }
    }

    if !desc.has_userpass() {
        if let Some(ask) = &source.askpass {
            askpass_fill(&mut desc, ask)?;
        }
    }

    if !desc.has_userpass() {
        tty_fill(&mut desc)?;
    }

    if desc.has_userpass() {
        *source.filled_cache.borrow_mut() = Some(desc.clone());
    }

    Ok(desc)
}

/// Forward `store` to helpers (`approve`).
pub fn approve(desc: &Credential, source: &CredentialSource) -> Result<(), RemoteError> {
    for helper in source.matching_helpers(desc) {
        let _ = run_helper(&helper, "store", desc)?;
    }
    Ok(())
}

/// Forward `erase` to helpers (`reject`).
pub fn reject(desc: &Credential, source: &CredentialSource) -> Result<(), RemoteError> {
    for helper in source.matching_helpers(desc) {
        let _ = run_helper(&helper, "erase", desc)?;
    }
    Ok(())
}

fn merge_helper_output(desc: &mut Credential, got: Credential) {
    if let Some(u) = got.username {
        desc.username = Some(u.trim().to_string());
    }
    if let Some(p) = got.password {
        let p = p.trim();
        let p = p
            .strip_suffix(" get")
            .or_else(|| p.strip_suffix(" store"))
            .or_else(|| p.strip_suffix(" erase"))
            .unwrap_or(p)
            .trim();
        desc.password = Some(p.to_string());
    }
}

fn askpass_fill(desc: &mut Credential, program: &Path) -> Result<(), RemoteError> {
    if desc.username.is_none() {
        let u = run_askpass(program, "Username: ")?;
        if !u.is_empty() {
            desc.username = Some(u);
        }
    }
    if desc.password.is_none() {
        let user = desc.username.as_deref().unwrap_or("");
        let prompt = if user.is_empty() {
            "Password: ".to_string()
        } else {
            format!("Password for '{user}': ")
        };
        let p = run_askpass(program, &prompt)?;
        desc.password = Some(p);
    }
    Ok(())
}

fn askpass_etxtbsy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ExecutableFileBusy || err.raw_os_error() == Some(26)
}

fn run_askpass(program: &Path, prompt: &str) -> Result<String, RemoteError> {
    // ETXTBSY can race right after writing an executable script (CI tmpfs).
    let mut attempt = 0u32;
    let output = loop {
        match Command::new(program)
            .arg(prompt)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
        {
            Ok(out) => break out,
            Err(e) if askpass_etxtbsy(&e) && attempt < 16 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20 * u64::from(attempt)));
            }
            Err(e) if askpass_etxtbsy(&e) => {
                // Last resort on Unix: run via sh so exec does not need the script inode.
                #[cfg(unix)]
                {
                    match Command::new("/bin/sh")
                        .arg(program)
                        .arg(prompt)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .output()
                    {
                        Ok(out) => break out,
                        Err(e2) => {
                            return Err(RemoteError::Msg(format!(
                                "askpass spawn {} (sh fallback): {e2}",
                                program.display()
                            )));
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    return Err(RemoteError::Msg(format!(
                        "askpass spawn {}: {e}",
                        program.display()
                    )));
                }
            }
            Err(e) => {
                return Err(RemoteError::Msg(format!(
                    "askpass spawn {}: {e}",
                    program.display()
                )));
            }
        }
    };
    if !output.status.success() {
        return Err(RemoteError::Msg(format!(
            "askpass failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    let line = String::from_utf8_lossy(&output.stdout);
    Ok(line.lines().next().unwrap_or("").trim().to_string())
}

fn terminal_prompt_allowed() -> bool {
    if matches!(std::env::var("GIT_TERMINAL_PROMPT").as_deref(), Ok("0")) {
        return false;
    }
    // Windows CI often exposes CONIN$ with no human at the keyboard; opening it
    // and read_line blocks the HTTP exchange forever (Linux/macOS skip missing tty).
    if std::env::var_os("CI").is_some() || std::env::var_os("GITHUB_ACTIONS").is_some() {
        return false;
    }
    true
}

fn open_tty_reader() -> Option<Box<dyn BufRead>> {
    #[cfg(unix)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()
            .map(|f| Box::new(std::io::BufReader::new(f)) as Box<dyn BufRead>)
    }
    #[cfg(windows)]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("CONIN$")
            .ok()
            .map(|f| Box::new(std::io::BufReader::new(f)) as Box<dyn BufRead>)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

fn tty_write_prompt(prompt: &str) -> Result<(), RemoteError> {
    #[cfg(unix)]
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .map_err(|e| RemoteError::Msg(format!("open /dev/tty for prompt: {e}")))?;
        f.write_all(prompt.as_bytes())
            .map_err(|e| RemoteError::Msg(format!("tty prompt write: {e}")))?;
        f.flush()
            .map_err(|e| RemoteError::Msg(format!("tty prompt flush: {e}")))?;
        Ok(())
    }
    #[cfg(windows)]
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open("CONOUT$")
            .or_else(|_| std::fs::OpenOptions::new().write(true).open("CONIN$"))
            .map_err(|e| RemoteError::Msg(format!("open console for prompt: {e}")))?;
        f.write_all(prompt.as_bytes())
            .map_err(|e| RemoteError::Msg(format!("tty prompt write: {e}")))?;
        f.flush()
            .map_err(|e| RemoteError::Msg(format!("tty prompt flush: {e}")))?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = prompt;
        Err(RemoteError::Msg("no TTY support on this platform".into()))
    }
}

fn tty_fill(desc: &mut Credential) -> Result<(), RemoteError> {
    if !terminal_prompt_allowed() {
        return Ok(());
    }
    // No controlling TTY → skip silently (fail closed later if still incomplete).
    let Some(mut reader) = open_tty_reader() else {
        return Ok(());
    };
    if desc.username.is_none() {
        if tty_write_prompt("Username: ").is_err() {
            return Ok(());
        }
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return Ok(());
        }
        let u = line.trim_end_matches(['\r', '\n']).to_string();
        if !u.is_empty() {
            desc.username = Some(u);
        }
    }
    if desc.password.is_none() {
        let user = desc.username.as_deref().unwrap_or("");
        let prompt = if user.is_empty() {
            "Password: ".to_string()
        } else {
            format!("Password for '{user}': ")
        };
        if tty_write_prompt(&prompt).is_err() {
            return Ok(());
        }
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return Ok(());
        }
        desc.password = Some(line.trim_end_matches(['\r', '\n']).to_string());
    }
    Ok(())
}

/// Run one configured credential helper (`get` / `store` / `erase`) for `desc`;
/// a `get` answer is returned. First-party helpers run in-process.
pub fn run_helper(
    helper: &str,
    operation: &str,
    desc: &Credential,
) -> Result<Option<Credential>, RemoteError> {
    if let Some(kind) = wallet_helper_kind(helper) {
        if is_os_wallet_helper(helper) {
            return run_wallet_helper(kind, operation, desc);
        }
    }
    // Native file store — never shell out to `git credential-store`.
    if is_store_helper(helper) {
        return run_store_helper(operation, desc);
    }
    // Native in-memory cache daemon (never the stock credential-cache program).
    if is_cache_helper(helper) {
        let (socket, timeout) = crate::cache::helper_options(helper);
        return crate::cache::cache_client(operation, desc, &socket, timeout);
    }
    // First-party in-process forge credential bridge for `!<gh|arks> auth git-credential`
    // (never spawns the `gh` or `git` binary).
    if is_forge_git_credential_helper(helper) {
        return run_forge_git_credential_helper(operation, desc);
    }
    refuse_forbidden_helper_program(helper)?;
    let mut cmd = spawn_helper_command(helper, operation)?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // ETXTBSY: a freshly written helper can still be open for writing in a child that
    // another thread forked before exec closed the inherited descriptor; retry briefly.
    let mut attempt = 0;
    let mut child = loop {
        match cmd.spawn() {
            Ok(c) => break c,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 20 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                return Err(RemoteError::Msg(format!("credential helper spawn: {e}")));
            }
        }
    };
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| RemoteError::Msg("credential helper stdin".into()))?;
        // Helper may exit before consuming stdin (macOS/race); BrokenPipe is not fatal.
        match stdin.write_all(desc.format_attributes().as_bytes()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(e) => {
                return Err(RemoteError::Msg(format!(
                    "credential helper stdin write: {e}"
                )));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| RemoteError::Msg(format!("credential helper wait: {e}")))?;
    if operation == "get" {
        if !output.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&output.stdout);
        if text.trim().is_empty() {
            return Ok(None);
        }
        return Ok(Some(Credential::parse_attributes(&text)));
    }
    Ok(None)
}

fn is_store_helper(helper: &str) -> bool {
    let name = helper_short_name(helper);
    matches!(
        name.as_str(),
        "store" | "credential-store" | "git-credential-store"
    )
}

fn is_cache_helper(helper: &str) -> bool {
    let name = helper_short_name(helper);
    matches!(
        name.as_str(),
        "cache" | "credential-cache" | "git-credential-cache"
    )
}

fn helper_short_name(helper: &str) -> String {
    let h = helper.trim().trim_start_matches('!');
    let first = h.split_whitespace().next().unwrap_or("");
    let base = std::path::Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    base.to_string()
}

/// Absolute rule: arks never spawns the `git` or `gh` binaries.
fn is_forbidden_helper_program(program: &str) -> bool {
    // Cross-OS basename: Windows helpers may be configured with `\` even when
    // unit tests run on Linux (path::Path::file_name won't split on `\`).
    let base = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(base, "git" | "gh")
}

fn refuse_forbidden_helper_program(helper: &str) -> Result<(), RemoteError> {
    if let Some(argv) = bang_helper_argv(helper) {
        if let Some(prog) = argv.first() {
            if is_forbidden_helper_program(prog) {
                return Err(RemoteError::Msg(format!(
                    "credential.helper refuses spawning `{prog}` (arks never invokes git/gh; use store/wincred/libsecret/osxkeychain or a non-git/gh helper path)"
                )));
            }
        }
        return Ok(());
    }
    let h = helper.trim();
    if let Some(rest) = h.strip_prefix('!') {
        // Complex shell snippets: reject if they clearly start with git/gh.
        let first = rest.split_whitespace().next().unwrap_or("");
        let unquoted = first.trim_matches(|c| c == '\'' || c == '"');
        if is_forbidden_helper_program(unquoted) {
            return Err(RemoteError::Msg(format!(
                "credential.helper refuses spawning `{unquoted}` (arks never invokes git/gh)"
            )));
        }
        return Ok(());
    }
    if is_abs_helper_path(h) && is_forbidden_helper_program(h) {
        return Err(RemoteError::Msg(
            "credential.helper refuses absolute git/gh path (arks never invokes git/gh)".into(),
        ));
    }
    Ok(())
}

fn is_abs_helper_path(h: &str) -> bool {
    h.starts_with('/')
        || (h.len() >= 3
            && h.as_bytes()[1] == b':'
            && (h.as_bytes()[2] == b'\\' || h.as_bytes()[2] == b'/'))
}

fn is_forge_git_credential_helper(helper: &str) -> bool {
    let Some(argv) = bang_helper_argv(helper) else {
        return false;
    };
    if argv.len() != 3 || argv[1] != "auth" || argv[2] != "git-credential" {
        return false;
    }
    let base = argv[0]
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(&argv[0])
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(base, "gh" | "arks")
}

fn normalize_forge_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let host = stripped.split('/').next().unwrap_or("").trim();
    let lower = host.to_ascii_lowercase();
    if lower == "api.github.com" {
        "github.com".to_string()
    } else {
        lower
    }
}

fn arks_hub_hosts_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_HUB_HOSTS_FILE") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(p) = std::env::var("ARKS_HUB_TOKEN_FILE") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return Path::new(trimmed)
                .parent()
                .map(|parent| parent.join("hub-hosts.json"))
                .unwrap_or_else(|| PathBuf::from("hub-hosts.json"));
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join("arks")
        .join("hub-hosts.json")
}

fn is_http_credential_protocol(desc: &Credential) -> bool {
    match desc
        .protocol
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => true,
        Some(p) => p.eq_ignore_ascii_case("http") || p.eq_ignore_ascii_case("https"),
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn lookup_forge_credential_from_file(path: &Path, desc: &Credential) -> Option<Credential> {
    if !is_http_credential_protocol(desc) {
        return None;
    }
    let host = desc.host.as_deref()?.trim();
    if host.is_empty() {
        return None;
    }
    let target_host = normalize_forge_host(host);
    if target_host.is_empty() {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let root: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let hosts = root.get("hosts")?.as_object()?;
    let (_, entry) = hosts
        .iter()
        .find(|(k, _)| normalize_forge_host(k) == target_host)?;
    let accounts = entry.get("accounts")?.as_object()?;
    let requested = desc
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let active = entry
        .get("active")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let (login, acct) = if let Some(found) =
        requested.and_then(|u| accounts.get(u).map(|a| (u.to_string(), a)))
    {
        found
    } else if let Some(found) = active.and_then(|u| accounts.get(u).map(|a| (u.to_string(), a))) {
        found
    } else {
        let (k, a) = accounts.iter().next()?;
        (k.clone(), a)
    };
    let token = acct
        .get("token")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let username = if login.is_empty() {
        "x-access-token".to_string()
    } else {
        login
    };
    Some(Credential {
        protocol: desc.protocol.clone().or_else(|| Some("https".into())),
        host: Some(host.to_string()),
        path: None,
        username: Some(username),
        password: Some(token),
    })
}

fn run_forge_git_credential_helper(
    operation: &str,
    desc: &Credential,
) -> Result<Option<Credential>, RemoteError> {
    let hosts_file = arks_hub_hosts_path();
    Ok(run_forge_git_credential_helper_with(
        operation,
        desc,
        &hosts_file,
        non_empty_env,
    ))
}

fn run_forge_git_credential_helper_with(
    operation: &str,
    desc: &Credential,
    hosts_file: &Path,
    env_get: impl Fn(&str) -> Option<String>,
) -> Option<Credential> {
    if operation != "get" || !is_http_credential_protocol(desc) {
        return None;
    }
    let host = desc
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    if let Some(cred) = lookup_forge_credential_from_file(hosts_file, desc) {
        return Some(cred);
    }
    let isolated =
        env_get("ARKS_HUB_HOSTS_FILE").is_some() || env_get("ARKS_HUB_TOKEN_FILE").is_some();
    if !isolated {
        let target_host = normalize_forge_host(host);
        let api_matches =
            env_get("ARKS_HUB_API").is_some_and(|api| normalize_forge_host(&api) == target_host);
        let token = if api_matches {
            env_get("ARKS_HUB_TOKEN")
        } else {
            None
        }
        .or_else(|| {
            if target_host == "github.com" {
                env_get("GH_TOKEN").or_else(|| env_get("GITHUB_TOKEN"))
            } else {
                None
            }
        });
        if let Some(tok) = token {
            let username = desc
                .username
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .unwrap_or("x-access-token")
                .to_string();
            return Some(Credential {
                protocol: desc.protocol.clone().or_else(|| Some("https".into())),
                host: Some(host.to_string()),
                path: None,
                username: Some(username),
                password: Some(tok),
            });
        }
    }
    None
}

/// Native `credential.helper=store` using the stock `~/.git-credentials` file format.
fn run_store_helper(operation: &str, desc: &Credential) -> Result<Option<Credential>, RemoteError> {
    let path = store_credentials_path();
    match operation {
        "get" => Ok(store_get(&path, desc)?),
        "store" => {
            store_put(&path, desc)?;
            Ok(None)
        }
        "erase" => {
            store_erase(&path, desc)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn store_credentials_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_CREDENTIAL_STORE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        return PathBuf::from(home).join(".git-credentials");
    }
    PathBuf::from(".git-credentials")
}

fn store_get(path: &Path, desc: &Credential) -> Result<Option<Credential>, RemoteError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(RemoteError::Msg(format!(
                "credential store read {}: {e}",
                path.display()
            )));
        }
    };
    let want_proto = desc.protocol.as_deref().unwrap_or("");
    let want_host = desc.host.as_deref().unwrap_or("");
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(parsed) = parse_store_url_line(line) {
            if parsed.protocol.as_deref().unwrap_or("") == want_proto
                && parsed.host.as_deref().unwrap_or("") == want_host
            {
                return Ok(Some(parsed));
            }
        }
    }
    Ok(None)
}

fn store_put(path: &Path, desc: &Credential) -> Result<(), RemoteError> {
    let proto = desc
        .protocol
        .as_deref()
        .ok_or_else(|| RemoteError::Msg("credential store: missing protocol".into()))?;
    let host = desc
        .host
        .as_deref()
        .ok_or_else(|| RemoteError::Msg("credential store: missing host".into()))?;
    let user = desc.username.as_deref().unwrap_or("");
    let pass = desc.password.as_deref().unwrap_or("");
    let line = if user.is_empty() {
        format!("{proto}://{host}\n")
    } else {
        format!("{proto}://{user}:{pass}@{host}\n")
    };
    let mut keep = String::new();
    if let Ok(existing) = std::fs::read_to_string(path) {
        for old in existing.lines() {
            let old = old.trim();
            if old.is_empty() {
                continue;
            }
            if let Some(parsed) = parse_store_url_line(old) {
                if parsed.protocol.as_deref() == Some(proto) && parsed.host.as_deref() == Some(host)
                {
                    continue;
                }
            }
            keep.push_str(old);
            keep.push('\n');
        }
    }
    keep.push_str(&line);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, keep)
        .map_err(|e| RemoteError::Msg(format!("credential store write {}: {e}", path.display())))?;
    Ok(())
}

fn store_erase(path: &Path, desc: &Credential) -> Result<(), RemoteError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(RemoteError::Msg(format!(
                "credential store read {}: {e}",
                path.display()
            )));
        }
    };
    let want_proto = desc.protocol.as_deref();
    let want_host = desc.host.as_deref();
    let mut keep = String::new();
    for old in text.lines() {
        let old = old.trim();
        if old.is_empty() {
            continue;
        }
        if let Some(parsed) = parse_store_url_line(old) {
            if parsed.protocol.as_deref() == want_proto && parsed.host.as_deref() == want_host {
                continue;
            }
        }
        keep.push_str(old);
        keep.push('\n');
    }
    std::fs::write(path, keep)
        .map_err(|e| RemoteError::Msg(format!("credential store write {}: {e}", path.display())))?;
    Ok(())
}

fn parse_store_url_line(line: &str) -> Option<Credential> {
    // https://user:pass@host[/path]
    let (protocol, rest) = line.split_once("://")?;
    let (auth_host, _path) = match rest.split_once('/') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    let (username, password, host) = if let Some((userinfo, host)) = auth_host.split_once('@') {
        if let Some((u, p)) = userinfo.split_once(':') {
            (Some(u.to_string()), Some(p.to_string()), host.to_string())
        } else {
            (Some(userinfo.to_string()), None, host.to_string())
        }
    } else {
        (None, None, auth_host.to_string())
    };
    Some(Credential {
        protocol: Some(protocol.to_string()),
        host: Some(host),
        username,
        password,
        ..Default::default()
    })
}

/// Build the process for a credential helper + operation.
///
/// Absolute rule: never spawn the `git` or `gh` binaries. Short helper names
/// resolve to a standalone `git-credential-<name>` executable on PATH (git's
/// helper install convention) — not `git credential-<name>`.
fn spawn_helper_command(helper: &str, operation: &str) -> Result<Command, RemoteError> {
    if let Some(mut argv) = bang_helper_argv(helper) {
        if let Some(prog) = argv.first() {
            if is_forbidden_helper_program(prog) {
                return Err(RemoteError::Msg(format!(
                    "credential.helper refuses spawning `{prog}` (arks never invokes git/gh)"
                )));
            }
        }
        argv.push(operation.to_string());
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        return Ok(c);
    }
    let h = helper.trim();
    if h.starts_with('!') {
        // Complex shell snippets (functions): still refuse git/gh entrypoints.
        refuse_forbidden_helper_program(helper)?;
        let rest = h.trim_start_matches('!').trim();
        let cmdline = if cfg!(windows) {
            posix_single_quotes_to_cmd(rest)
        } else {
            rest.to_string()
        };
        if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(format!("{cmdline} {operation}"));
            return Ok(c);
        }
        let mut c = crate::win_shell::shell_command();
        c.arg("-c").arg(format!("{cmdline} {operation}"));
        return Ok(c);
    }
    if is_abs_helper_path(h) {
        if is_forbidden_helper_program(h) {
            return Err(RemoteError::Msg(
                "credential.helper refuses absolute git/gh path".into(),
            ));
        }
        let mut c = Command::new(h);
        c.arg(operation);
        return Ok(c);
    }
    // Short name → standalone helper binary on PATH (never `git` itself).
    let first = h.split_whitespace().next().unwrap_or(h);
    let rest_args: Vec<&str> = h.split_whitespace().skip(1).collect();
    let exe = if first.starts_with("git-credential-") || first.starts_with("credential-") {
        first.to_string()
    } else {
        format!("git-credential-{first}")
    };
    if is_forbidden_helper_program(&exe) {
        return Err(RemoteError::Msg(
            "credential.helper refuses git/gh program name".into(),
        ));
    }
    let mut c = Command::new(&exe);
    c.args(&rest_args);
    c.arg(operation);
    Ok(c)
}

/// Parse `!exe args…` / `!'C:\Program Files\…\gh.exe' auth git-credential`.
/// Returns `None` for shell-function snippets that need `sh -c`.
fn bang_helper_argv(helper: &str) -> Option<Vec<String>> {
    let h = helper.trim();
    let rest = h.strip_prefix('!')?;
    if rest.is_empty() {
        return None;
    }
    // Shell function / compound command — keep shell path.
    if looks_like_shell_snippet(rest) {
        return None;
    }
    let argv = shell_split_argv(rest)?;
    if argv.is_empty() || argv[0].is_empty() {
        return None;
    }
    Some(argv)
}

fn looks_like_shell_snippet(s: &str) -> bool {
    // Unquoted shell metacharacters that imply a script, not a simple argv.
    let mut in_squote = false;
    let mut in_dquote = false;
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_squote {
            if c == '\'' {
                in_squote = false;
            }
            continue;
        }
        if in_dquote {
            if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_dquote = false;
            }
            continue;
        }
        match c {
            '\'' => in_squote = true,
            '"' => in_dquote = true,
            '\\' => escaped = true,
            '{' | '}' | '(' | ')' | ';' | '|' | '&' | '`' | '\n' => return true,
            _ => {}
        }
    }
    false
}

/// Split a helper argv with POSIX-style quoting (single / double / backslash).
fn shell_split_argv(s: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    let mut in_squote = false;
    let mut in_dquote = false;
    while let Some(c) = chars.next() {
        if in_squote {
            if c == '\'' {
                in_squote = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        if in_dquote {
            if c == '\\' {
                if let Some(&n) = chars.peek() {
                    if n == '"' || n == '\\' || n == '$' || n == '`' {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            } else if c == '"' {
                in_dquote = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' => in_squote = true,
            '"' => in_dquote = true,
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if in_squote || in_dquote {
        return None;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

/// Rewrite `'path with spaces'` → `"path with spaces"` for `cmd /C` fallback.
fn posix_single_quotes_to_cmd(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\'' {
            let mut inner = String::new();
            for c2 in chars.by_ref() {
                if c2 == '\'' {
                    break;
                }
                inner.push(c2);
            }
            out.push('"');
            // cmd.exe doubles embedded quotes inside a quoted argument.
            out.push_str(&inner.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push(c);
        }
    }
    out
}

/// Resolve Authorization for an HTTP(S) URL using Claimed fill order.
pub fn resolve_authorization(
    raw_url: &str,
    source: &CredentialSource,
) -> Result<Option<String>, RemoteError> {
    let (_stripped, from_url) = split_url(raw_url)?;
    if let Some(userinfo) = from_url {
        return Ok(Some(basic_header(&userinfo)));
    }
    let mut desc = credential_from_url(raw_url)?;
    desc = fill(desc, source)?;
    Ok(desc.basic_authorization())
}

/// Prepare cleaned URL + Authorization for an explicit credential source.
pub fn prepare_authorized_url_with(
    raw: &str,
    source: &CredentialSource,
) -> Result<PreparedUrl, RemoteError> {
    let (url, _) = split_url(raw)?;
    let authorization = resolve_authorization(raw, source)?;
    Ok(PreparedUrl { url, authorization })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn parse_and_format_roundtrip() {
        let raw = "protocol=https\nhost=example.com\nusername=bob\npassword=secr3t\n\n";
        let c = Credential::parse(raw).unwrap();
        assert_eq!(c.username.as_deref(), Some("bob"));
        assert!(c.format_attrs().contains("password=secr3t"));
        assert!(c.has_userpass());
        assert_eq!(
            c.basic_authorization().as_deref(),
            Some("Basic Ym9iOnNlY3IzdA==")
        );
    }

    #[test]
    fn url_attribute_expands() {
        let c = Credential::parse("url=https://alice@example.com/foo.git\n\n").unwrap();
        assert_eq!(c.protocol.as_deref(), Some("https"));
        assert_eq!(c.host.as_deref(), Some("example.com"));
        assert_eq!(c.path.as_deref(), Some("foo.git"));
        assert_eq!(c.username.as_deref(), Some("alice"));
    }

    #[test]
    fn fill_preserves_existing_userpass() {
        let source = CredentialSource::default();
        let desc = Credential {
            protocol: Some("http".into()),
            host: Some("127.0.0.1".into()),
            username: Some("preset".into()),
            password: Some("preset-pass".into()),
            ..Default::default()
        };
        let filled = fill(desc, &source).unwrap();
        assert_eq!(filled.username.as_deref(), Some("preset"));
        assert_eq!(filled.password.as_deref(), Some("preset-pass"));
    }

    #[test]
    fn fill_from_askpass_program() {
        let dir = TempDir::new().unwrap();
        #[cfg(windows)]
        let script = {
            let p = dir.path().join("askpass.cmd");
            fs::write(
                &p,
                "@echo off\r\necho %*| findstr /I Username >nul && (echo askuser& exit /b 0)\r\necho askpass\r\n",
            )
            .unwrap();
            p
        };
        #[cfg(not(windows))]
        let script = {
            use std::io::Write as _;
            use std::os::unix::fs::PermissionsExt;
            let tmp = dir.path().join("askpass.sh.tmp");
            let p = dir.path().join("askpass.sh");
            {
                let mut f = fs::File::create(&tmp).unwrap();
                f.write_all(
                    b"#!/bin/sh\ncase \"$1\" in\n  *sername*) echo askuser ;;\n  *) echo askpass ;;\nesac\n",
                )
                .unwrap();
                f.sync_all().unwrap();
            }
            fs::rename(&tmp, &p).unwrap();
            let mut perms = fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&p, perms).unwrap();
            p
        };
        let source = CredentialSource {
            askpass: Some(script),
            ..Default::default()
        };
        let desc = Credential {
            protocol: Some("http".into()),
            host: Some("127.0.0.1".into()),
            ..Default::default()
        };
        let filled = fill(desc, &source).unwrap();
        assert_eq!(filled.username.as_deref(), Some("askuser"));
        assert_eq!(filled.password.as_deref(), Some("askpass"));
    }

    #[test]
    fn helper_shell_snippet_get() {
        let dir = TempDir::new().unwrap();
        #[cfg(windows)]
        let helper = {
            let p = dir.path().join("helper.cmd");
            fs::write(
                &p,
                "@echo off\r\nif not \"%1\"==\"get\" exit /b 0\r\necho username=huser\r\necho password=hpass\r\necho.\r\n",
            )
            .unwrap();
            // Helper strings are shell-split (backslash escapes), as with Git for
            // Windows' sh; use forward slashes for the Windows path.
            format!("!{}", p.display().to_string().replace('\\', "/"))
        };
        #[cfg(not(windows))]
        let helper = {
            use std::io::Write as _;
            use std::os::unix::fs::PermissionsExt;
            let tmp = dir.path().join("helper.sh.tmp");
            let p = dir.path().join("helper.sh");
            {
                let mut f = fs::File::create(&tmp).unwrap();
                f.write_all(
                    b"#!/bin/sh\nif [ \"$1\" = get ]; then\n  printf 'username=huser\\npassword=hpass\\n\\n'\nfi\n",
                )
                .unwrap();
                f.sync_all().unwrap();
            }
            fs::rename(&tmp, &p).unwrap();
            let mut perms = fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&p, perms).unwrap();
            format!("!{}", p.display())
        };
        let source = CredentialSource {
            helpers: vec![helper],
            ..Default::default()
        };
        let desc = Credential {
            protocol: Some("http".into()),
            host: Some("example.com".into()),
            ..Default::default()
        };
        let filled = fill(desc, &source).unwrap();
        assert_eq!(filled.username.as_deref(), Some("huser"));
        assert_eq!(filled.password.as_deref(), Some("hpass"));
    }

    #[test]
    fn store_helper_is_native_not_git_spawn() {
        assert!(is_store_helper("store"));
        assert!(is_store_helper("credential-store"));
        assert!(!is_store_helper("wincred"));
    }

    #[test]
    fn forbidden_programs_include_git_and_gh() {
        assert!(is_forbidden_helper_program("git"));
        assert!(is_forbidden_helper_program("git.exe"));
        assert!(is_forbidden_helper_program("gh"));
        assert!(is_forbidden_helper_program(
            r"C:\Program Files\GitHub CLI\gh.exe"
        ));
        assert!(!is_forbidden_helper_program("git-credential-manager"));
        assert!(!is_forbidden_helper_program("/usr/bin/myhelper"));
    }

    #[test]
    fn bang_gh_helper_is_refused() {
        let err = refuse_forbidden_helper_program("!gh auth git-credential").unwrap_err();
        assert!(err.to_string().contains("never invokes"), "{err}");
        let err = refuse_forbidden_helper_program(
            r"!'C:\Program Files\GitHub CLI\gh.exe' auth git-credential",
        )
        .unwrap_err();
        assert!(err.to_string().contains("never invokes"), "{err}");
    }

    #[test]
    fn bang_helper_argv_parses_posix_quoted_windows_path() {
        let helper = r"!'C:\Program Files\GitHub CLI\gh.exe' auth git-credential";
        let argv = bang_helper_argv(helper).expect("simple bang argv");
        assert_eq!(
            argv,
            vec![
                r"C:\Program Files\GitHub CLI\gh.exe".to_string(),
                "auth".to_string(),
                "git-credential".to_string(),
            ]
        );
        assert!(bang_helper_argv("!f() { echo x; }; f").is_none());
        assert_eq!(
            bang_helper_argv("!gh auth git-credential").as_deref(),
            Some(
                [
                    "gh".to_string(),
                    "auth".to_string(),
                    "git-credential".to_string()
                ]
                .as_slice()
            )
        );
    }

    #[test]
    fn native_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("creds");
        let desc = Credential {
            protocol: Some("https".into()),
            host: Some("example.test".into()),
            username: Some("u".into()),
            password: Some("p".into()),
            ..Default::default()
        };
        store_put(&path, &desc).unwrap();
        let got = store_get(&path, &desc).unwrap().expect("filled");
        assert_eq!(got.username.as_deref(), Some("u"));
        assert_eq!(got.password.as_deref(), Some("p"));
        store_erase(&path, &desc).unwrap();
        assert!(store_get(&path, &desc).unwrap().is_none());
    }

    #[test]
    fn posix_single_quotes_become_cmd_double_quotes() {
        let got =
            posix_single_quotes_to_cmd(r"'C:\Program Files\GitHub CLI\gh.exe' auth git-credential");
        assert_eq!(
            got,
            r#""C:\Program Files\GitHub CLI\gh.exe" auth git-credential"#
        );
    }

    #[test]
    fn prepare_authorized_url_uses_userinfo() {
        let prepared = prepare_authorized_url_with(
            "http://user:secret@127.0.0.1:9/r.git",
            &CredentialSource::default(),
        )
        .unwrap();
        assert_eq!(prepared.url, "http://127.0.0.1:9/r.git");
        assert_eq!(
            prepared.authorization.as_deref(),
            Some("Basic dXNlcjpzZWNyZXQ=")
        );
    }

    #[test]
    fn global_config_paths_override_replaces_home_files() {
        use std::ffi::OsString;
        let replaced = global_config_paths(
            Some(OsString::from("/dev/null")),
            Some(OsString::from("/tmp/test-xdg")),
            Some(OsString::from("/tmp/test-home")),
        );
        assert_eq!(replaced, vec![PathBuf::from("/dev/null")]);

        let empty = global_config_paths(
            Some(OsString::from("")),
            None,
            Some(OsString::from("/tmp/test-home")),
        );
        assert!(empty.is_empty());

        let default_order = global_config_paths(None, None, Some(OsString::from("/tmp/test-home")));
        assert_eq!(
            default_order,
            vec![
                PathBuf::from("/tmp/test-home/.config/git/config"),
                PathBuf::from("/tmp/test-home/.gitconfig"),
            ]
        );
    }

    #[test]
    fn url_scoped_credential_helper_ignores_other_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("gitconfig");
        std::fs::write(
            &cfg,
            r#"
[credential "https://github.com"]
    helper = !/opt/antigravity/bin/gh auth git-credential
    username = gh-user
[credential "http://127.0.0.1:8080"]
    username = local-user
"#,
        )
        .unwrap();
        let mut scoped_helpers = Vec::new();
        let mut scoped_usernames = Vec::new();
        let mut askpass = None;
        let text = std::fs::read_to_string(&cfg).unwrap();
        merge_credential_config(
            &text,
            &mut scoped_helpers,
            &mut scoped_usernames,
            &mut askpass,
        );
        let source = CredentialSource {
            scoped_helpers,
            scoped_usernames,
            ..Default::default()
        };

        let local_desc = credential_from_url("http://127.0.0.1:8080/repo.git").unwrap();
        assert!(source.matching_helpers(&local_desc).is_empty());
        assert_eq!(
            source.matching_username(&local_desc).as_deref(),
            Some("local-user")
        );

        let gh_desc = credential_from_url("https://github.com/modootoday/arks.git").unwrap();
        assert_eq!(
            source.matching_helpers(&gh_desc),
            vec!["!/opt/antigravity/bin/gh auth git-credential".to_string()]
        );
        assert_eq!(
            source.matching_username(&gh_desc).as_deref(),
            Some("gh-user")
        );
    }

    #[test]
    fn is_forge_git_credential_helper_matches_gh_and_arks_only() {
        assert!(is_forge_git_credential_helper("!gh auth git-credential"));
        assert!(is_forge_git_credential_helper(
            r"!'C:\Program Files\GitHub CLI\gh.exe' auth git-credential"
        ));
        assert!(is_forge_git_credential_helper(
            "!/usr/bin/gh auth git-credential"
        ));
        assert!(is_forge_git_credential_helper("!arks auth git-credential"));
        assert!(is_forge_git_credential_helper(
            r"!'C:\Program Files\arks\arks.exe' auth git-credential"
        ));

        assert!(!is_forge_git_credential_helper("!gh api /user"));
        assert!(!is_forge_git_credential_helper("!git credential-store"));
        assert!(!is_forge_git_credential_helper(
            "!other auth git-credential"
        ));
        assert!(!is_forge_git_credential_helper("wincred"));
    }

    #[test]
    fn lookup_forge_credential_from_file_resolves_active_and_requested_user() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hub-hosts.json");
        std::fs::write(
            &hosts,
            r#"{
  "hosts": {
    "github.com": {
      "active": "alice",
      "accounts": {
        "alice": { "token": "tok_alice", "git_protocol": "https" },
        "bob": { "token": "tok_bob", "git_protocol": "https" }
      }
    },
    "forge.local": {
      "active": "",
      "accounts": {
        "": { "token": "tok_local", "git_protocol": "https" }
      }
    }
  }
}"#,
        )
        .unwrap();

        let gh_desc = Credential {
            protocol: Some("https".into()),
            host: Some("github.com".into()),
            ..Default::default()
        };
        let resolved = lookup_forge_credential_from_file(&hosts, &gh_desc).expect("active user");
        assert_eq!(resolved.username.as_deref(), Some("alice"));
        assert_eq!(resolved.password.as_deref(), Some("tok_alice"));

        let api_gh_desc = Credential {
            protocol: Some("https".into()),
            host: Some("api.github.com".into()),
            username: Some("bob".into()),
            ..Default::default()
        };
        let resolved_bob =
            lookup_forge_credential_from_file(&hosts, &api_gh_desc).expect("requested user");
        assert_eq!(resolved_bob.username.as_deref(), Some("bob"));
        assert_eq!(resolved_bob.password.as_deref(), Some("tok_bob"));

        let empty_login_desc = Credential {
            protocol: Some("https".into()),
            host: Some("forge.local".into()),
            ..Default::default()
        };
        let resolved_local =
            lookup_forge_credential_from_file(&hosts, &empty_login_desc).expect("empty login");
        assert_eq!(resolved_local.username.as_deref(), Some("x-access-token"));
        assert_eq!(resolved_local.password.as_deref(), Some("tok_local"));

        let unknown_host = Credential {
            protocol: Some("https".into()),
            host: Some("127.0.0.1:8080".into()),
            ..Default::default()
        };
        assert!(lookup_forge_credential_from_file(&hosts, &unknown_host).is_none());

        let smtp_desc = Credential {
            protocol: Some("smtp".into()),
            host: Some("github.com".into()),
            ..Default::default()
        };
        assert!(lookup_forge_credential_from_file(&hosts, &smtp_desc).is_none());
    }

    #[test]
    fn forge_git_credential_helper_handles_env_fallback_isolation_and_store_erase() {
        let dir = tempfile::tempdir().unwrap();
        let hosts = dir.path().join("hub-hosts.json");
        std::fs::write(
            &hosts,
            r#"{
  "hosts": {
    "forge.example": {
      "active": "myso-kr",
      "accounts": {
        "myso-kr": { "token": "tok_file", "git_protocol": "https" }
      }
    }
  }
}"#,
        )
        .unwrap();

        let gh_desc = Credential {
            protocol: Some("https".into()),
            host: Some("github.com".into()),
            ..Default::default()
        };

        // Env fallback works for github.com when not isolated.
        let got_gh = run_forge_git_credential_helper_with("get", &gh_desc, &hosts, |k| {
            (k == "GH_TOKEN").then(|| "tok_env_gh".into())
        })
        .expect("GH_TOKEN fallback");
        assert_eq!(got_gh.username.as_deref(), Some("x-access-token"));
        assert_eq!(got_gh.password.as_deref(), Some("tok_env_gh"));

        // Explicit ARKS_HUB_HOSTS_FILE suppresses GH_TOKEN leakage on host miss.
        let isolated = run_forge_git_credential_helper_with("get", &gh_desc, &hosts, |k| match k {
            "ARKS_HUB_HOSTS_FILE" => Some(hosts.display().to_string()),
            "GH_TOKEN" => Some("tok_env_gh".into()),
            _ => None,
        });
        assert!(isolated.is_none());

        // File match succeeds even when isolated.
        let forge_desc = Credential {
            protocol: Some("https".into()),
            host: Some("forge.example".into()),
            ..Default::default()
        };
        let got_file =
            run_forge_git_credential_helper_with("get", &forge_desc, &hosts, |k| match k {
                "ARKS_HUB_HOSTS_FILE" => Some(hosts.display().to_string()),
                _ => None,
            })
            .expect("file match");
        assert_eq!(got_file.username.as_deref(), Some("myso-kr"));
        assert_eq!(got_file.password.as_deref(), Some("tok_file"));

        // Intercepted store/erase are in-process no-ops; non-git-credential `gh` helper still refuses.
        let helper = r"!'C:\Program Files\GitHub CLI\gh.exe' auth git-credential";
        assert!(run_helper(helper, "store", &gh_desc).unwrap().is_none());
        assert!(run_helper(helper, "erase", &gh_desc).unwrap().is_none());

        let err = run_helper("!gh api /user", "get", &gh_desc).unwrap_err();
        assert!(err.to_string().contains("never invokes"), "{err}");
    }
}
